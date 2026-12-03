//! Local stop/remove for daemonless containers.

use super::{container_dir, monitor_state};
use anyhow::{Context, Result, bail};
use coral_monitor::state::{MonitorState, pid_alive};
use std::time::{Duration, Instant};

fn signal(pid: i32, sig: i32) {
    if pid > 0 {
        unsafe {
            libc::kill(pid, sig);
        }
    }
}

/// Stops a daemonless container: asks the monitor to stop, then escalates to SIGKILL.
pub fn stop(id: &str, timeout_secs: i64) -> Result<()> {
    let state = monitor_state();
    let record = state
        .reconcile(id)
        .with_context(|| format!("container '{id}' not found in daemonless state"))?;
    if !record.is_active() {
        println!("{id} is already stopped");
        return Ok(());
    }
    // Ask the monitor to stop; it forwards SIGTERM to the container. Never signal the
    // monitor directly here, or it would die before it can tear the container down.
    state.request_stop(id)?;

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 300) as u64);
    while Instant::now() < deadline {
        if let Some(r) = state.load(id)
            && !r.is_active()
        {
            println!("{id} stopped");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // Escalate: kill the monitor and the container process.
    if let Some(r) = state.load(id) {
        signal(r.monitor_pid.unwrap_or(0), libc::SIGKILL);
        signal(r.pid.unwrap_or(0), libc::SIGKILL);
        state.update(id, &mut |rec| {
            rec.state = "stopped".into();
            rec.stopped_by_user = true;
        })?;
    }
    println!("{id} killed after {timeout_secs}s timeout");
    Ok(())
}

/// Removes a daemonless container (and its state directory).
pub fn remove(id: &str, force: bool) -> Result<()> {
    let state = monitor_state();
    let record = state
        .reconcile(id)
        .with_context(|| format!("container '{id}' not found in daemonless state"))?;
    if record.is_active() && !force {
        bail!("container '{id}' is running — stop it first or use `coral rm -f {id}`");
    }
    state.request_stop(id)?;
    if record.is_active() || record.monitor_pid.is_some_and(pid_alive) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && record.pid.is_some_and(pid_alive) {
            std::thread::sleep(Duration::from_millis(50));
            if state.load(id).is_some_and(|r| !r.is_active()) {
                break;
            }
        }
        signal(record.pid.unwrap_or(0), libc::SIGKILL);
        signal(record.monitor_pid.unwrap_or(0), libc::SIGKILL);
    }
    // Kill the monitor even when the record looks inactive: a restarting container
    // spends most of its life in `starting`/`exited` while the monitor is still alive.
    signal(record.monitor_pid.unwrap_or(0), libc::SIGKILL);
    signal(record.pid.unwrap_or(0), libc::SIGKILL);
    state.remove(id)?;
    if container_dir(id).exists() {
        coral_runtime::remove_dir_all_rootless_safe(&container_dir(id))
            .with_context(|| format!("remove container dir for '{id}'"))?;
    }
    println!("{id}");
    Ok(())
}
