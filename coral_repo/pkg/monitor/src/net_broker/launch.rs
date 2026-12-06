//! On-demand daemonless network broker launcher (`ensure_broker`).

use super::BrokerPaths;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Ensures a broker is running for `network` and returns its socket path.
pub fn ensure_broker(containers_root: &Path, network: &str) -> Result<PathBuf> {
    let paths = BrokerPaths::new(containers_root, network);
    paths.ensure()?;
    if broker_alive(&paths) {
        return Ok(paths.socket);
    }
    spawn_broker(containers_root, network)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if paths.socket.exists() && broker_alive(&paths) {
            return Ok(paths.socket);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    bail!("network broker for '{network}' did not start within 5s")
}

fn broker_alive(paths: &BrokerPaths) -> bool {
    let Ok(raw) = std::fs::read_to_string(&paths.pid_file) else {
        return false;
    };
    let Ok(pid) = raw.trim().parse::<i32>() else {
        return false;
    };
    crate::state::pid_alive(pid) && paths.socket.exists()
}

fn spawn_broker(containers_root: &Path, network: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().context("resolve coral executable")?;
    let paths = BrokerPaths::new(containers_root, network);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.dir.join("broker.log"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("__net-broker")
        .arg("--network")
        .arg(network)
        .arg("--root")
        .arg(containers_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().context("spawn network broker")?;
    Ok(())
}
