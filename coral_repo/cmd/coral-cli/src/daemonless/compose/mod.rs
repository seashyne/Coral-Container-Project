//! Daemonless Compose (`coral compose --local up|down`).
//!
//! Every service runs under its own per-container monitor, exactly like `coral run -d --local`.
//! Project membership is recorded in `<state>/compose/<project>.json` so `down` knows which
//! containers and named volumes belong to the project.

pub mod down;
pub mod up;

#[cfg(test)]
mod tests;

use super::monitor_state;
use anyhow::{Context, Result, bail};
use coral_daemon::compose::{ComposeService, DependsCondition};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// One container of a service (a service has one per replica).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceContainer {
    pub id: String,
    /// Fingerprint of the arguments the container was created with.
    pub config_hash: String,
}

/// Durable record of one Compose project's daemonless containers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub project: String,
    /// Compose file the project was started from.
    #[serde(default)]
    pub file: Option<String>,
    /// Service name -> containers (replicas in start order).
    #[serde(default)]
    pub services: BTreeMap<String, Vec<ServiceContainer>>,
    /// Named volumes declared by the project (removed by `down -v`).
    #[serde(default)]
    pub volumes: Vec<String>,
}

impl ProjectRecord {
    /// Every `(service, container)` pair of the project.
    pub fn containers(&self) -> impl Iterator<Item = (&str, &ServiceContainer)> {
        self.services
            .iter()
            .flat_map(|(svc, list)| list.iter().map(move |c| (svc.as_str(), c)))
    }

    pub fn container_count(&self) -> usize {
        self.containers().count()
    }
}

/// Directory holding one `<project>.json` per Compose project.
pub fn projects_dir() -> PathBuf {
    super::state_root().join("compose")
}

pub fn project_path(project: &str) -> PathBuf {
    projects_dir().join(format!("{project}.json"))
}

pub fn load_project(project: &str) -> Option<ProjectRecord> {
    let raw = fs::read_to_string(project_path(project)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_project(record: &ProjectRecord) -> Result<()> {
    let dir = projects_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create '{}'", dir.display()))?;
    let path = project_path(&record.project);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(record)?)
        .with_context(|| format!("write '{}'", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("commit '{}'", path.display()))?;
    Ok(())
}

pub fn delete_project(project: &str) -> Result<()> {
    match fs::remove_file(project_path(project)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("remove project record for '{project}'")),
    }
}

/// Daemonless container id for replica `index` (1-based) of `service` in `project`.
///
/// A hyphen (not the daemon's underscore) keeps the name usable as a hostname and prevents
/// collisions with containers created by `coral run -d --local`.
pub fn container_id(project: &str, service: &str, index: u32) -> String {
    if index <= 1 {
        format!("{project}-{service}")
    } else {
        format!("{project}-{service}-{index}")
    }
}

/// Network aliases a service registers: its declared aliases plus the service name itself, which
/// Compose makes resolvable for every replica.
pub fn service_aliases(svc: &ComposeService) -> Vec<String> {
    let mut aliases = svc.network_aliases.clone();
    if !aliases.iter().any(|a| a == &svc.name) {
        aliases.push(svc.name.clone());
    }
    aliases
}

/// Deterministic fingerprint of the arguments that shape a container, so `up` can tell an
/// unchanged service from one whose definition was edited.
///
/// Uses FNV-1a over `key=value` lines: stable across processes and toolchain upgrades, unlike
/// `DefaultHasher`, which is explicitly allowed to change between releases.
pub fn config_hash(project: &str, svc: &ComposeService, image: &str) -> String {
    let mut fields: Vec<String> = vec![
        format!("project={project}"),
        format!("service={}", svc.name),
        format!("image={image}"),
        format!("entrypoint={}", svc.entrypoint.join("\u{1f}")),
        format!("command={}", svc.command.join("\u{1f}")),
        format!("envs={}", svc.envs.join("\u{1f}")),
        format!("ports={}", svc.ports.join("\u{1f}")),
        format!("volumes={}", svc.volumes.join("\u{1f}")),
        format!("networks={}", svc.networks.join("\u{1f}")),
        format!("aliases={}", service_aliases(svc).join("\u{1f}")),
        format!("dns={}", svc.dns.join("\u{1f}")),
        format!("extra_hosts={}", svc.extra_hosts.join("\u{1f}")),
        format!("devices={}", svc.devices.join("\u{1f}")),
        format!("gpus={}", svc.gpus.as_deref().unwrap_or("")),
        format!("restart={}", svc.restart),
        format!("health={}", svc.health_cmd.as_deref().unwrap_or("")),
        format!("health_interval_ms={}", svc.health_interval_ms),
        format!("health_retries={}", svc.health_retries),
        format!("workdir={}", svc.working_dir),
        format!("user={}", svc.user.as_deref().unwrap_or("")),
        format!("hostname={}", svc.hostname.as_deref().unwrap_or("")),
        format!("privileged={}", svc.privileged),
        format!("read_only={}", svc.read_only),
        format!("cap_drop={}", svc.cap_drop.join(",")),
        format!("cap_add={}", svc.cap_add.join(",")),
        format!("security_opt={}", svc.security_opt.join(",")),
        format!("memory_mb={}", svc.memory_mb),
        format!("cpu_percent={}", svc.cpu_percent),
        format!("pids_limit={}", svc.pids_limit),
    ];
    let mut labels: Vec<String> = svc.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
    labels.sort();
    fields.push(format!("labels={}", labels.join("\u{1f}")));

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for field in &fields {
        for byte in field.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // Separator so ("ab","c") and ("a","bc") do not collide.
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Network a daemonless service joins: an explicit `network_mode`, else the first entry of
/// `networks:`, else the host network.
pub fn effective_network(svc: &ComposeService) -> Result<String> {
    let declared = if !svc.network.trim().is_empty() && !svc.network.eq_ignore_ascii_case("host") {
        svc.network.trim().to_string()
    } else if let Some(first) = svc.networks.first() {
        first.trim().to_string()
    } else {
        return Ok("host".into());
    };
    if matches!(
        declared.to_ascii_lowercase().as_str(),
        "host" | "none" | "bridge" | "isolated"
    ) {
        return Ok(declared);
    }
    if coral_net::find_network(&declared).is_none() {
        bail!(
            "compose network '{declared}' does not exist — create it first with \
             `coral network create {declared}`"
        );
    }
    Ok(declared)
}

/// Drops the parser's `<sibling>:127.0.0.1` shortcuts when the container joins a real network.
///
/// The parser adds them because host-networked services share localhost; on a custom network the
/// broker writes the actual mesh addresses into `/etc/hosts`, and a leftover loopback entry would
/// shadow them.
pub fn mesh_extra_hosts(svc: &ComposeService, network: &str, siblings: &[String]) -> Vec<String> {
    if network.eq_ignore_ascii_case("host") {
        return svc.extra_hosts.clone();
    }
    svc.extra_hosts
        .iter()
        .filter(|entry| {
            let Some((host, ip)) = entry.split_once(':') else {
                return true;
            };
            !(ip.trim() == "127.0.0.1" && siblings.iter().any(|s| s == host.trim()))
        })
        .cloned()
        .collect()
}

/// Waits until `id` satisfies a `depends_on` condition, polling its monitor record.
pub fn wait_for_condition(
    id: &str,
    service: &str,
    condition: DependsCondition,
    timeout_secs: u64,
) -> Result<()> {
    if condition == DependsCondition::ServiceStarted {
        return Ok(());
    }
    let state = monitor_state();
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
    loop {
        let record = state
            .reconcile(id)
            .with_context(|| format!("container '{id}' for service '{service}' disappeared"))?;
        let settled = !record.is_active() && record.state != "starting";
        match condition {
            DependsCondition::ServiceStarted => unreachable!("handled above"),
            DependsCondition::ServiceHealthy => match record.health.as_deref() {
                Some("healthy") => return Ok(()),
                Some("unhealthy") => bail!("dependency service '{service}' became unhealthy"),
                _ if settled => bail!(
                    "dependency service '{service}' exited (code {:?}) before becoming healthy",
                    record.exit_code
                ),
                _ => {}
            },
            DependsCondition::ServiceCompletedSuccessfully => {
                if settled {
                    if record.exit_code == Some(0) {
                        return Ok(());
                    }
                    bail!(
                        "dependency service '{service}' exited with status code {:?}",
                        record.exit_code
                    );
                }
            }
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for dependency service '{service}'");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
