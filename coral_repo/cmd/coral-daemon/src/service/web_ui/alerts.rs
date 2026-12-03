//! Container crash & anomaly webhook alerts (`--alert-webhook` / `CORAL_ALERT_WEBHOOK`).
//!
//! Emits a compact JSON payload compatible with Discord (`content`), Slack (`text`),
//! ntfy/Gotify, and custom HTTP webhook receivers.

use chrono::Utc;
use serde_json::json;
use std::time::Duration;
use tracing::{debug, warn};

/// Builds a universal webhook JSON payload for an unexpected container exit.
pub fn build_crash_alert_payload(
    container_id: &str,
    container_name: &str,
    image: &str,
    exit_code: i32,
    stderr_tail: &str,
) -> serde_json::Value {
    let summary = format!(
        "[Coral Alert] Container `{container_name}` ({image}) exited unexpectedly with code {exit_code}"
    );
    let trimmed_err: String = stderr_tail.trim().chars().take(400).collect();
    let msg = if trimmed_err.is_empty() {
        summary.clone()
    } else {
        format!("{summary}\n```\n{trimmed_err}\n```")
    };
    json!({
        "event": "container.crashed",
        "timestamp": Utc::now().to_rfc3339(),
        "containerId": container_id,
        "containerName": container_name,
        "image": image,
        "exitCode": exit_code,
        "stderrTail": trimmed_err,
        "content": msg,
        "text": msg,
    })
}

/// Fires a non-blocking HTTP POST webhook alert on unexpected container exit.
pub fn spawn_crash_alert(
    webhook_url: Option<String>,
    container_id: String,
    container_name: String,
    image: String,
    exit_code: i32,
    stderr_tail: String,
) {
    let Some(url) = webhook_url
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    else {
        return;
    };
    tokio::spawn(async move {
        let payload = build_crash_alert_payload(
            &container_id,
            &container_name,
            &image,
            exit_code,
            &stderr_tail,
        );
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                warn!(err = %e, "failed to build alert webhook HTTP client");
                return;
            }
        };
        match client.post(&url).json(&payload).send().await {
            Ok(resp) if resp.status().is_success() => {
                debug!(container = %container_name, status = %resp.status(), "delivered crash alert webhook");
            }
            Ok(resp) => {
                warn!(container = %container_name, status = %resp.status(), "crash alert webhook returned non-2xx");
            }
            Err(e) => {
                warn!(container = %container_name, err = %e, "failed to deliver crash alert webhook");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_discord_slack_and_generic_crash_payload() {
        let p = build_crash_alert_payload("ctr-1", "mc-server", "alpine:3.20", 137, "OOM killed");
        assert_eq!(p["event"], "container.crashed");
        assert_eq!(p["exitCode"], 137);
        assert!(p["content"].as_str().unwrap().contains("mc-server"));
        assert!(p["text"].as_str().unwrap().contains("OOM killed"));
    }
}
