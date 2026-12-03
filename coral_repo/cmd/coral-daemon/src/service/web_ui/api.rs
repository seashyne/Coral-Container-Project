//! JSON REST API handlers backing the embedded Coral Mobile Companion PWA.

use crate::images;
use crate::service::CoralDaemonService;
use coral_api::runtime_service_server::RuntimeService;
use coral_api::{
    ContainerState as CriContainerState, ContainerStatusRequest, RemoveContainerRequest,
    StartContainerRequest, StopContainerRequest,
};
use serde_json::{Value, json};
use tonic::Request;

/// Dispatches an authenticated `/api/*` request and returns `(status_line, json_body)`.
pub(super) async fn dispatch_api(
    svc: &CoralDaemonService,
    method: &str,
    path: &str,
    body: &[u8],
) -> (&'static str, String) {
    let trimmed = path.split('?').next().unwrap_or(path);
    match (method, trimmed) {
        ("GET", "/api/overview") => ("200 OK", build_overview(svc).await.to_string()),
        ("GET", "/api/containers") => ("200 OK", list_containers_json(svc).await.to_string()),
        ("GET", "/api/images") => ("200 OK", list_images_json(svc).await.to_string()),
        ("POST", "/api/security/audit") => {
            let report = svc.run_security_audit().await;
            let body = serde_json::to_string(&report).unwrap_or_else(|_| "{}".into());
            ("200 OK", body)
        }
        ("POST", "/api/security/scan") => handle_scan(svc, body).await,
        _ => dispatch_container_route(svc, method, trimmed).await,
    }
}

async fn build_overview(svc: &CoralDaemonService) -> Value {
    let containers = list_containers_value(svc).await;
    let images_val = list_images_value(svc).await;
    let (pods_count, images_bytes) = {
        let store = svc.store.read().await;
        (store.sandboxes.len(), svc.cached_images_dir_size())
    };
    let running = containers
        .iter()
        .filter(|c| c["state"].as_str() == Some("running"))
        .count();
    let audit = svc.run_security_audit().await;
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "rootless": audit.rootless,
        "landlockAbi": audit.landlock_abi,
        "runningContainers": running,
        "totalContainers": containers.len(),
        "imagesCount": images_val.len(),
        "imagesBytes": images_bytes,
        "podsCount": pods_count,
        "containers": containers,
        "images": images_val,
        "audit": audit,
    })
}

async fn list_containers_value(svc: &CoralDaemonService) -> Vec<Value> {
    let store = svc.store.read().await;
    let mut rows: Vec<(i64, Value)> = store
        .containers
        .values()
        .map(|c| {
            let name = c
                .config
                .metadata
                .as_ref()
                .map(|m| m.name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| c.id.clone());
            let image = c
                .config
                .image
                .as_ref()
                .map(|i| i.image.clone())
                .unwrap_or_default();
            let state = match c.state {
                CriContainerState::ContainerCreated => "created",
                CriContainerState::ContainerRunning => "running",
                CriContainerState::ContainerExited => "exited",
                _ => "unknown",
            };
            let paused = c
                .config
                .labels
                .get("coral.paused")
                .is_some_and(|v| v == "true" || v == "1");
            let ip = c
                .config
                .labels
                .get("coral.network.ip")
                .cloned()
                .unwrap_or_default();
            let ports = c
                .config
                .annotations
                .get("coral.ports")
                .cloned()
                .unwrap_or_default();
            (
                c.created_at,
                json!({
                    "id": c.id,
                    "name": name,
                    "image": image,
                    "state": state,
                    "paused": paused,
                    "ip": ip,
                    "ports": ports,
                    "exitCode": c.exit_code,
                    "createdAt": c.created_at,
                }),
            )
        })
        .collect();
    rows.sort_by_key(|(ts, _)| std::cmp::Reverse(*ts));
    rows.into_iter().map(|(_, v)| v).collect()
}

async fn list_containers_json(svc: &CoralDaemonService) -> Value {
    json!({ "containers": list_containers_value(svc).await })
}

async fn list_images_value(svc: &CoralDaemonService) -> Vec<Value> {
    let store = svc.store.read().await;
    store
        .images
        .iter()
        .map(|img| {
            json!({
                "id": img.id,
                "repoTags": img.repo_tags,
                "size": img.size,
            })
        })
        .collect()
}

async fn list_images_json(svc: &CoralDaemonService) -> Value {
    json!({ "images": list_images_value(svc).await })
}

async fn handle_scan(svc: &CoralDaemonService, body: &[u8]) -> (&'static str, String) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return ("400 Bad Request", json!({ "error": "invalid JSON" }).to_string()),
    };
    let image = req
        .get("image")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if image.is_empty() {
        return (
            "400 Bad Request",
            json!({ "error": "image field is required" }).to_string(),
        );
    }
    let offline = req.get("offline").and_then(|v| v.as_bool()).unwrap_or(false);
    match images::scan_image_vulnerabilities(&svc.images_dir, image, offline, None).await {
        Ok(report) => (
            "200 OK",
            serde_json::to_string(&report).unwrap_or_else(|_| "{}".into()),
        ),
        Err(e) => (
            "400 Bad Request",
            json!({ "error": e.to_string() }).to_string(),
        ),
    }
}

async fn dispatch_container_route(
    svc: &CoralDaemonService,
    method: &str,
    path: &str,
) -> (&'static str, String) {
    let Some(rest) = path.strip_prefix("/api/containers/") else {
        return ("404 Not Found", json!({ "error": "not found" }).to_string());
    };
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match (method, segs.as_slice()) {
        ("DELETE", [id]) => {
            let cid = decode_segment(id);
            match svc
                .remove_container(Request::new(RemoveContainerRequest { container_id: cid }))
                .await
            {
                Ok(_) => ("200 OK", json!({ "ok": true }).to_string()),
                Err(e) => ("400 Bad Request", json!({ "error": e.message() }).to_string()),
            }
        }
        ("GET", [id, "logs"]) => {
            let cid = decode_segment(id);
            match svc
                .container_status(Request::new(ContainerStatusRequest {
                    container_id: cid,
                    verbose: true,
                }))
                .await
            {
                Ok(resp) => {
                    let inner = resp.into_inner();
                    let log = inner.info.get("logOutput").cloned().unwrap_or_default();
                    ("200 OK", json!({ "log": log }).to_string())
                }
                Err(e) => ("404 Not Found", json!({ "error": e.message() }).to_string()),
            }
        }
        ("POST", [id, "start"]) => {
            let cid = decode_segment(id);
            match svc
                .start_container(Request::new(StartContainerRequest { container_id: cid }))
                .await
            {
                Ok(_) => ("200 OK", json!({ "ok": true }).to_string()),
                Err(e) => ("400 Bad Request", json!({ "error": e.message() }).to_string()),
            }
        }
        ("POST", [id, "stop"]) => {
            let cid = decode_segment(id);
            match svc
                .stop_container(Request::new(StopContainerRequest {
                    container_id: cid,
                    timeout: 10,
                }))
                .await
            {
                Ok(_) => ("200 OK", json!({ "ok": true }).to_string()),
                Err(e) => ("400 Bad Request", json!({ "error": e.message() }).to_string()),
            }
        }
        ("POST", [id, "restart"]) => {
            let cid = decode_segment(id);
            let _ = svc
                .stop_container(Request::new(StopContainerRequest {
                    container_id: cid.clone(),
                    timeout: 10,
                }))
                .await;
            match svc
                .start_container(Request::new(StartContainerRequest { container_id: cid }))
                .await
            {
                Ok(_) => ("200 OK", json!({ "ok": true }).to_string()),
                Err(e) => ("400 Bad Request", json!({ "error": e.message() }).to_string()),
            }
        }
        ("POST", [id, "pause"]) => {
            let cid = decode_segment(id);
            match svc.pause_container(&cid).await {
                Ok(_) => ("200 OK", json!({ "ok": true }).to_string()),
                Err(e) => ("400 Bad Request", json!({ "error": e.message() }).to_string()),
            }
        }
        ("POST", [id, "unpause"]) => {
            let cid = decode_segment(id);
            match svc.unpause_container(&cid).await {
                Ok(_) => ("200 OK", json!({ "ok": true }).to_string()),
                Err(e) => ("400 Bad Request", json!({ "error": e.message() }).to_string()),
            }
        }
        _ => ("404 Not Found", json!({ "error": "not found" }).to_string()),
    }
}

fn decode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val as char);
            i += 3;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}
