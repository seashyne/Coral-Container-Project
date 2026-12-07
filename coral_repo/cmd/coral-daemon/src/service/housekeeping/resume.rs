//! Boot Live-Restore re-attach (0 ms downtime across `coral-daemon` upgrades) and
//! Auto-Resume for stopped `--restart always` / `--restart unless-stopped` containers.

use crate::service::CoralDaemonService;
use crate::service::supervisor::RestartPolicy;
use crate::service::supervisor::live_restore::{
    LiveRestoreLaunch, launch_detached_monitor, spawn_monitor_watcher,
};
use chrono::Utc;
use coral_api::ContainerState as CriContainerState;
use std::path::PathBuf;
use tracing::{info, warn};

struct ResumeCandidate {
    cid: String,
    name: String,
    image: String,
    bundle_dir: PathBuf,
    log_path: PathBuf,
    ports_spec: Option<String>,
    is_bridge: bool,
    restart_policy: String,
    backoff_ms: u64,
    vswitch_attach: Option<(String, String)>,
}

impl CoralDaemonService {
    /// Re-attaches live detached monitors after a daemon upgrade/restart (zero-downtime
    /// Live-Restore) and resumes any stopped `--restart always` / `--restart unless-stopped`
    /// containers (e.g. after a full host reboot).
    pub(crate) fn spawn_boot_auto_resume(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let svc = self.clone();
        handle.spawn(async move {
            let mut live_restore_list: Vec<(String, Option<(String, String)>)> = Vec::new();
            let candidates: Vec<ResumeCandidate> = {
                let mut store = svc.store.write().await;
                let now = Utc::now().timestamp_nanos_opt().unwrap_or(0);
                let mut list = Vec::new();
                for ctr in store.containers.values_mut() {
                    let vswitch_attach = match (
                        ctr.config.labels.get("coral.network.name").cloned(),
                        ctr.config.labels.get("coral.network.ip").cloned(),
                    ) {
                        (Some(net), Some(ip)) => Some((net, ip)),
                        _ => None,
                    };
                    // Step A — True Live-Restore: container's detached monitor survived the
                    // daemon restart/upgrade intact. Re-attach our watcher without touching it!
                    if ctr.state == CriContainerState::ContainerRunning {
                        live_restore_list.push((ctr.id.clone(), vswitch_attach));
                        continue;
                    }
                    if ctr.stopped_by_user || ctr.started_at <= 0 {
                        continue;
                    }
                    let policy = RestartPolicy::parse(&ctr.restart_policy);
                    if !matches!(policy, RestartPolicy::Always | RestartPolicy::UnlessStopped) {
                        continue;
                    }
                    ctr.state = CriContainerState::ContainerRunning;
                    ctr.started_at = now;
                    ctr.restart_count = ctr.restart_count.saturating_add(1);
                    ctr.reason = "BootAutoResume".into();
                    let net_mode = ctr
                        .config
                        .annotations
                        .get("coral.network")
                        .map(String::as_str)
                        .unwrap_or("host");
                    let is_bridge = !net_mode.eq_ignore_ascii_case("host")
                        && !net_mode.eq_ignore_ascii_case("none");
                    let backoff_ms = ctr
                        .config
                        .annotations
                        .get("coral.restart.backoff_ms")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(200)
                        .clamp(25, 10_000);
                    let cname = ctr
                        .config
                        .metadata
                        .as_ref()
                        .map(|m| m.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| ctr.id.clone());
                    let image = ctr
                        .config
                        .image
                        .as_ref()
                        .map(|i| i.image.clone())
                        .unwrap_or_default();
                    list.push(ResumeCandidate {
                        cid: ctr.id.clone(),
                        name: cname,
                        image,
                        bundle_dir: ctr.bundle_dir.clone(),
                        log_path: ctr.log_path.clone(),
                        ports_spec: ctr.config.annotations.get("coral.ports").cloned(),
                        is_bridge,
                        restart_policy: ctr.restart_policy.clone(),
                        backoff_ms,
                        vswitch_attach,
                    });
                }
                if !list.is_empty() {
                    svc.persist_state(&store);
                }
                list
            };

            // Re-attach watchers to live-restored containers (0 ms downtime).
            for (cid, vswitch_attach) in live_restore_list {
                info!(container_id = %cid, "live-restoring running container after daemon restart");
                let watcher =
                    spawn_monitor_watcher(cid.clone(), svc.cfg.state_dir.clone(), svc.store.clone());
                if let Some((net_name, ip_str)) = vswitch_attach {
                    svc.spawn_vswitch_attach(cid.clone(), net_name, ip_str);
                }
                if let Some(prev) = svc.store.write().await.supervisors.insert(cid, watcher) {
                    prev.abort();
                }
            }

            // Boot Auto-Resume for stopped `--restart always` / `unless-stopped` containers.
            let runtime_root = svc.runtime_root();
            for cand in candidates {
                info!(container_id = %cand.cid, "auto-resuming container after daemon boot");
                match launch_detached_monitor(LiveRestoreLaunch {
                    cid: cand.cid.clone(),
                    name: cand.name,
                    image: cand.image,
                    bundle_dir: cand.bundle_dir,
                    log_path: cand.log_path,
                    runtime_root: runtime_root.clone(),
                    state_dir: svc.cfg.state_dir.clone(),
                    coral_bin: svc.cfg.coral_bin.clone(),
                    restart_policy: cand.restart_policy,
                    backoff_ms: cand.backoff_ms,
                    ports_spec: cand.ports_spec,
                    is_bridge: cand.is_bridge,
                    log_policy: svc.current_log_policy(),
                })
                .await
                {
                    Ok(resolved_ports) => {
                        if let Some(specs) = resolved_ports {
                            let mut store = svc.store.write().await;
                            if let Some(ctr) = store.containers.get_mut(&cand.cid) {
                                ctr.config
                                    .annotations
                                    .insert("coral.ports".into(), specs.join(","));
                            }
                            svc.persist_state(&store);
                        }
                        let watcher = spawn_monitor_watcher(
                            cand.cid.clone(),
                            svc.cfg.state_dir.clone(),
                            svc.store.clone(),
                        );
                        if let Some((net_name, ip_str)) = cand.vswitch_attach {
                            svc.spawn_vswitch_attach(cand.cid.clone(), net_name, ip_str);
                        }
                        if let Some(prev) = svc
                            .store
                            .write()
                            .await
                            .supervisors
                            .insert(cand.cid, watcher)
                        {
                            prev.abort();
                        }
                    }
                    Err(err) => {
                        warn!(container_id = %cand.cid, err = %err, "boot auto-resume skipped");
                    }
                }
            }
        });
    }
}
