//! Embedded Coral Mobile Companion PWA & HTTP/1.1 REST API (`--web-listen`).
//!
//! Serves a mobile-first Progressive Web App directly from `coral-daemon` with zero
//! external runtime dependencies, strict CSP / Fetch Metadata / clickjacking headers,
//! and constant-time Bearer token enforcement matching `coral-daemon --auth-token`.

pub mod alerts;
mod api;

use super::CoralDaemonService;
use super::nextgen::constant_time_eq;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tracing::warn;

const INDEX_HTML: &str = include_str!("assets/index.html");
const APP_CSS: &str = include_str!("assets/app.css");
const API_JS: &str = include_str!("assets/api.js");
const APP_JS: &str = include_str!("assets/app.js");
const MANIFEST_JSON: &str = include_str!("assets/manifest.webmanifest");
const SW_JS: &str = include_str!("assets/sw.js");
const ICON_SVG: &str = include_str!("assets/icon.svg");

const CSP_HEADER: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

/// Serves the embedded Coral Mobile PWA and JSON API on `listener` until `shutdown_rx` fires.
pub async fn serve_web_ui(
    svc: CoralDaemonService,
    listener: TcpListener,
    auth_token: Option<Arc<String>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            accept = listener.accept() => {
                let (stream, _) = match accept {
                    Ok(pair) => pair,
                    Err(e) => {
                        warn!(err = %e, "web UI listener accept failed");
                        continue;
                    }
                };
                let svc_c = svc.clone();
                let tok_c = auth_token.clone();
                tokio::spawn(async move {
                    handle_connection(stream, svc_c, tok_c).await;
                });
            }
        }
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    svc: CoralDaemonService,
    auth_token: Option<Arc<String>>,
) {
    let Some((method, path, headers, body)) = read_http_request(&mut stream).await else {
        return;
    };

    // Fetch Metadata resource isolation (reject cross-site non-navigational API calls before auth).
    if path.starts_with("/api/")
        && let Some(site) = headers.get("sec-fetch-site")
        && site.eq_ignore_ascii_case("cross-site")
    {
        write_response(
            &mut stream,
            "403 Forbidden",
            "application/json",
            b"{\"error\":\"cross-site API request blocked\"}",
        )
        .await;
        return;
    }

    // Static PWA shell assets (public so the login screen can render cleanly).
    if method == "GET" {
        match path.split('?').next().unwrap_or(&path) {
            "/" | "/index.html" => {
                write_response(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML.as_bytes()).await;
                return;
            }
            "/app.css" => {
                write_response(&mut stream, "200 OK", "text/css; charset=utf-8", APP_CSS.as_bytes()).await;
                return;
            }
            "/api.js" => {
                write_response(&mut stream, "200 OK", "application/javascript; charset=utf-8", API_JS.as_bytes()).await;
                return;
            }
            "/app.js" => {
                write_response(&mut stream, "200 OK", "application/javascript; charset=utf-8", APP_JS.as_bytes()).await;
                return;
            }
            "/manifest.webmanifest" => {
                write_response(&mut stream, "200 OK", "application/manifest+json; charset=utf-8", MANIFEST_JSON.as_bytes()).await;
                return;
            }
            "/sw.js" => {
                write_response(&mut stream, "200 OK", "application/javascript; charset=utf-8", SW_JS.as_bytes()).await;
                return;
            }
            "/icon.svg" => {
                write_response(&mut stream, "200 OK", "image/svg+xml", ICON_SVG.as_bytes()).await;
                return;
            }
            "/api/health" => {
                let payload = serde_json::json!({
                    "ok": true,
                    "version": env!("CARGO_PKG_VERSION"),
                    "authRequired": auth_token.is_some(),
                })
                .to_string();
                write_response(&mut stream, "200 OK", "application/json", payload.as_bytes()).await;
                return;
            }
            _ => {}
        }
    }

    if path.starts_with("/api/") {
        if let Some(expected) = auth_token.as_deref() {
            let provided = headers
                .get("authorization")
                .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
                .unwrap_or("");
            if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
                write_response(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    b"{\"error\":\"invalid or missing Bearer token\"}",
                )
                .await;
                return;
            }
        }
        let (status, json_body) = api::dispatch_api(&svc, &method, &path, &body).await;
        write_response(&mut stream, status, "application/json", json_body.as_bytes()).await;
        return;
    }

    write_response(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"Not Found\n").await;
}

async fn read_http_request(
    stream: &mut TcpStream,
) -> Option<(String, String, HashMap<String, String>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    };

    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .min(1024 * 1024);

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Some((method, path, headers, body))
}

async fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Content-Security-Policy: {CSP_HEADER}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\n\
         Permissions-Policy: camera=(), geolocation=(), microphone=()\r\n\
         Vary: Sec-Fetch-Dest, Sec-Fetch-Mode, Sec-Fetch-Site\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CoralDaemonConfig;
    use tempfile::tempdir;

    async fn http_call(addr: std::net::SocketAddr, raw: &str) -> String {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn serves_mobile_pwa_and_enforces_bearer_token_and_fetch_metadata() {
        let tmp = tempdir().unwrap();
        let svc = CoralDaemonService::new(CoralDaemonConfig {
            state_dir: tmp.path().to_path_buf(),
            images_dir: None,
            coral_bin: std::path::PathBuf::from("coral"),
            default_rootfs: None,
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = watch::channel(false);
        let handle = tokio::spawn(serve_web_ui(
            svc.clone(),
            listener,
            Some(Arc::new("pwa-secret-210".into())),
            rx,
        ));

        // 1. PWA shell + manifest + icon load with security headers
        let root = http_call(addr, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(root.starts_with("HTTP/1.1 200 OK"));
        assert!(root.contains("Content-Security-Policy:"));
        assert!(root.contains("X-Frame-Options: DENY"));
        assert!(root.contains("Coral Mobile"));

        let manifest = http_call(addr, "GET /manifest.webmanifest HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(manifest.starts_with("HTTP/1.1 200 OK"));
        assert!(manifest.contains("\"display\": \"standalone\""));

        // 2. Unauthenticated /api/overview is rejected with 401
        let unauth = http_call(addr, "GET /api/overview HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized"));

        // 3. Cross-site Fetch Metadata is rejected with 403 before auth
        let xsite = http_call(
            addr,
            "GET /api/overview HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: cross-site\r\nAuthorization: Bearer pwa-secret-210\r\n\r\n",
        )
        .await;
        assert!(xsite.starts_with("HTTP/1.1 403 Forbidden"));

        // 4. Authenticated /api/overview returns live JSON + CIS audit score
        let authed = http_call(
            addr,
            "GET /api/overview HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer pwa-secret-210\r\n\r\n",
        )
        .await;
        assert!(authed.starts_with("HTTP/1.1 200 OK"));
        let body = authed.split("\r\n\r\n").nth(1).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
        assert!(parsed["audit"]["score"].as_u64().unwrap_or(0) >= 80);

        let _ = tx.send(true);
        let _ = handle.await;
        svc.shutdown().await;
    }
}
