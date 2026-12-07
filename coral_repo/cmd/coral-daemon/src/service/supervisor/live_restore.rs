//! Detached per-container shim supervision (`coral __monitor`) for zero-downtime
//! `coral-daemon` restarts and upgrades (True Live-Restore).
//!
//! Each daemon-managed OCI container runs under its own `setsid()` detached `coral __monitor`
//! process that owns log streaming/rotation, `ForkedPortProxies` (TCP/UDP/IPv6), bridge egress,
//! healthcheck probes, and restart backoff. When `coral-daemon` restarts or upgrades, running
//! containers and their published ports stay alive with 0 ms downtime and the new daemon
//! re-attaches a lightweight state watcher to every surviving monitor.

use crate::service::DaemonStore;
use crate::service::persist::save_persisted_store;
use chrono::Utc;
use coral_api::ContainerState as CriContainerState;
use coral_monitor::LogRotationPolicy;
use coral_monitor::state::{FileMonitorState, MonitorRecord, MonitorState, now_nanos, pid_alive};
use coral_net::PortMapping;
use std::fs::{self, OpenOptions};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use tonic::Status;
use tracing::info;

/// Directory under `<state_dir>` holding per-container live-restore monitor state.
pub(crate) fn monitors_root(state_dir: &Path) -> PathBuf {
    state_dir.join("monitors")
}

/// Parameters for launching a detached live-restore monitor for a container.
pub(crate) struct LiveRestoreLaunch {
    pub cid: String,
    pub name: String,
    pub image: String,
    pub bundle_dir: PathBuf,
    pub log_path: PathBuf,
    pub runtime_root: PathBuf,
    pub state_dir: PathBuf,
    pub coral_bin: PathBuf,
    pub restart_policy: String,
    pub backoff_ms: u64,
    pub ports_spec: Option<String>,
    pub is_bridge: bool,
    pub log_policy: LogRotationPolicy,
}

/// Validates raw comma/newline-separated port specs up front so duplicate or invalid ports fail
/// immediately with the exact gRPC status codes expected by CLI and CRI clients.
#[allow(clippy::result_large_err)]
pub(crate) fn parse_and_validate_ports(raw_ports: Option<&str>) -> Result<(Vec<String>, bool), Status> {
    let Some(raw) = raw_ports else {
        return Ok((Vec::new(), false));
    };
    let specs: Vec<String> = raw
        .split(['\n', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if specs.is_empty() {
        return Ok((Vec::new(), false));
    }
    let mappings = PortMapping::resolve_specs(&specs).map_err(|err| match err {
        coral_net::NetError::DuplicatePort(msg) => Status::already_exists(msg),
        other => Status::invalid_argument(format!("invalid port mapping: {other}")),
    })?;
    let had_ephemeral = mappings.iter().any(PortMapping::is_ephemeral);
    Ok((specs, had_ephemeral))
}

/// Spawns a detached `coral __monitor` process (`setsid`) for `launch.cid`.
///
/// When ports are requested, waits briefly for the monitor to bind them so port conflicts
/// surface synchronously on `StartContainer` and ephemeral `:0` ports are returned to persist.
#[allow(clippy::result_large_err)]
pub(crate) async fn launch_detached_monitor(
    launch: LiveRestoreLaunch,
) -> Result<Option<Vec<String>>, Status> {
    let (ports, had_ephemeral) = parse_and_validate_ports(launch.ports_spec.as_deref())?;
    let mon_root = monitors_root(&launch.state_dir);
    let mon_state = FileMonitorState::new(&mon_root);
    let _ = mon_state.clear_stop(&launch.cid);

    let record = MonitorRecord {
        id: launch.cid.clone(),
        name: launch.name,
        image: launch.image,
        project: None,
        service: None,
        state: "starting".into(),
        pid: None,
        monitor_pid: None,
        exit_code: None,
        restarts: 0,
        started_at: Some(now_nanos()),
        finished_at: None,
        health: None,
        health_fail_streak: 0,
        stopped_by_user: false,
        auto_remove: false,
        restart_policy: launch.restart_policy,
        backoff_ms: launch.backoff_ms,
        bundle: launch.bundle_dir,
        log_path: launch.log_path,
        ports: ports.clone(),
        network: if launch.is_bridge { "bridge" } else { "host" }.into(),
        aliases: Vec::new(),
        ip: None,
        config_hash: None,
        created_at: now_nanos(),
        message: String::new(),
        log_max_size_bytes: Some(launch.log_policy.max_size_bytes),
        log_max_files: Some(launch.log_policy.max_files),
        enable_egress: launch.is_bridge,
        skip_network_broker: true,
    };

    mon_state
        .create(&record)
        .map_err(|e| Status::internal(format!("write live-restore monitor record: {e}")))?;

    let mon_log_path = mon_state.container_dir(&launch.cid).join("monitor.log");
    let mon_log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&mon_log_path)
        .map_err(|e| Status::internal(format!("open monitor log '{}': {e}", mon_log_path.display())))?;

    let mut cmd = StdCommand::new(&launch.coral_bin);
    cmd.arg("__monitor")
        .arg("--id")
        .arg(&launch.cid)
        .arg("--root")
        .arg(&mon_root)
        .arg("--runtime-root")
        .arg(&launch.runtime_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(mon_log));
    unsafe {
        cmd.pre_exec(|| {
            // Own session + process group so restarting/upgrading coral-daemon never signals us.
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Status::internal(format!("spawn live-restore monitor: {e}")))?;
    let mon_pid = child.id() as i32;
    let _ = mon_state.update(&launch.cid, &mut |r| r.monitor_pid = Some(mon_pid));
    // Reap the detached monitor if it exits while this daemon instance is still alive so we
    // never accumulate zombie processes; if the daemon itself restarts, `setsid()` detaches the
    // monitor and PID 1 inherits reaping without interrupting the running container.
    tokio::task::spawn_blocking(move || {
        let _ = child.wait();
    });

    if ports.is_empty() {
        return Ok(None);
    }

    // Wait for `ForkedPortProxies::start` inside the monitor to bind ports or report a conflict.
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if let Some(rec) = mon_state.load(&launch.cid) {
            match rec.state.as_str() {
                "running" => {
                    return Ok(if had_ephemeral { Some(rec.ports) } else { None });
                }
                "exited" | "stopped" => {
                    if rec.message.contains("publish port") || rec.message.contains("bind ") {
                        return Err(Status::failed_precondition(rec.message));
                    }
                    return Ok(if had_ephemeral { Some(rec.ports) } else { None });
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(None)
}

/// Watches a detached `coral __monitor`'s `monitor.json` and mirrors transitions (health,
/// restarts, exit code, crash alerts) into `DaemonStore` and `daemon-state.json`.
pub(crate) fn spawn_monitor_watcher(
    cid: String,
    state_dir: PathBuf,
    store: Arc<RwLock<DaemonStore>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mon_state = FileMonitorState::new(monitors_root(&state_dir));
        let mut last_restarts: u32 = 0;
        let mut last_health: String = String::new();
        let mut last_streak: u32 = 0;

        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let Some(rec) = mon_state.reconcile(&cid) else {
                break;
            };

            let mut guard = store.write().await;
            let alert_hook = guard.alert_webhook.clone();
            let Some(ctr) = guard.containers.get_mut(&cid) else {
                break;
            };

            let mut dirty = false;
            if let Some(h) = &rec.health
                && *h != last_health
                && *h != "exited"
                && *h != "stopped"
            {
                ctr.health_status = h.clone();
                ctr.config
                    .labels
                    .insert("coral.health.status".into(), h.clone());
                last_health = h.clone();
                dirty = true;
            }
            if rec.health_fail_streak != last_streak {
                ctr.health_failing_streak = rec.health_fail_streak;
                last_streak = rec.health_fail_streak;
                dirty = true;
            }
            if rec.restarts > last_restarts {
                ctr.restart_count = rec.restarts;
                ctr.reason = format!("Restarting ({})", rec.restarts);
                last_restarts = rec.restarts;
                dirty = true;
            }
            if !rec.ports.is_empty() {
                let joined = rec.ports.join(",");
                if ctr.config.annotations.get("coral.ports").map(String::as_str) != Some(&joined) {
                    ctr.config.annotations.insert("coral.ports".into(), joined);
                    dirty = true;
                }
            }

            let monitor_alive = rec.monitor_pid.is_some_and(pid_alive);
            if matches!(rec.state.as_str(), "exited" | "stopped") && !monitor_alive {
                let code = rec.exit_code.unwrap_or(0);
                ctr.exit_code = code;
                ctr.finished_at = rec
                    .finished_at
                    .unwrap_or_else(|| Utc::now().timestamp_nanos_opt().unwrap_or(0));
                ctr.state = CriContainerState::ContainerExited;
                if ctr.stopped_by_user || rec.stopped_by_user {
                    ctr.reason = "Stopped".into();
                } else {
                    ctr.reason = if code == 0 { "Completed" } else { "Error" }.into();
                }
                if !rec.message.is_empty() {
                    ctr.message = rec.message.clone();
                }
                if code != 0 && !ctr.stopped_by_user && !rec.stopped_by_user {
                    let cname = ctr
                        .config
                        .metadata
                        .as_ref()
                        .map(|m| m.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| cid.clone());
                    let img = ctr
                        .config
                        .image
                        .as_ref()
                        .map(|i| i.image.clone())
                        .unwrap_or_default();
                    crate::service::web_ui::alerts::spawn_crash_alert(
                        alert_hook,
                        cid.clone(),
                        cname,
                        img,
                        code,
                        rec.message.clone(),
                    );
                }
                save_persisted_store(&state_dir, &guard);
                break;
            }

            if dirty {
                save_persisted_store(&state_dir, &guard);
            }
        }
    })
}

/// Writes the stop sentinel (`stop.requested`) before sending SIGTERM so the detached monitor
/// does not auto-restart the container once it exits.
pub(crate) fn request_detached_stop(state_dir: &Path, cid: &str) {
    let mon_state = FileMonitorState::new(monitors_root(state_dir));
    if mon_state.load(cid).is_some() {
        let _ = mon_state.request_stop(cid);
    }
}

/// Signals a detached monitor to stop (preventing auto-restart) and waits briefly for its
/// `ForkedPortProxies` to release host ports cleanly.
pub(crate) async fn stop_detached_monitor(state_dir: &Path, cid: &str) {
    let mon_state = FileMonitorState::new(monitors_root(state_dir));
    if mon_state.load(cid).is_none() {
        return;
    }
    let _ = mon_state.request_stop(cid);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match mon_state.load(cid) {
            Some(rec) if rec.monitor_pid.is_some_and(pid_alive) => {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            _ => break,
        }
    }
}

/// Tears down any lingering detached monitor process and deletes its monitor state directory.
pub(crate) fn remove_detached_monitor(state_dir: &Path, cid: &str) {
    let mon_state = FileMonitorState::new(monitors_root(state_dir));
    if let Some(rec) = mon_state.load(cid) {
        let _ = mon_state.request_stop(cid);
        if let Some(mpid) = rec.monitor_pid
            && pid_alive(mpid)
        {
            unsafe { libc::kill(mpid, libc::SIGKILL) };
        }
    }
    let _ = fs::remove_dir_all(mon_state.container_dir(cid));
    info!(container_id = %cid, "cleaned up detached monitor state");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ports_and_detects_duplicates_and_ephemeral() {
        let (specs, eph) = parse_and_validate_ports(Some("0:80/tcp,18081:81/udp")).unwrap();
        assert_eq!(specs, vec!["0:80/tcp", "18081:81/udp"]);
        assert!(eph);

        let dup = parse_and_validate_ports(Some("18082:80/tcp,18082:81/tcp")).unwrap_err();
        assert_eq!(dup.code(), tonic::Code::AlreadyExists);

        let bad = parse_and_validate_ports(Some("not-a-port")).unwrap_err();
        assert_eq!(bad.code(), tonic::Code::InvalidArgument);
    }
}
