//! In-memory state store (`DaemonStore`, `SandboxRecord`, `ManagedContainer`) and
//! name/prefix ID resolvers for `CoralDaemonService`.

use crate::images::StoredImage;
use coral_api::{
    ContainerConfig, ContainerState as CriContainerState, PodSandboxConfig, PodSandboxState,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
pub(crate) struct SandboxRecord {
    pub id: String,
    pub config: PodSandboxConfig,
    pub state: PodSandboxState,
    pub created_at: i64,
    pub pod_ip: Option<String>,
    pub cni_raw_result: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub(crate) struct ManagedContainer {
    pub id: String,
    pub pod_sandbox_id: String,
    pub config: ContainerConfig,
    pub bundle_dir: PathBuf,
    pub rootfs_path: PathBuf,
    pub log_path: PathBuf,
    pub state: CriContainerState,
    pub created_at: i64,
    pub started_at: i64,
    pub finished_at: i64,
    pub exit_code: i32,
    pub reason: String,
    pub message: String,
    pub restart_policy: String,
    pub restart_count: u32,
    pub stopped_by_user: bool,
    pub health_status: String,
    pub health_failing_streak: u32,
}

#[derive(Debug, Default)]
pub(crate) struct DaemonStore {
    pub sandboxes: HashMap<String, SandboxRecord>,
    pub containers: HashMap<String, ManagedContainer>,
    pub port_forwarders: HashMap<String, Vec<JoinHandle<()>>>,
    pub supervisors: HashMap<String, JoinHandle<()>>,
    pub vswitches: HashMap<String, Arc<coral_net::RootlessVSwitch>>,
    pub images: Vec<StoredImage>,
    pub pod_cidr: Option<String>,
    pub auto_gc_runs: u64,
    pub auto_gc_bytes_reclaimed: u64,
    /// Orphaned pod sandboxes reaped by background Auto-GC since daemon start.
    pub auto_gc_pods_reaped: u64,
    /// Optional webhook URL notified on unexpected container crashes (`--alert-webhook`).
    pub alert_webhook: Option<String>,
}

impl DaemonStore {
    /// Resolves a CRI container ID, container `metadata.name` (e.g. `coral run --name foo`),
    /// or unique container ID prefix into the canonical container ID stored in `self.containers`.
    pub(crate) fn resolve_container_id(&self, query: &str) -> Option<String> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        if self.containers.contains_key(q) {
            return Some(q.to_string());
        }
        let mut exact_name: Vec<&ManagedContainer> = self
            .containers
            .values()
            .filter(|c| c.config.metadata.as_ref().is_some_and(|m| m.name == q))
            .collect();
        if !exact_name.is_empty() {
            exact_name.sort_by_key(|c| std::cmp::Reverse(c.created_at));
            if let Some(running) = exact_name
                .iter()
                .find(|c| c.state == CriContainerState::ContainerRunning)
            {
                return Some(running.id.clone());
            }
            return Some(exact_name[0].id.clone());
        }
        if q.len() >= 4 {
            let mut prefix_matches = self.containers.keys().filter(|id| id.starts_with(q));
            if let (Some(first), None) = (prefix_matches.next(), prefix_matches.next()) {
                return Some(first.clone());
            }
        }
        None
    }

    /// Resolves a CRI pod sandbox ID, sandbox `metadata.name`, or unique ID prefix.
    pub(crate) fn resolve_sandbox_id(&self, query: &str) -> Option<String> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        if self.sandboxes.contains_key(q) {
            return Some(q.to_string());
        }
        let mut exact_name: Vec<&SandboxRecord> = self
            .sandboxes
            .values()
            .filter(|s| s.config.metadata.as_ref().is_some_and(|m| m.name == q))
            .collect();
        if !exact_name.is_empty() {
            exact_name.sort_by_key(|s| std::cmp::Reverse(s.created_at));
            return Some(exact_name[0].id.clone());
        }
        if q.len() >= 4 {
            let mut prefix_matches = self.sandboxes.keys().filter(|id| id.starts_with(q));
            if let (Some(first), None) = (prefix_matches.next(), prefix_matches.next()) {
                return Some(first.clone());
            }
        }
        None
    }
}
