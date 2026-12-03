//! `coral system prune` for the daemonless state root: stopped containers, orphan monitors
//! (no `monitor.json`), orphan network brokers (network deleted) and their leftover state.

use crate::daemonless::{container_dir, lifecycle, monitor_state, state_root};
use anyhow::Result;
use coral_monitor::state::MonitorState;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
pub struct PruneReport {
    pub containers: usize,
    pub monitors: usize,
    pub brokers: usize,
    pub network_dirs: usize,
    pub bytes: u64,
}

impl PruneReport {
    pub fn total(&self) -> usize {
        self.containers + self.monitors + self.brokers + self.network_dirs
    }

    pub fn print(&self) {
        if self.total() == 0 {
            println!("Daemonless: nothing to prune");
            return;
        }
        println!(
            "Daemonless: removed {} stopped container(s), reaped {} monitor(s) and {} broker(s), \
             dropped {} stale network dir(s), reclaimed {:.1} MB",
            self.containers,
            self.monitors,
            self.brokers,
            self.network_dirs,
            self.bytes as f64 / (1024.0 * 1024.0)
        );
    }
}

/// Prunes the daemonless state root. Running or restarting containers are never touched.
pub fn prune_daemonless() -> Result<PruneReport> {
    let mut report = PruneReport::default();
    let root = state_root();
    let state = monitor_state();

    // 1. Containers that are no longer supervised: inactive *and* their monitor is gone.
    for record in state.reconcile_all() {
        if record.is_active() || record.monitor_pid.is_some_and(is_live) {
            continue;
        }
        let size = coral_daemon::images::dir_size(&container_dir(&record.id));
        if lifecycle::remove(&record.id, true).is_ok() {
            report.containers += 1;
            report.bytes += size;
        }
    }

    // 2. Monitors whose container record vanished (manual `rm -rf`, wiped state root).
    for proc in coral_processes("__monitor") {
        if arg_value(&proc.args, "--root") != Some(root.to_string_lossy().as_ref()) {
            continue;
        }
        let Some(id) = arg_value(&proc.args, "--id") else {
            continue;
        };
        if state.load(id).is_some() {
            continue;
        }
        if terminate(proc.pid) {
            report.monitors += 1;
        }
    }

    // 3. Brokers for networks that no longer exist, plus their leftover state directories.
    let known: HashSet<String> = coral_net::list_networks()
        .into_iter()
        .map(|n| n.name.to_ascii_lowercase())
        .collect();
    for proc in coral_processes("__net-broker") {
        if arg_value(&proc.args, "--root") != Some(root.to_string_lossy().as_ref()) {
            continue;
        }
        let Some(network) = arg_value(&proc.args, "--network") else {
            continue;
        };
        if known.contains(&network.to_ascii_lowercase()) {
            continue;
        }
        if terminate(proc.pid) {
            report.brokers += 1;
        }
    }
    for dir in stale_network_dirs(&root, &known) {
        let size = coral_daemon::images::dir_size(&dir);
        if coral_runtime::remove_dir_all_rootless_safe(&dir).is_ok() {
            report.network_dirs += 1;
            report.bytes += size;
        }
    }

    Ok(report)
}

struct CoralProc {
    pid: i32,
    args: Vec<String>,
}

/// Lists live Coral helper processes whose argv contains `tag` (e.g. `__monitor`).
fn coral_processes(tag: &str) -> Vec<CoralProc> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if pid <= 1 || pid == std::process::id() as i32 {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = raw
            .split(|byte| *byte == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect();
        if args.iter().any(|arg| arg == tag) && !is_zombie(pid) {
            found.push(CoralProc { pid, args });
        }
    }
    found
}

fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg == flag)?;
    args.get(index + 1).map(String::as_str)
}

fn is_live(pid: i32) -> bool {
    coral_monitor::state::pid_alive(pid) && !is_zombie(pid)
}

fn is_zombie(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    stat.rsplit_once(')')
        .map(|(_, rest)| rest.trim_start().starts_with('Z'))
        .unwrap_or(false)
}

/// Sends SIGTERM, then SIGKILL after 500ms if the process is still there.
fn terminate(pid: i32) -> bool {
    if !is_live(pid) {
        return false;
    }
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..10 {
        if !is_live(pid) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    unsafe { libc::kill(pid, libc::SIGKILL) };
    true
}

fn networks_root(containers_root: &Path) -> Option<PathBuf> {
    containers_root
        .parent()
        .map(|parent| parent.join("networks"))
}

/// Broker state directories for networks that are not in the registry.
fn stale_network_dirs(containers_root: &Path, known: &HashSet<String>) -> Vec<PathBuf> {
    let Some(root) = networks_root(containers_root) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| path.join("broker.lock").exists() || path.join("members").is_dir())
        .filter(|path| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            !known.contains(&name)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_flag_values_from_argv() {
        let args: Vec<String> = ["coral", "__monitor", "--id", "web", "--root", "/tmp/x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(arg_value(&args, "--id"), Some("web"));
        assert_eq!(arg_value(&args, "--root"), Some("/tmp/x"));
        assert_eq!(arg_value(&args, "--missing"), None);
    }

    #[test]
    fn finds_only_broker_dirs_for_deleted_networks() {
        let tmp = tempfile::tempdir().unwrap();
        let containers = tmp.path().join("containers");
        let networks = tmp.path().join("networks");
        std::fs::create_dir_all(&containers).unwrap();

        let stale = networks.join("old");
        std::fs::create_dir_all(stale.join("members")).unwrap();
        let live = networks.join("backend");
        std::fs::create_dir_all(live.join("members")).unwrap();
        // A directory without broker markers must never be removed.
        let unrelated = networks.join("notes");
        std::fs::create_dir_all(&unrelated).unwrap();

        let known: HashSet<String> = ["backend".to_string()].into_iter().collect();
        let found = stale_network_dirs(&containers, &known);
        assert_eq!(found, vec![stale]);
    }
}
