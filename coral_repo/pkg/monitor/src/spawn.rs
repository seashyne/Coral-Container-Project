//! Daemonless supervision loop: one monitor process per container.

use crate::health::{HealthConfig, spawn_health_loop};
use crate::log_writer::LogRotationPolicy;
use crate::policy::RestartPolicy;
use crate::ports::ForkedPortProxies;
use crate::run::run_container_streaming_logs;
use crate::state::{FileMonitorState, MonitorRecord, MonitorState, now_nanos};
use anyhow::{Context, Result};
use coral_oci::OciSpec;
use std::path::PathBuf;
use std::time::Duration;
use tokio::task::JoinHandle;

/// Runtime knobs the monitor needs (paths resolved by the CLI).
#[derive(Debug, Clone)]
pub struct MonitorConfig {
    pub coral_bin: PathBuf,
    /// OCI state root holding `<id>/state.json` (also the parent of `monitor.json`).
    pub runtime_root: PathBuf,
    /// Root holding `<id>/` directories; the network broker lives in `<root>/../networks/`.
    pub containers_root: PathBuf,
    pub log_policy: LogRotationPolicy,
}

/// Supervises one container until it stops and no restart policy applies.
pub async fn run_monitor(
    mut record: MonitorRecord,
    state: FileMonitorState,
    cfg: MonitorConfig,
) -> Result<()> {
    let id = record.id.clone();
    state.update(&id, &mut |r| {
        r.monitor_pid = Some(std::process::id() as i32);
        r.state = "starting".into();
        r.started_at = Some(now_nanos());
    })?;

    let stop_watcher = spawn_stop_watcher(state.clone(), id.clone());
    let policy = RestartPolicy::parse(&record.restart_policy);
    let health = HealthConfig::from_spec(&OciSpec::from_file(record.bundle.join("config.json")).ok());
    let mut restarts = record.restarts;
    let mut backoff_ms: u64 = if record.backoff_ms > 0 {
        record.backoff_ms
    } else {
        100
    };
    let mut effective_log_policy = cfg.log_policy;
    if let Some(max_bytes) = record.log_max_size_bytes {
        effective_log_policy.max_size_bytes = max_bytes;
    }
    if let Some(max_files) = record.log_max_files {
        effective_log_policy.max_files = max_files;
    }

    loop {
        // Bring the network's broker (and its embedded DNS) up before the container execs: the
        // attach below can only happen once the process exists, and an app that resolves a
        // sibling during startup would otherwise race it and fall back to a 5s resolver timeout.
        if !record.skip_network_broker && crate::net_broker::is_custom_network(&record.network) {
            let root = cfg.containers_root.clone();
            let network = record.network.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(err) = crate::net_broker::ensure_broker(&root, &network) {
                    tracing::debug!(network = %network, error = %err, "network broker pre-start skipped");
                }
            })
            .await;
        }

        let run = tokio::spawn({
            let coral_bin = cfg.coral_bin.clone();
            let runtime_root = cfg.runtime_root.clone();
            let bundle = record.bundle.clone();
            let run_id = id.clone();
            let log_path = record.log_path.clone();
            async move {
                run_container_streaming_logs(
                    &coral_bin,
                    &runtime_root,
                    &bundle,
                    &run_id,
                    &log_path,
                    effective_log_policy,
                )
                .await
            }
        });

        let pid = wait_for_container_pid(&cfg.runtime_root, &id, &run, Duration::from_secs(5)).await;
        let network_lease = attach_to_network(&record, &cfg, pid).await;
        let egress_guard = if record.enable_egress
            && let Some(c_pid) = pid
            && coral_net::detect_egress_backend().is_some()
        {
            coral_net::RootlessEgressGuard::attach_best_effort(c_pid)
        } else {
            None
        };
        // A container that is up but has no working host port looks healthy and is not: fail the
        // start instead of running unreachable (matches the daemon, which also errors out).
        let proxies = match start_port_proxies(&record, &cfg, pid.is_some()) {
            Ok(proxies) => proxies,
            Err(err) => {
                drop(egress_guard);
                if let Some(pid) = pid {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
                let _ = tokio::time::timeout(Duration::from_secs(5), run).await;
                state.update(&id, &mut |r| {
                    r.state = "exited".into();
                    r.exit_code = Some(1);
                    r.pid = None;
                    r.ip = None;
                    r.health = Some("exited".into());
                    r.finished_at = Some(now_nanos());
                    r.message = format!("{err:#}");
                })?;
                return Err(err);
            }
        };
        // `-p 0:80` is resolved by the kernel at bind time; persist the real port so `coral ps`,
        // `coral port` and later restarts all agree on it.
        let resolved_ports = proxies
            .as_ref()
            .and_then(ForkedPortProxies::resolved_specs);
        if let Some(specs) = &resolved_ports {
            record.ports = specs.clone();
        }
        state.update(&id, &mut |r| {
            r.state = "running".into();
            r.pid = pid;
            r.ip = network_lease.as_ref().map(|lease| lease.ip.to_string());
            r.health = Some("starting".into());
            if let Some(specs) = &resolved_ports {
                r.ports = specs.clone();
            }
        })?;

        let health_task: Option<JoinHandle<()>> = health.as_ref().and_then(|hc| {
            pid.map(|_| {
                spawn_health_loop(
                    cfg.coral_bin.clone(),
                    cfg.runtime_root.clone(),
                    id.clone(),
                    hc.clone(),
                    state.clone(),
                )
            })
        });

        let (code, message) = run.await??;
        if let Some(task) = health_task {
            task.abort();
        }
        drop(proxies);
        drop(egress_guard);
        drop(network_lease);

        let stopped = state.should_stop(&id);
        state.update(&id, &mut |r| {
            r.exit_code = Some(code);
            r.finished_at = Some(now_nanos());
            r.message = message.clone();
            r.pid = None;
            r.ip = None;
            r.stopped_by_user = stopped;
            r.state = if stopped { "stopped" } else { "exited" }.into();
            r.health = Some(if stopped { "stopped" } else { "exited" }.into());
        })?;

        if stopped || !policy.should_restart(code, restarts, false) {
            break;
        }
        restarts += 1;
        state.update(&id, &mut |r| {
            r.restarts = restarts;
            r.state = "starting".into();
            r.health = Some("starting".into());
        })?;
        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        backoff_ms = (backoff_ms * 2).min(5_000);
    }

    stop_watcher.abort();
    if record.auto_remove {
        let _ = state.remove(&id);
    }
    Ok(())
}

/// Forwards a `coral stop` request to the container process (SIGTERM, then SIGKILL).
fn spawn_stop_watcher(state: FileMonitorState, id: String) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if !state.should_stop(&id) {
                continue;
            }
            let pid = state.load(&id).and_then(|r| r.pid);
            if let Some(pid) = pid {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            let pid = state.load(&id).and_then(|r| r.pid);
            if let Some(pid) = pid {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            return;
        }
    })
}

async fn wait_for_container_pid<T>(
    root: &PathBuf,
    id: &str,
    run: &JoinHandle<T>,
    timeout: Duration,
) -> Option<i32> {
    let store = coral_runtime::StateStore::new(root);
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(pid)) = store.load(id).map(|st| st.pid) {
            return Some(pid);
        }
        if run.is_finished() {
            return store.load(id).ok().and_then(|st| st.pid);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

fn start_port_proxies(
    record: &MonitorRecord,
    cfg: &MonitorConfig,
    has_pid: bool,
) -> Result<Option<ForkedPortProxies>> {
    if record.ports.is_empty() || !has_pid {
        return Ok(None);
    }
    let is_bridge = !record.network.eq_ignore_ascii_case("host");
    ForkedPortProxies::start(&record.ports, is_bridge, &cfg.runtime_root, &record.id)
        .map(Some)
        .with_context(|| format!("publish port(s) {}", record.ports.join(", ")))
}

/// Broker membership for one container run; detaches on drop (stop, exit or restart).
struct NetworkLease {
    socket: PathBuf,
    id: String,
    ip: std::net::Ipv4Addr,
}

impl Drop for NetworkLease {
    fn drop(&mut self) {
        if let Err(err) = crate::net_broker::detach(&self.socket, &self.id) {
            tracing::debug!(container = %self.id, error = %err, "network detach failed");
        }
    }
}

/// Joins the container's netns to its custom network's L2 switch via the per-network broker.
///
/// Failures are non-fatal: the container keeps running with loopback only, mirroring the
/// daemon's fallback when a rootless TAP cannot be created.
async fn attach_to_network(
    record: &MonitorRecord,
    cfg: &MonitorConfig,
    pid: Option<i32>,
) -> Option<NetworkLease> {
    let pid = pid?;
    if record.skip_network_broker || !crate::net_broker::is_custom_network(&record.network) {
        return None;
    }
    let root = cfg.containers_root.clone();
    let network = record.network.clone();
    let id = record.id.clone();
    let name = record.name.clone();
    let aliases = record.aliases.clone();
    let bundle = record.bundle.clone();
    let result = tokio::task::spawn_blocking(move || {
        let socket = crate::net_broker::ensure_broker(&root, &network)?;
        let ip = crate::net_broker::attach(&socket, &id, &name, pid, &aliases, &bundle)?;
        Ok::<_, anyhow::Error>(NetworkLease { socket, id, ip })
    })
    .await;
    match result {
        Ok(Ok(lease)) => Some(lease),
        Ok(Err(err)) => {
            tracing::warn!(
                container = %record.id,
                network = %record.network,
                error = %err,
                "network attach skipped (container keeps loopback only)"
            );
            None
        }
        Err(err) => {
            tracing::warn!(container = %record.id, error = %err, "network attach task failed");
            None
        }
    }
}
