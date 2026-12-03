//! Background healthcheck loop for daemonless containers (`coral.health.*` annotations).

use crate::state::{FileMonitorState, MonitorState};
use coral_oci::OciSpec;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::task::JoinHandle;

/// Parsed healthcheck configuration from the container's OCI annotations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthConfig {
    pub cmd: String,
    pub interval: Duration,
    pub retries: u32,
}

impl HealthConfig {
    pub fn from_spec(spec: &Option<OciSpec>) -> Option<Self> {
        let spec = spec.as_ref()?;
        let cmd = spec.annotations.get("coral.health.cmd")?.clone();
        if cmd.trim().is_empty() {
            return None;
        }
        let interval_ms = spec
            .annotations
            .get("coral.health.interval_ms")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(5_000);
        let retries = spec
            .annotations
            .get("coral.health.retries")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(3);
        Some(Self {
            cmd,
            interval: Duration::from_millis(interval_ms.max(200)),
            retries: retries.max(1),
        })
    }
}

/// Probes the container until the returned task is aborted (container exit or stop).
pub fn spawn_health_loop(
    coral_bin: PathBuf,
    runtime_root: PathBuf,
    cid: String,
    cfg: HealthConfig,
    state: FileMonitorState,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(cfg.interval).await;
            let ok = Command::new(&coral_bin)
                .arg("--root")
                .arg(&runtime_root)
                .args(["exec", "--local", &cid, "--", "/bin/sh", "-c", &cfg.cmd])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false);

            let updated = state.update(&cid, &mut |r| {
                if ok {
                    r.health = Some("healthy".into());
                    r.health_fail_streak = 0;
                } else {
                    r.health_fail_streak += 1;
                    r.health = Some(
                        if r.health_fail_streak >= cfg.retries {
                            "unhealthy"
                        } else {
                            "starting"
                        }
                        .into(),
                    );
                }
            });
            if updated.is_err() {
                break;
            }
        }
    })
}
