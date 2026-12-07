//! `coral run -d --local`: build the bundle, write the monitor record, hand off to the monitor.

use super::{container_dir, monitor_state, spawn_monitor, state_root};
use crate::local_run::{LocalImageRunArgs, build_local_bundle};
use anyhow::{Context, Result, bail};
use coral_monitor::state::{MonitorRecord, MonitorState, now_nanos};
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// Extra supervision settings that only apply to detached daemonless runs.
pub struct DetachedOptions {
    pub restart: String,
    pub health_cmd: Option<String>,
    pub health_interval_secs: u64,
    pub health_retries: u64,
    pub auto_remove: bool,
    /// Compose project this container belongs to (`coral compose --local`).
    pub project: Option<String>,
    /// Compose service name.
    pub service: Option<String>,
    /// Fingerprint of the creation arguments, used by Compose to decide on recreation.
    pub config_hash: Option<String>,
    /// Print the container id on success (disabled for `compose up`, which prints its own rows).
    pub print_id: bool,
    /// Treat an exit before the container is ever observed `running` as success (one-shot services).
    pub allow_immediate_exit: bool,
}

impl Default for DetachedOptions {
    fn default() -> Self {
        Self {
            restart: "no".into(),
            health_cmd: None,
            health_interval_secs: 5,
            health_retries: 3,
            auto_remove: false,
            project: None,
            service: None,
            config_hash: None,
            print_id: true,
            allow_immediate_exit: false,
        }
    }
}

/// Starts `args.container_id` under a detached monitor and returns once it is running.
pub fn run_detached(
    images_dir: &Path,
    mut args: LocalImageRunArgs,
    opts: DetachedOptions,
) -> Result<ExitCode> {
    let root = state_root();
    fs::create_dir_all(&root).with_context(|| format!("create state root '{}'", root.display()))?;

    let id = args.container_id.clone();
    let dir = container_dir(&id);
    if dir.join("monitor.json").exists() {
        bail!("container name '{id}' is already in use by a daemonless container");
    }
    let bundle_dir = dir.join("bundle");
    fs::create_dir_all(&bundle_dir)
        .with_context(|| format!("create bundle dir '{}'", bundle_dir.display()))?;

    let (mut spec, _is_bridge) = build_local_bundle(images_dir, &mut args, &bundle_dir)?;
    if let Some(cmd) = &opts.health_cmd {
        spec.annotations.insert("coral.health.cmd".into(), cmd.clone());
        spec.annotations.insert(
            "coral.health.interval_ms".into(),
            (opts.health_interval_secs.max(1) * 1000).to_string(),
        );
        spec.annotations.insert(
            "coral.health.retries".into(),
            opts.health_retries.max(1).to_string(),
        );
        spec.to_file(bundle_dir.join("config.json"))
            .context("write OCI config.json with healthcheck annotations")?;
    }

    let record = MonitorRecord {
        id: id.clone(),
        name: id.clone(),
        image: args.image.clone(),
        project: opts.project.clone(),
        service: opts.service.clone(),
        state: "starting".into(),
        pid: None,
        monitor_pid: None,
        exit_code: None,
        restarts: 0,
        started_at: None,
        finished_at: None,
        health: None,
        health_fail_streak: 0,
        stopped_by_user: false,
        auto_remove: opts.auto_remove,
        restart_policy: opts.restart.clone(),
        backoff_ms: 0,
        bundle: bundle_dir,
        log_path: dir.join("logs").join("container.log"),
        ports: args.ports.clone(),
        network: args.network.clone(),
        aliases: args.network_aliases.clone(),
        ip: None,
        config_hash: opts.config_hash.clone(),
        created_at: now_nanos(),
        message: String::new(),
        log_max_size_bytes: None,
        log_max_files: None,
        enable_egress: false,
        skip_network_broker: false,
    };

    let state = monitor_state();
    state.create(&record)?;
    let monitor_pid = spawn_monitor(&id)?;
    state.update(&id, &mut |r| r.monitor_pid = Some(monitor_pid))?;

    wait_until_started(&id, opts.allow_immediate_exit)?;
    if opts.print_id {
        println!("{id}");
    }
    Ok(ExitCode::SUCCESS)
}

/// Restarts an existing, stopped daemonless container from its preserved bundle.
///
/// Used by `compose up` when a service definition is unchanged but its container is no longer
/// running: the bundle (and therefore the overlay upper layer) is reused, so data written to the
/// container filesystem survives the restart.
pub fn start_existing(id: &str) -> Result<()> {
    let state = monitor_state();
    let record = state
        .reconcile(id)
        .with_context(|| format!("container '{id}' not found in daemonless state"))?;
    // A live monitor means the container is already being supervised, possibly mid-restart.
    if record.is_active() || record.monitor_pid.is_some_and(coral_monitor::state::pid_alive) {
        return Ok(());
    }
    state.clear_stop(id)?;
    state.update(id, &mut |r| {
        r.state = "starting".into();
        r.stopped_by_user = false;
        r.message.clear();
    })?;
    let monitor_pid = spawn_monitor(id)?;
    state.update(id, &mut |r| r.monitor_pid = Some(monitor_pid))?;
    wait_until_started(id, false)
}

fn wait_until_started(id: &str, allow_immediate_exit: bool) -> Result<()> {
    let state = monitor_state();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(record) = state.load(id) {
            match record.state.as_str() {
                "running" => return Ok(()),
                "exited" | "starting"
                    if record.restart_policy != "no"
                        && record.restarts > 0
                        && record.monitor_pid.is_some_and(coral_monitor::state::pid_alive) =>
                {
                    // The container already exited and the monitor is restarting it.
                    return Ok(());
                }
                "exited" | "stopped" if allow_immediate_exit && record.exit_code == Some(0) => {
                    // One-shot service (Compose `init` jobs): the container ran and finished before
                    // the monitor ever reported `running`, which is a success, not a failure.
                    return Ok(());
                }
                "exited" | "stopped" => {
                    bail!(
                        "container '{id}' failed to start: {}",
                        if record.message.is_empty() {
                            format!("exit code {:?}", record.exit_code)
                        } else {
                            record.message.clone()
                        }
                    );
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    bail!("container '{id}' did not reach running state within 10s")
}
