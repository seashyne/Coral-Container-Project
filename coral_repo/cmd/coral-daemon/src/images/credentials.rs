//! Docker/Podman credential-helper bridge (`credsStore` / `credHelpers`).
//!
//! Coral keeps its own `auth.json` for `coral login`, but most machines that already run Docker or
//! Podman store registry credentials elsewhere — Docker Desktop uses `credsStore`, while
//! `gcloud auth configure-docker` and `aws ecr get-login-password` setups use `credHelpers`.
//! Those tokens are short-lived (ECR expires after 12 hours), so a static copy cannot work;
//! the helper must be invoked on every pull/push.
//!
//! Resolution order mirrors Docker: `credHelpers[host]` → `credsStore` → Coral `auth.json` →
//! Docker `auths` → Podman `auth.json`.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Username Docker helpers return when `Secret` is a registry identity token instead of a password.
pub const TOKEN_USERNAME: &str = "<token>";

const HELPER_TIMEOUT: Duration = Duration::from_secs(30);
const DOCKER_HUB_SERVER: &str = "https://index.docker.io/v1/";

#[derive(Debug, Default, Deserialize)]
struct DockerConfig {
    #[serde(default, rename = "credsStore")]
    creds_store: Option<String>,
    #[serde(default, rename = "credHelpers")]
    cred_helpers: BTreeMap<String, String>,
    #[serde(default)]
    auths: BTreeMap<String, DockerAuthEntry>,
}

#[derive(Debug, Deserialize)]
struct DockerAuthEntry {
    #[serde(default)]
    auth: Option<String>,
    #[serde(default)]
    identitytoken: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HelperOutput {
    #[serde(rename = "Username", default)]
    username: String,
    #[serde(rename = "Secret", default)]
    secret: String,
}

/// `$DOCKER_CONFIG/config.json`, else `$HOME/.docker/config.json`.
pub fn docker_config_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("DOCKER_CONFIG")
        && !dir.trim().is_empty()
    {
        return Some(PathBuf::from(dir).join("config.json"));
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())?;
    Some(PathBuf::from(home).join(".docker").join("config.json"))
}

/// `$REGISTRY_AUTH_FILE`, else `$XDG_RUNTIME_DIR/containers/auth.json` (Podman's login store).
fn podman_auth_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("REGISTRY_AUTH_FILE")
        && !explicit.trim().is_empty()
    {
        return Some(PathBuf::from(explicit));
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|d| !d.trim().is_empty())?;
    Some(PathBuf::from(runtime).join("containers").join("auth.json"))
}

fn load_config(path: Option<&Path>) -> DockerConfig {
    let Some(path) = path else {
        return DockerConfig::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DockerConfig::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Returns the credential helper configured for `registry`, if any.
pub fn helper_for(registry: &str) -> Option<String> {
    let config = load_config(docker_config_path().as_deref());
    helper_name(&config, registry)
}

fn helper_name(config: &DockerConfig, registry: &str) -> Option<String> {
    let host = super::auth::normalize_registry_key(registry);
    let direct = config
        .cred_helpers
        .get(&host)
        .or_else(|| config.cred_helpers.get(registry.trim()));
    if let Some(name) = direct {
        let name = name.trim();
        if valid_helper_name(name) {
            return Some(name.to_string());
        }
    }
    config
        .creds_store
        .as_ref()
        .map(|h| h.trim())
        .filter(|h| valid_helper_name(h))
        .map(str::to_string)
}

fn valid_helper_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains('\\') && !name.starts_with('.')
}

/// Resolves `(username, password)` for `registry`, consulting helpers before static stores.
pub fn resolve(registry: &str) -> Option<(String, String)> {
    let config = load_config(docker_config_path().as_deref());
    let podman = load_config(podman_auth_path().as_deref());
    resolve_with(
        &config,
        &super::auth::default_auth_file(),
        &podman,
        registry,
        None,
    )
}

/// Testable core of [`resolve`]; `helper_dir` overrides `PATH` when looking up helper binaries.
fn resolve_with(
    config: &DockerConfig,
    coral_auth: &Path,
    podman: &DockerConfig,
    registry: &str,
    helper_dir: Option<&Path>,
) -> Option<(String, String)> {
    let host = super::auth::normalize_registry_key(registry);

    if let Some(helper) = helper_name(config, registry) {
        match helper_get(&helper, &helper_server(&host), helper_dir) {
            Ok(Some(creds)) => return Some(creds),
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(helper = %helper, error = %err, "credential helper failed");
            }
        }
    }

    if let Some(creds) = super::auth::load_registry_auth_at(coral_auth, registry) {
        return Some(creds);
    }
    if let Some(creds) = docker_config_auth(config, registry) {
        return Some(creds);
    }
    docker_config_auth(podman, registry)
}

fn docker_config_auth(config: &DockerConfig, registry: &str) -> Option<(String, String)> {
    let host = super::auth::normalize_registry_key(registry);
    let entry = config
        .auths
        .get(&host)
        .or_else(|| config.auths.get(registry.trim()))?;
    if let Some(token) = entry.identitytoken.as_deref().filter(|t| !t.is_empty()) {
        return Some((TOKEN_USERNAME.to_string(), token.to_string()));
    }
    let encoded = entry.auth.as_deref()?;
    let decoded = String::from_utf8(super::auth::base64_decode(encoded)?).ok()?;
    let (user, pass) = decoded.split_once(':')?;
    if user.is_empty() {
        return None;
    }
    Some((user.to_string(), pass.to_string()))
}

/// Docker Hub helpers expect the legacy `https://index.docker.io/v1/` server name.
fn helper_server(host: &str) -> String {
    if host == "registry-1.docker.io" {
        DOCKER_HUB_SERVER.to_string()
    } else {
        host.to_string()
    }
}

fn helper_binary(helper: &str, dir: Option<&Path>) -> PathBuf {
    let name = if helper.starts_with("docker-credential-") {
        helper.to_string()
    } else {
        format!("docker-credential-{helper}")
    };
    match dir {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

/// Runs `docker-credential-<helper> get` with `server` on stdin.
///
/// Returns `Ok(None)` when the helper is missing, rejects the request, or has no stored
/// credentials — callers then fall back to the static stores.
fn helper_get(helper: &str, server: &str, dir: Option<&Path>) -> Result<Option<(String, String)>> {
    let bin = helper_binary(helper, dir);
    let mut child = match Command::new(&bin)
        .arg("get")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!(helper = %bin.display(), "credential helper not installed");
            return Ok(None);
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("spawn credential helper '{}'", bin.display()));
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(format!("{server}\n").as_bytes())
            .with_context(|| format!("write server name to '{}'", bin.display()))?;
    }

    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let output = match rx.recv_timeout(HELPER_TIMEOUT) {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            return Err(err)
                .with_context(|| format!("wait for credential helper '{}'", bin.display()));
        }
        Err(_) => {
            // The child was moved into the waiter thread; kill it by pid so a hung helper
            // cannot block a pull forever.
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
            bail!(
                "credential helper '{}' timed out after {}s",
                bin.display(),
                HELPER_TIMEOUT.as_secs()
            );
        }
    };

    if !output.status.success() {
        tracing::debug!(
            helper = %bin.display(),
            status = ?output.status.code(),
            stderr = %String::from_utf8_lossy(&output.stderr).trim(),
            "credential helper returned no credentials"
        );
        return Ok(None);
    }

    let parsed: HelperOutput = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("parse JSON from credential helper '{}'", bin.display()))?;
    if parsed.secret.is_empty() {
        return Ok(None);
    }
    Ok(Some((parsed.username, parsed.secret)))
}

#[cfg(test)]
mod tests;
