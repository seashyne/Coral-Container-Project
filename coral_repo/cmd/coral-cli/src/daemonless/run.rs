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
}

/// Starts `args.container_id` under a detached monitor and returns once it is running.
pub fn run_detached(
    images_dir: &Path,
    args: LocalImageRunArgs,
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

    let (mut spec, _is_bridge) = build_local_bundle(images_dir, &args, &bundle_dir)?;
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
        project: None,
        service: None,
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
        created_at: now_nanos(),
        message: String::new(),
    };

    let state = monitor_state();
    state.create(&record)?;
    let monitor_pid = spawn_monitor(&id)?;
    state.update(&id, &mut |r| r.monitor_pid = Some(monitor_pid))?;

    wait_until_started(&id)?;
    println!("{id}");
    Ok(ExitCode::SUCCESS)
}

fn wait_until_started(id: &str) -> Result<()> {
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
