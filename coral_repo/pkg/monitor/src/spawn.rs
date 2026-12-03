//! Daemonless supervision loop: one monitor process per container.

use crate::health::{HealthConfig, spawn_health_loop};
use crate::log_writer::LogRotationPolicy;
use crate::policy::RestartPolicy;
use crate::ports::ForkedPortProxies;
use crate::run::run_container_streaming_logs;
use crate::state::{FileMonitorState, MonitorRecord, MonitorState, now_nanos};
use anyhow::Result;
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
    pub log_policy: LogRotationPolicy,
}

/// Supervises one container until it stops and no restart policy applies.
pub async fn run_monitor(record: MonitorRecord, state: FileMonitorState, cfg: MonitorConfig) -> Result<()> {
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
    let mut backoff_ms: u64 = 100;

    loop {
        let run = tokio::spawn({
            let coral_bin = cfg.coral_bin.clone();
            let runtime_root = cfg.runtime_root.clone();
            let bundle = record.bundle.clone();
            let run_id = id.clone();
            let log_path = record.log_path.clone();
            let log_policy = cfg.log_policy;
            async move {
                run_container_streaming_logs(
                    &coral_bin,
                    &runtime_root,
                    &bundle,
                    &run_id,
                    &log_path,
                    log_policy,
                )
                .await
            }
        });

        let pid = wait_for_container_pid(&cfg.runtime_root, &id, Duration::from_secs(5)).await;
        let _proxies = start_port_proxies(&record, &cfg, pid.is_some());
        state.update(&id, &mut |r| {
            r.state = "running".into();
            r.pid = pid;
            r.health = Some("starting".into());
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
        drop(_proxies);

        let stopped = state.should_stop(&id);
        state.update(&id, &mut |r| {
            r.exit_code = Some(code);
            r.finished_at = Some(now_nanos());
            r.message = message.clone();
            r.pid = None;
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

async fn wait_for_container_pid(root: &PathBuf, id: &str, timeout: Duration) -> Option<i32> {
    let store = coral_runtime::StateStore::new(root);
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(pid)) = store.load(id).map(|st| st.pid) {
            return Some(pid);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

fn start_port_proxies(record: &MonitorRecord, cfg: &MonitorConfig, has_pid: bool) -> Option<ForkedPortProxies> {
    if record.ports.is_empty() || !has_pid {
        return None;
    }
    let is_bridge = !record.network.eq_ignore_ascii_case("host");
    match ForkedPortProxies::start(&record.ports, is_bridge, &cfg.runtime_root, &record.id) {
        Ok(proxies) => Some(proxies),
        Err(err) => {
            tracing::warn!(container = %record.id, error = %err, "failed to start port forwarders");
            None
        }
    }
}
