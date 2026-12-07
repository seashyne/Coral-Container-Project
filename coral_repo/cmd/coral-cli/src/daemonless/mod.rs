//! Daemonless container support (`coral run -d --local`): a per-container monitor process
//! supervises the container, and all state lives under the durable state root.

pub mod compose;
pub mod lifecycle;
pub mod logs;
pub mod prune;
pub mod ps;
pub mod run;

use anyhow::{Context, Result};
use coral_monitor::state::{FileMonitorState, MonitorState};
use coral_runtime::store::default_persistent_state_root;
use std::path::{Path, PathBuf};

/// Root holding `<id>/{state.json,monitor.json,bundle,logs}` for daemonless containers.
///
/// `CORAL_STATE_ROOT` overrides the location (used by tests); otherwise the durable
/// per-user state root is used so containers survive a reboot.
pub fn state_root() -> PathBuf {
    std::env::var_os("CORAL_STATE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_persistent_state_root().join("containers"))
}

pub fn monitor_state() -> FileMonitorState {
    FileMonitorState::new(state_root())
}

/// Path of the container directory for `id` under the daemonless root.
pub fn container_dir(id: &str) -> PathBuf {
    state_root().join(id)
}

/// `true` when `id` is owned by the daemonless root.
pub fn owns(id: &str) -> bool {
    container_dir(id).join("monitor.json").is_file()
}

/// Spawns the detached monitor process for `id` and returns its PID.
pub fn spawn_monitor(id: &str) -> Result<i32> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().context("resolve coral executable")?;
    let root = state_root();
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(container_dir(id).join("monitor.log"))
        .context("open monitor log")?;

    let mut cmd = Command::new(exe);
    cmd.arg("__monitor")
        .arg("--id")
        .arg(id)
        .arg("--root")
        .arg(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    unsafe {
        cmd.pre_exec(|| {
            // New session: the monitor survives the CLI and owns its own process group.
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().context("spawn container monitor")?;
    Ok(child.id() as i32)
}

/// Runs the supervision loop for `id` (the hidden `coral __monitor` entry point).
pub fn run_monitor_process(id: &str, root: &Path, runtime_root: Option<&Path>) -> Result<()> {
    let state = FileMonitorState::new(root);
    let record = state
        .load(id)
        .with_context(|| format!("load monitor record for '{id}'"))?;
    // OCI runtime state lives in a subdirectory by default so `coral delete` can never remove the
    // monitor record, bundle, or logs of the container it belongs to. When invoked by
    // `coral-daemon` (live-restore shim), `--runtime-root` points directly at the daemon's
    // OCI state root so exec/stats/top/pause/kill all read the live container state seamlessly.
    let cfg = coral_monitor::MonitorConfig {
        coral_bin: std::env::current_exe().context("resolve coral executable")?,
        runtime_root: runtime_root
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.join(id).join("oci")),
        containers_root: root.to_path_buf(),
        log_policy: coral_monitor::LogRotationPolicy::default(),
    };
    crate::dispatch::run_async(coral_monitor::run_monitor(record, state, cfg))
}
