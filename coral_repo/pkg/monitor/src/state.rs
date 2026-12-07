//! Per-container monitor state: one `monitor.json` per container, written atomically,
//! plus a `stop.requested` sentinel used by `coral stop` in daemonless mode.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Durable description of a supervised container (daemonless mode).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorRecord {
    pub id: String,
    pub name: String,
    pub image: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    /// `starting`, `running`, `exited`, or `stopped`.
    pub state: String,
    #[serde(default)]
    pub pid: Option<i32>,
    #[serde(default)]
    pub monitor_pid: Option<i32>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub restarts: u32,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    #[serde(default)]
    pub health: Option<String>,
    #[serde(default)]
    pub health_fail_streak: u32,
    #[serde(default)]
    pub stopped_by_user: bool,
    #[serde(default)]
    pub auto_remove: bool,
    #[serde(default)]
    pub restart_policy: String,
    #[serde(default)]
    pub backoff_ms: u64,
    pub bundle: PathBuf,
    pub log_path: PathBuf,
    #[serde(default)]
    pub ports: Vec<String>,
    #[serde(default)]
    pub network: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Virtual IP allocated by the network broker (custom networks only).
    #[serde(default)]
    pub ip: Option<String>,
    /// Fingerprint of the creation arguments (Compose uses it to decide whether to recreate).
    #[serde(default)]
    pub config_hash: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub message: String,
    /// Optional per-container log rotation byte cap (`Some(0)` disables rotation).
    #[serde(default)]
    pub log_max_size_bytes: Option<u64>,
    /// Optional per-container rotated log file archive count.
    #[serde(default)]
    pub log_max_files: Option<usize>,
    /// Attach rootless bridge internet egress (`slirp4netns`/`passt`) inside the monitor.
    #[serde(default)]
    pub enable_egress: bool,
    /// Skip daemonless `coral __net-broker` management (used when `coral-daemon` owns vswitch).
    #[serde(default)]
    pub skip_network_broker: bool,
}

impl MonitorRecord {
    /// `true` when the record describes a container that should be alive.
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "starting" | "running")
    }
}

/// Backend the supervision loop mutates (in-memory for the daemon, files for daemonless).
pub trait MonitorState: Send + Sync {
    fn load(&self, id: &str) -> Option<MonitorRecord>;
    fn update(&self, id: &str, f: &mut dyn FnMut(&mut MonitorRecord)) -> io::Result<()>;
    fn should_stop(&self, id: &str) -> bool;
}

/// File-backed [`MonitorState`] rooted at `<state_root>/containers`.
#[derive(Debug, Clone)]
pub struct FileMonitorState {
    root: PathBuf,
}

impl FileMonitorState {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn container_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("monitor.json")
    }

    fn stop_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("stop.requested")
    }

    pub fn create(&self, record: &MonitorRecord) -> io::Result<()> {
        fs::create_dir_all(self.container_dir(&record.id))?;
        self.write(record)
    }

    fn write(&self, record: &MonitorRecord) -> io::Result<()> {
        let dir = self.container_dir(&record.id);
        fs::create_dir_all(&dir)?;
        let json = serde_json::to_vec_pretty(record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.record_path(&record.id), &json)
    }

    /// All records currently on disk (unreconciled).
    pub fn list(&self) -> Vec<MonitorRecord> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut out: Vec<MonitorRecord> = entries
            .flatten()
            .filter_map(|e| fs::read_to_string(e.path().join("monitor.json")).ok())
            .filter_map(|raw| serde_json::from_str(&raw).ok())
            .collect();
        out.sort_by_key(|r| r.created_at);
        out
    }

    pub fn request_stop(&self, id: &str) -> io::Result<()> {
        fs::create_dir_all(self.container_dir(id))?;
        fs::write(self.stop_path(id), b"stop")
    }

    pub fn clear_stop(&self, id: &str) -> io::Result<()> {
        match fs::remove_file(self.stop_path(id)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub fn remove(&self, id: &str) -> io::Result<()> {
        let dir = self.container_dir(id);
        if !dir.exists() {
            return Ok(());
        }
        coral_runtime::remove_dir_all_rootless_safe(&dir)
            .map_err(|e| io::Error::other(format!("remove '{}': {e}", dir.display())))
    }

    /// Marks records whose monitor or container process died as `exited`/`stopped`.
    pub fn reconcile(&self, id: &str) -> Option<MonitorRecord> {
        let mut record = self.load(id)?;
        let monitor_alive = record.monitor_pid.is_some_and(pid_alive);
        let container_alive = record.pid.is_some_and(pid_alive);
        if record.is_active() && !monitor_alive {
            record.state = "exited".into();
            record.message = "monitor-lost".into();
            record.finished_at.get_or_insert_with(now_nanos);
            let _ = self.write(&record);
        } else if record.state == "running" && !container_alive {
            record.state = "stopped".into();
            record.finished_at.get_or_insert_with(now_nanos);
            let _ = self.write(&record);
        }
        Some(record)
    }

    /// Reconciles every record and returns the survivors.
    pub fn reconcile_all(&self) -> Vec<MonitorRecord> {
        self.list()
            .into_iter()
            .filter_map(|r| self.reconcile(&r.id))
            .collect()
    }
}

impl MonitorState for FileMonitorState {
    fn load(&self, id: &str) -> Option<MonitorRecord> {
        let raw = fs::read_to_string(self.record_path(id)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    fn update(&self, id: &str, f: &mut dyn FnMut(&mut MonitorRecord)) -> io::Result<()> {
        let Some(mut record) = self.load(id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no monitor record for '{id}'"),
            ));
        };
        f(&mut record);
        self.write(&record)
    }

    fn should_stop(&self, id: &str) -> bool {
        self.stop_path(id).exists()
    }
}

pub fn now_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

pub fn pid_alive(pid: i32) -> bool {
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("monitor.json"),
        std::process::id()
    ));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> MonitorRecord {
        MonitorRecord {
            id: id.into(),
            name: id.into(),
            image: "alpine:3.20".into(),
            project: None,
            service: None,
            state: "running".into(),
            pid: None,
            monitor_pid: Some(std::process::id() as i32),
            exit_code: None,
            restarts: 0,
            started_at: Some(now_nanos()),
            finished_at: None,
            health: None,
            health_fail_streak: 0,
            stopped_by_user: false,
            auto_remove: false,
            restart_policy: "no".into(),
            backoff_ms: 0,
            bundle: PathBuf::from("/tmp/bundle"),
            log_path: PathBuf::from("/tmp/container.log"),
            ports: vec![],
            network: "host".into(),
            aliases: vec![],
            ip: None,
            config_hash: None,
            created_at: now_nanos(),
            message: String::new(),
            log_max_size_bytes: None,
            log_max_files: None,
            enable_egress: false,
            skip_network_broker: false,
        }
    }

    #[test]
    fn round_trips_and_updates() {
        let dir = tempfile::tempdir().unwrap();
        let state = FileMonitorState::new(dir.path());
        state.create(&record("c1")).unwrap();
        assert_eq!(state.load("c1").unwrap().state, "running");

        state
            .update("c1", &mut |r| {
                r.restarts = 2;
                r.exit_code = Some(137);
            })
            .unwrap();
        let loaded = state.load("c1").unwrap();
        assert_eq!(loaded.restarts, 2);
        assert_eq!(loaded.exit_code, Some(137));
        assert_eq!(state.list().len(), 1);
    }

    #[test]
    fn stop_request_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let state = FileMonitorState::new(dir.path());
        state.create(&record("c2")).unwrap();
        assert!(!state.should_stop("c2"));
        state.request_stop("c2").unwrap();
        assert!(state.should_stop("c2"));
        state.clear_stop("c2").unwrap();
        assert!(!state.should_stop("c2"));
    }

    #[test]
    fn reconcile_marks_lost_monitor_exited() {
        let dir = tempfile::tempdir().unwrap();
        let state = FileMonitorState::new(dir.path());
        let mut rec = record("c3");
        rec.monitor_pid = Some(999_999); // no such process
        state.create(&rec).unwrap();
        let reconciled = state.reconcile("c3").unwrap();
        assert_eq!(reconciled.state, "exited");
        assert_eq!(reconciled.message, "monitor-lost");
    }

    #[test]
    fn remove_deletes_the_container_directory() {
        let dir = tempfile::tempdir().unwrap();
        let state = FileMonitorState::new(dir.path());
        state.create(&record("c4")).unwrap();
        state.remove("c4").unwrap();
        assert!(!state.container_dir("c4").exists());
        assert!(state.load("c4").is_none());
    }
}
