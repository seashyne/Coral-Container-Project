//! `coral compose --local up`: start a Compose project under per-container monitors.

use super::{
    ProjectRecord, ServiceContainer, config_hash, container_id, effective_network, load_project,
    mesh_extra_hosts, save_project, service_aliases, wait_for_condition,
};
use crate::daemon_client::images::cmd_build;
use crate::daemon_client::{ProgressMode, cmd_pull};
use crate::daemonless::run::{DetachedOptions, run_detached, start_existing};
use crate::daemonless::{lifecycle, monitor_state};
use crate::dispatch::run_async;
use crate::local_run::LocalImageRunArgs;
use anyhow::{Context, Result, bail};
use coral_daemon::compose::{ComposeService, ComposeSpec, DependsCondition};
use coral_daemon::images;
use coral_runtime::rootfs::{default_volumes_dir, ensure_named_volume};
use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;

/// Inputs of `coral compose --local up`.
pub struct UpOptions<'a> {
    pub file: Option<&'a Path>,
    pub env_file: Option<&'a Path>,
    pub project: Option<&'a str>,
    pub profiles: &'a [String],
    pub services: &'a [String],
    pub build: bool,
    pub wait: bool,
    pub no_deps: bool,
    pub scale: &'a [String],
}

/// What has to happen to a container for a service replica.
#[derive(Clone, Copy)]
enum Plan {
    Create,
    Start,
    Recreate,
    UpToDate,
}

/// Starts (or reconciles) a Compose project without `coral-daemon`.
pub fn up(images_dir: &Path, state_root: &Path, addr: &str, opts: UpOptions<'_>) -> Result<()> {
    let compose_path = crate::daemon_client::compose::resolve_compose_file(opts.file)?;
    let spec = ComposeSpec::from_file_with_env(&compose_path, opts.env_file)?;
    let project = crate::daemon_client::compose::resolve_project_name(
        opts.project,
        Some(&spec),
        Some(&compose_path),
    );
    let selected = spec.select_services(opts.services, opts.profiles, opts.no_deps)?;
    let scale_overrides = parse_scale(opts.scale);

    let volumes_dir = default_volumes_dir();
    for vol in &spec.volumes {
        ensure_named_volume(&volumes_dir, vol)
            .with_context(|| format!("provision compose volume '{vol}'"))?;
    }

    let previous = load_project(&project).unwrap_or_default();
    let mut record = ProjectRecord {
        project: project.clone(),
        file: Some(compose_path.to_string_lossy().into_owned()),
        // Services not selected in this run stay tracked so `down` can still remove them.
        services: previous.services.clone(),
        volumes: spec.volumes.clone(),
    };

    println!(
        "Starting Compose project '{project}' ({} service(s), daemonless)...",
        selected.len()
    );

    let mut started: HashMap<String, Vec<String>> = HashMap::new();
    let has_health: HashMap<String, bool> = spec
        .services
        .iter()
        .map(|s| {
            (
                s.name.clone(),
                s.health_cmd.as_deref().is_some_and(|c| !c.trim().is_empty()),
            )
        })
        .collect();
    let siblings: Vec<String> = spec.services.iter().map(|s| s.name.clone()).collect();

    for svc in selected {
        for dep in &svc.depends_on_conditions {
            if let Some(ids) = started.get(&dep.service) {
                if dep.condition == DependsCondition::ServiceHealthy
                    && !has_health.get(&dep.service).copied().unwrap_or(false)
                {
                    bail!(
                        "service '{}' depends on '{}' being healthy, but it has no healthcheck",
                        svc.name,
                        dep.service
                    );
                }
                for id in ids {
                    wait_for_condition(id, &dep.service, dep.condition, 90)?;
                }
            }
        }

        let image_name = svc
            .image
            .clone()
            .unwrap_or_else(|| format!("{project}-{}:latest", svc.name));
        ensure_image(images_dir, state_root, addr, svc, &image_name, opts.build)?;

        let replicas = scale_overrides
            .get(&svc.name)
            .copied()
            .unwrap_or_else(|| svc.replicas.max(1));
        let hash = config_hash(&project, svc, &image_name);

        let mut ids = Vec::new();
        for index in 1..=replicas {
            let id = container_id(&project, &svc.name, index);
            let stored = previous
                .services
                .get(&svc.name)
                .and_then(|list| list.iter().find(|c| c.id == id))
                .map(|c| c.config_hash.as_str());
            apply(
                images_dir,
                &project,
                svc,
                &image_name,
                &hash,
                id.clone(),
                stored,
                &siblings,
            )?;
            ids.push(id);
        }
        // Shrink: replicas removed by `--scale` or a lower `deploy.replicas`.
        if let Some(old) = previous.services.get(&svc.name) {
            for stale in old.iter().filter(|c| !ids.contains(&c.id)) {
                let _ = lifecycle::stop(&stale.id, 10);
                lifecycle::remove(&stale.id, true)
                    .with_context(|| format!("remove stale replica '{}'", stale.id))?;
            }
        }

        record.services.insert(
            svc.name.clone(),
            ids.iter()
                .map(|id| ServiceContainer {
                    id: id.clone(),
                    config_hash: hash.clone(),
                })
                .collect(),
        );
        started.insert(svc.name.clone(), ids);
    }

    save_project(&record)?;

    if opts.wait {
        for (svc_name, ids) in &started {
            if !has_health.get(svc_name).copied().unwrap_or(false) {
                continue;
            }
            for id in ids {
                wait_for_condition(id, svc_name, DependsCondition::ServiceHealthy, 90)?;
            }
        }
    }

    println!(
        "Project '{project}' is up ({} container(s)).",
        record.container_count()
    );
    Ok(())
}

/// Brings one replica to the state its definition asks for.
#[allow(clippy::too_many_arguments)]
fn apply(
    images_dir: &Path,
    project: &str,
    svc: &ComposeService,
    image: &str,
    hash: &str,
    id: String,
    stored_hash: Option<&str>,
    siblings: &[String],
) -> Result<()> {
    let plan = plan_for(&id, stored_hash, hash);
    match plan {
        Plan::UpToDate => {
            println!("  [=] {:<20} up-to-date", svc.name);
            return Ok(());
        }
        Plan::Start => {
            start_existing(&id)?;
            println!("  [>] {:<20} started   ({image})", svc.name);
            return Ok(());
        }
        Plan::Recreate => {
            lifecycle::stop(&id, 10).ok();
            lifecycle::remove(&id, true)
                .with_context(|| format!("recreate service '{}' (definition changed)", svc.name))?;
        }
        Plan::Create => {}
    }

    let local_args = local_args_for(svc, image, id.clone(), siblings)?;
    let opts = DetachedOptions {
        restart: svc.restart.clone(),
        health_cmd: svc.health_cmd.clone(),
        health_interval_secs: (svc.health_interval_ms / 1000).max(1),
        health_retries: u64::from(svc.health_retries.max(1)),
        auto_remove: false,
        project: Some(project.to_string()),
        service: Some(svc.name.clone()),
        config_hash: Some(hash.to_string()),
        print_id: false,
        allow_immediate_exit: true,
    };
    let code = run_detached(images_dir, local_args, opts)
        .with_context(|| format!("start service '{}'", svc.name))?;
    if code != ExitCode::SUCCESS {
        bail!("service '{}' failed to start", svc.name);
    }
    let verb = if matches!(plan, Plan::Recreate) {
        "recreated"
    } else {
        "created  "
    };
    println!("  [+] {:<20} {verb} ({image})", svc.name);
    Ok(())
}

fn plan_for(id: &str, stored_hash: Option<&str>, hash: &str) -> Plan {
    let Some(record) = monitor_state().reconcile(id) else {
        return Plan::Create;
    };
    if stored_hash != Some(hash) {
        return Plan::Recreate;
    }
    // A live monitor keeps supervising the container, even between restarts.
    if record.is_active() || record.monitor_pid.is_some_and(coral_monitor::state::pid_alive) {
        Plan::UpToDate
    } else {
        Plan::Start
    }
}

/// Translates a Compose service into the single-container run arguments.
fn local_args_for(
    svc: &ComposeService,
    image: &str,
    id: String,
    siblings: &[String],
) -> Result<LocalImageRunArgs> {
    // Compose `entrypoint` replaces the image ENTRYPOINT; passing an empty override clears it and
    // the service's entrypoint+command become the full argv.
    let (entrypoint, cmd) = if svc.entrypoint.is_empty() {
        (None, svc.command.clone())
    } else {
        let mut argv = svc.entrypoint.clone();
        argv.extend(svc.command.iter().cloned());
        (Some(String::new()), argv)
    };
    let network = effective_network(svc)?;
    Ok(LocalImageRunArgs {
        image: image.to_string(),
        container_id: id,
        cmd,
        envs: svc.envs.clone(),
        volumes: svc.volumes.clone(),
        ports: svc.ports.clone(),
        // Compose has no `-P`; services publish only the ports listed in the file.
        publish_all: false,
        network: network.clone(),
        network_aliases: service_aliases(svc),
        dns: svc.dns.clone(),
        extra_hosts: mesh_extra_hosts(svc, &network, siblings),
        devices: svc.devices.clone(),
        gpus: svc.gpus.clone(),
        no_overlay: false,
        privileged: svc.privileged,
        cap_drop: svc.cap_drop.clone(),
        cap_add: svc.cap_add.clone(),
        security_opt: svc.security_opt.clone(),
        read_only: svc.read_only,
        tty: false,
        interactive: false,
        memory_mb: svc.memory_mb,
        cpu_percent: svc.cpu_percent,
        pids_limit: svc.pids_limit,
        workdir: (svc.working_dir != "/" && !svc.working_dir.trim().is_empty())
            .then(|| svc.working_dir.clone()),
        user: svc.user.clone(),
        entrypoint,
        hostname: svc.hostname.clone(),
        keep: true,
    })
}

/// Builds the service image when the file asks for it, and pulls it when it is missing.
fn ensure_image(
    images_dir: &Path,
    state_root: &Path,
    addr: &str,
    svc: &ComposeService,
    image: &str,
    force_build: bool,
) -> Result<()> {
    if let Some(ctx_str) = &svc.build_context
        && (force_build || svc.image.is_none())
    {
        let ctx_path = Path::new(ctx_str);
        let dockerfile = ctx_path.join(svc.dockerfile.as_deref().unwrap_or("Dockerfile"));
        run_async(cmd_build(
            addr,
            state_root,
            images_dir,
            image,
            &dockerfile,
            ctx_path,
            true,
            false,
            svc.build_target.as_deref(),
            &svc.build_args,
            None,
        ))
        .with_context(|| format!("build compose service '{}'", svc.name))?;
        return Ok(());
    }
    if images::find_image(&images::load_index(images_dir), image).is_some() {
        return Ok(());
    }
    println!("  [~] pulling {image}");
    run_async(cmd_pull(
        addr,
        images_dir,
        image,
        None,
        None,
        true,
        state_root,
        ProgressMode::Auto,
    ))
    .with_context(|| format!("pull image '{image}' for service '{}'", svc.name))
}

fn parse_scale(args: &[String]) -> HashMap<String, u32> {
    args.iter()
        .filter_map(|raw| {
            let (name, count) = raw.split_once('=')?;
            let count: u32 = count.trim().parse().ok()?;
            Some((name.trim().to_string(), count.max(1)))
        })
        .collect()
}
