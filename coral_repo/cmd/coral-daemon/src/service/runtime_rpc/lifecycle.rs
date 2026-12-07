//! CRI v1 container start/stop/remove/list handlers.

#![allow(clippy::result_large_err)]

use crate::images;
use crate::service::CoralDaemonService;
use crate::service::port_forward::spawn_port_forwarders;
use crate::service::supervisor::live_restore::{
    LiveRestoreLaunch, launch_detached_monitor, remove_detached_monitor, request_detached_stop,
    spawn_monitor_watcher, stop_detached_monitor,
};
use crate::service::supervisor::{SupervisorLaunch, spawn_container_supervisor};
use chrono::Utc;
use coral_api::{
    Container, ContainerState as CriContainerState, ListContainersRequest,
    ListContainersResponse, RemoveContainerRequest, RemoveContainerResponse,
    StartContainerRequest, StartContainerResponse, StopContainerRequest, StopContainerResponse,
};
use std::fs;
use tokio::process::Command;
use tonic::{Request, Response, Status};

pub(super) async fn start_container(
    svc: &CoralDaemonService,
    request: Request<StartContainerRequest>,
) -> Result<Response<StartContainerResponse>, Status> {
    let query = request.into_inner().container_id;
    let (
        id,
        name,
        image,
        bundle_dir,
        rootfs_path,
        log_path,
        ports_spec,
        is_bridge_net,
        restart_policy,
        backoff_ms,
        log_policy,
        vswitch_attach,
        is_wasm,
        wasm_args,
        wasm_envs,
        wasm_fuel,
        wasm_mem_mb,
    ) = {
        let mut store = svc.store.write().await;
        let id = store
            .resolve_container_id(&query)
            .ok_or_else(|| Status::not_found(format!("container '{query}' not found")))?;
        let ctr = store
            .containers
            .get_mut(&id)
            .ok_or_else(|| Status::not_found(format!("container '{query}' not found")))?;
        if ctr.state == CriContainerState::ContainerRunning {
            return Err(Status::failed_precondition(format!(
                "container '{id}' is already RUNNING"
            )));
        }
        ctr.state = CriContainerState::ContainerRunning;
        ctr.stopped_by_user = false;
        ctr.started_at = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let net_mode = ctr
            .config
            .annotations
            .get("coral.network")
            .map(String::as_str)
            .unwrap_or("host");
        let is_bridge =
            !net_mode.eq_ignore_ascii_case("host") && !net_mode.eq_ignore_ascii_case("none");
        let backoff_ms = ctr
            .config
            .annotations
            .get("coral.restart.backoff_ms")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(200)
            .clamp(25, 10_000);
        let mut ctr_log_policy = svc.current_log_policy();
        if let Some(v) = ctr
            .config
            .annotations
            .get("coral.log.max_size_bytes")
            .and_then(|s| s.parse::<u64>().ok())
        {
            ctr_log_policy.max_size_bytes = v;
        }
        if let Some(v) = ctr
            .config
            .annotations
            .get("coral.log.max_files")
            .and_then(|s| s.parse::<usize>().ok())
        {
            ctr_log_policy.max_files = v;
        }
        let is_wasm = CoralDaemonService::is_wasm_container(&ctr.config.annotations, &ctr.rootfs_path);
        let mut wasm_args = Vec::new();
        wasm_args.extend(ctr.config.command.iter().cloned());
        wasm_args.extend(ctr.config.args.iter().cloned());
        let wasm_envs: Vec<String> = ctr
            .config
            .envs
            .iter()
            .map(|kv| format!("{}={}", kv.key, kv.value))
            .collect();
        let wasm_fuel = ctr
            .config
            .annotations
            .get("coral.wasm.fuel")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(50_000_000);
        let wasm_mem_mb = ctr
            .config
            .linux
            .as_ref()
            .and_then(|l| l.resources.as_ref())
            .map(|r| r.memory_limit_in_bytes)
            .filter(|&b| b > 0)
            .map(|b| (b / (1024 * 1024)).max(1) as usize)
            .unwrap_or(64);
        let vswitch_attach = match (
            ctr.config.labels.get("coral.network.name").cloned(),
            ctr.config.labels.get("coral.network.ip").cloned(),
        ) {
            (Some(net), Some(ip)) => Some((net, ip)),
            _ => None,
        };
        let cname = ctr
            .config
            .metadata
            .as_ref()
            .map(|m| m.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.clone());
        let image = ctr
            .config
            .image
            .as_ref()
            .map(|i| i.image.clone())
            .unwrap_or_default();
        let ret = (
            id,
            cname,
            image,
            ctr.bundle_dir.clone(),
            ctr.rootfs_path.clone(),
            ctr.log_path.clone(),
            ctr.config.annotations.get("coral.ports").cloned(),
            is_bridge,
            ctr.restart_policy.clone(),
            backoff_ms,
            ctr_log_policy,
            vswitch_attach,
            is_wasm,
            wasm_args,
            wasm_envs,
            wasm_fuel,
            wasm_mem_mb,
        );
        svc.persist_state(&store);
        ret
    };

    if is_wasm {
        svc.spawn_wasm_container(
            id,
            rootfs_path,
            log_path,
            wasm_args,
            wasm_envs,
            wasm_fuel,
            wasm_mem_mb,
        );
        return Ok(Response::new(StartContainerResponse {}));
    }

    let runtime_root = svc.runtime_root();
    let sup_handle = if svc.live_restore_enabled() {
        let resolved_ports = match launch_detached_monitor(LiveRestoreLaunch {
            cid: id.clone(),
            name,
            image,
            bundle_dir,
            log_path,
            runtime_root,
            state_dir: svc.cfg.state_dir.clone(),
            coral_bin: svc.cfg.coral_bin.clone(),
            restart_policy,
            backoff_ms,
            ports_spec,
            is_bridge: is_bridge_net,
            log_policy,
        })
        .await
        {
            Ok(ports) => ports,
            Err(status) => {
                let mut store = svc.store.write().await;
                if let Some(ctr) = store.containers.get_mut(&id) {
                    ctr.state = CriContainerState::ContainerExited;
                    ctr.exit_code = 1;
                    ctr.reason = "StartError".into();
                    ctr.message = status.message().to_string();
                    ctr.finished_at = Utc::now().timestamp_nanos_opt().unwrap_or(0);
                }
                svc.persist_state(&store);
                return Err(status);
            }
        };

        if let Some(specs) = resolved_ports {
            let mut store = svc.store.write().await;
            if let Some(ctr) = store.containers.get_mut(&id) {
                ctr.config
                    .annotations
                    .insert("coral.ports".into(), specs.join(","));
            }
            svc.persist_state(&store);
        }
        spawn_monitor_watcher(id.clone(), svc.cfg.state_dir.clone(), svc.store.clone())
    } else {
        if let Some(raw_ports) = ports_spec {
            let forwarders =
                spawn_port_forwarders(&id, &raw_ports, is_bridge_net, &runtime_root).await?;
            if !forwarders.handles.is_empty() {
                svc.store
                    .write()
                    .await
                    .port_forwarders
                    .insert(id.clone(), forwarders.handles);
            }
            if forwarders.had_ephemeral {
                let specs = forwarders
                    .resolved
                    .iter()
                    .map(coral_net::PortMapping::to_spec)
                    .collect::<Vec<_>>()
                    .join(",");
                let mut store = svc.store.write().await;
                if let Some(ctr) = store.containers.get_mut(&id) {
                    ctr.config.annotations.insert("coral.ports".into(), specs);
                }
                svc.persist_state(&store);
            }
        }
        spawn_container_supervisor(SupervisorLaunch {
            cid: id.clone(),
            bundle_dir,
            log_path,
            runtime_root,
            state_dir: svc.cfg.state_dir.clone(),
            coral_bin: svc.cfg.coral_bin.clone(),
            store: svc.store.clone(),
            log_policy,
        })
    };
    if let Some((net_name, ip_str)) = vswitch_attach {
        svc.spawn_vswitch_attach(id.clone(), net_name, ip_str);
    }
    if let Some(prev) = svc.store.write().await.supervisors.insert(id, sup_handle) {
        prev.abort();
    }

    Ok(Response::new(StartContainerResponse {}))
}

pub(super) async fn stop_container(
    svc: &CoralDaemonService,
    request: Request<StopContainerRequest>,
) -> Result<Response<StopContainerResponse>, Status> {
    let query = request.into_inner().container_id;
    let id = {
        let mut store = svc.store.write().await;
        let id = store
            .resolve_container_id(&query)
            .ok_or_else(|| Status::not_found(format!("container '{query}' not found")))?;
        let ctr = store
            .containers
            .get_mut(&id)
            .ok_or_else(|| Status::not_found(format!("container '{query}' not found")))?;
        ctr.stopped_by_user = true;
        svc.persist_state(&store);
        id
    };

    request_detached_stop(&svc.cfg.state_dir, &id);
    let _ = Command::new(&svc.cfg.coral_bin)
        .arg("--root")
        .arg(svc.runtime_root())
        .arg("kill")
        .arg(&id)
        .arg("SIGTERM")
        .output()
        .await;
    stop_detached_monitor(&svc.cfg.state_dir, &id).await;

    let mut store = svc.store.write().await;
    let net_name = store
        .containers
        .get(&id)
        .and_then(|c| c.config.labels.get("coral.network.name").cloned());
    CoralDaemonService::detach_vswitch_port(&store, &id, net_name.as_deref());
    if let Some(handles) = store.port_forwarders.remove(&id) {
        for h in handles {
            h.abort();
        }
    }
    if let Some(ctr) = store.containers.get_mut(&id)
        && ctr.state != CriContainerState::ContainerExited
    {
        ctr.state = CriContainerState::ContainerExited;
        ctr.finished_at = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        ctr.reason = "Stopped".into();
    }
    svc.persist_state(&store);
    Ok(Response::new(StopContainerResponse {}))
}

pub(super) async fn remove_container(
    svc: &CoralDaemonService,
    request: Request<RemoveContainerRequest>,
) -> Result<Response<RemoveContainerResponse>, Status> {
    let query = request.into_inner().container_id;
    let (id, removed) = {
        let mut store = svc.store.write().await;
        let id = store
            .resolve_container_id(&query)
            .ok_or_else(|| Status::not_found(format!("container '{query}' not found")))?;
        if let Some(sup) = store.supervisors.remove(&id) {
            sup.abort();
        }
        if let Some(handles) = store.port_forwarders.remove(&id) {
            for h in handles {
                h.abort();
            }
        }
        let removed = store
            .containers
            .remove(&id)
            .ok_or_else(|| Status::not_found(format!("container '{query}' not found")))?;
        let net_name = removed.config.labels.get("coral.network.name").map(String::as_str);
        CoralDaemonService::detach_vswitch_port(&store, &id, net_name);
        svc.persist_state(&store);
        (id, removed)
    };

    remove_detached_monitor(&svc.cfg.state_dir, &id);
    let _ = Command::new(&svc.cfg.coral_bin)
        .arg("--root")
        .arg(svc.runtime_root())
        .arg("delete")
        .arg("--force")
        .arg(&id)
        .output()
        .await;
    let _ = images::remove_dir_force(&removed.bundle_dir);
    let _ = fs::remove_file(&removed.log_path);
    Ok(Response::new(RemoveContainerResponse {}))
}

pub(super) async fn list_containers(
    svc: &CoralDaemonService,
    request: Request<ListContainersRequest>,
) -> Result<Response<ListContainersResponse>, Status> {
    let filter = request.into_inner().filter;
    let store = svc.store.read().await;
    let containers = store
        .containers
        .values()
        .filter(|c| {
            if let Some(f) = &filter {
                if !f.id.is_empty() && c.id != f.id {
                    return false;
                }
                if !f.pod_sandbox_id.is_empty() && c.pod_sandbox_id != f.pod_sandbox_id {
                    return false;
                }
                for (k, v) in &f.label_selector {
                    if c.config.labels.get(k) != Some(v) {
                        return false;
                    }
                }
            }
            true
        })
        .map(|c| Container {
            id: c.id.clone(),
            pod_sandbox_id: c.pod_sandbox_id.clone(),
            metadata: c.config.metadata.clone(),
            image: c.config.image.clone(),
            image_ref: c.rootfs_path.to_string_lossy().into_owned(),
            state: c.state as i32,
            created_at: c.created_at,
            labels: c.config.labels.clone(),
            annotations: c.config.annotations.clone(),
        })
        .collect();

    Ok(Response::new(ListContainersResponse { containers }))
}
