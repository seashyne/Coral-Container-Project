//! Local single-threaded image execution (`coral run --image`), OverlayFS CoW inspection
//! (`coral diff`), and local image commit (`coral commit`).

use anyhow::{Context, Result};
use coral_daemon::images::{self, OciImageConfig, merge_env_vars, resolve_entrypoint_and_cmd};
use coral_monitor::ForkedPortProxies;
use coral_oci::{
    LinuxCpu, LinuxMemory, LinuxNamespace, LinuxNamespaceType, LinuxPids, LinuxResources, OciSpec,
};
use coral_runtime::rootfs::{
    discover_gpu_mounts_and_envs, network_dns_servers, parse_device_mount, parse_volume_spec,
    prepare_dns_and_hosts_mounts,
};
use coral_runtime::{ContainerManager, RunOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub fn auto_container_id(image: &str) -> String {
    let base = image
        .rsplit('/')
        .next()
        .unwrap_or("ctr")
        .split(':')
        .next()
        .unwrap_or("ctr");
    let slug: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let prefix = if slug.is_empty() { "ctr" } else { slug };
    let ts = chrono::Utc::now().timestamp_millis();
    format!("{prefix}-{ts}")
}

pub struct LocalImageRunArgs {
    pub image: String,
    pub container_id: String,
    pub cmd: Vec<String>,
    pub envs: Vec<String>,
    pub volumes: Vec<String>,
    pub ports: Vec<String>,
    /// `-P` / `--publish-all`: publish every `EXPOSE`d container port on an ephemeral host port.
    pub publish_all: bool,
    pub network: String,
    pub network_aliases: Vec<String>,
    pub dns: Vec<String>,
    pub extra_hosts: Vec<String>,
    pub devices: Vec<String>,
    pub gpus: Option<String>,
    pub no_overlay: bool,
    pub privileged: bool,
    pub cap_drop: Vec<String>,
    pub cap_add: Vec<String>,
    pub security_opt: Vec<String>,
    pub read_only: bool,
    pub tty: bool,
    pub interactive: bool,
    pub memory_mb: i64,
    pub cpu_percent: i64,
    pub pids_limit: i64,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub entrypoint: Option<String>,
    pub hostname: Option<String>,
    pub keep: bool,
}

/// Runs a container directly from an installed image in `images_dir` WITHOUT spawning Tokio,
/// preserving Coral's single-threaded POSIX-safe fork/unshare pipeline.
pub fn run_from_image_local(
    mgr: &ContainerManager,
    state_root: &Path,
    images_dir: &Path,
    mut args: LocalImageRunArgs,
) -> Result<ExitCode> {
    let bundle_dir = state_root.join(".cli-bundles").join(&args.container_id);
    fs::create_dir_all(&bundle_dir)
        .with_context(|| format!("create temporary bundle dir '{}'", bundle_dir.display()))?;
    let (_spec, is_bridge_net) = build_local_bundle(images_dir, &mut args, &bundle_dir)?;
    let proxies =
        ForkedPortProxies::start(&args.ports, is_bridge_net, state_root, &args.container_id)?;
    if let Some(specs) = proxies.resolved_specs() {
        for spec in specs {
            if let Ok(pm) = coral_net::PortMapping::parse(&spec) {
                eprintln!("Published {pm}");
            }
        }
    }
    let run_res = mgr.run(
        &args.container_id,
        &bundle_dir,
        &RunOptions {
            keep_state: args.keep,
            tty: args.tty,
            interactive: args.interactive,
        },
    );
    if !args.keep {
        let _ = images::remove_dir_force(&bundle_dir);
    }

    let exit = run_res.with_context(|| format!("run container '{}'", args.container_id))?;
    let code = u8::try_from(exit.exit_code.clamp(0, 255)).unwrap_or(1);
    Ok(ExitCode::from(code))
}

/// Builds and writes the OCI `config.json` for a local image run.
///
/// Shared by the foreground runner and daemonless `coral run -d --local` (which hands the
/// bundle to a per-container monitor instead of blocking).
pub fn build_local_bundle(
    images_dir: &Path,
    args: &mut LocalImageRunArgs,
    bundle_dir: &Path,
) -> Result<(OciSpec, bool)> {
    let rootfs_path = if Path::new(&args.image).is_dir() {
        fs::canonicalize(&args.image)
            .with_context(|| format!("resolve rootfs directory '{}'", args.image))?
    } else {
        let index = images::load_index(images_dir);
        let img = images::find_image(&index, &args.image).ok_or_else(|| {
            anyhow::anyhow!(
                "image '{}' is not installed in {} — pull it first with:\n  coral pull {}",
                args.image,
                images_dir.display(),
                args.image
            )
        })?;
        PathBuf::from(&img.rootfs_path)
    };

    let host_uid = unsafe { libc::geteuid() };
    let host_gid = unsafe { libc::getegid() };
    let mut spec = OciSpec::default_spec(host_uid != 0, host_uid, host_gid);
    if let Some(r) = spec.root.as_mut() {
        r.path = rootfs_path.to_string_lossy().into_owned();
    }
    let hostname = args
        .hostname
        .clone()
        .unwrap_or_else(|| args.container_id.clone());
    spec.hostname = Some(hostname.clone());

    if !args.no_overlay {
        spec.annotations
            .insert("coral.overlay".into(), "true".into());
        if let Some(shared_layers) = images::load_image_layers_manifest(&rootfs_path)
            && !shared_layers.is_empty()
        {
            let joined = shared_layers
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(":");
            spec.annotations.insert("coral.overlay.lowerdir".into(), joined);
        }
    }
    if args.privileged {
        spec.annotations
            .insert("coral.privileged".into(), "true".into());
    }
    if !args.cap_drop.is_empty() {
        spec.annotations
            .insert("coral.cap_drop".into(), args.cap_drop.join("\n"));
    }
    if !args.cap_add.is_empty() {
        spec.annotations
            .insert("coral.cap_add".into(), args.cap_add.join("\n"));
    }
    if !args.security_opt.is_empty() {
        spec.annotations
            .insert("coral.security_opt".into(), args.security_opt.join("\n"));
    }
    if args.read_only {
        spec.annotations
            .insert("coral.readonly_rootfs".into(), "true".into());
    }

    let is_custom_net = !args.network.eq_ignore_ascii_case("host")
        && !args.network.eq_ignore_ascii_case("none")
        && !args.network.eq_ignore_ascii_case("bridge")
        && !args.network.eq_ignore_ascii_case("isolated")
        && coral_net::find_network(&args.network).is_some();
    let is_bridge_net = args.network.eq_ignore_ascii_case("bridge")
        || args.network.eq_ignore_ascii_case("isolated")
        || is_custom_net;
    // A custom network's gateway answers DNS for every member, so the container can resolve
    // siblings that join later; the host resolvers stay behind it for external names.
    let dns_servers = if is_custom_net {
        network_dns_servers(&args.dns, &args.network)
    } else {
        args.dns.clone()
    };

    if args.network.eq_ignore_ascii_case("none") {
        if let Some(linux) = spec.linux.as_mut() {
            linux.namespaces.push(LinuxNamespace {
                typ: LinuxNamespaceType::Network,
                path: None,
            });
        }
    } else if is_bridge_net {
        if let Some(linux) = spec.linux.as_mut() {
            linux.namespaces.push(LinuxNamespace {
                typ: LinuxNamespaceType::Network,
                path: None,
            });
        }
        spec.mounts.extend(prepare_dns_and_hosts_mounts(
            bundle_dir,
            &hostname,
            &dns_servers,
            &args.extra_hosts,
        )?);
    } else if args.network.eq_ignore_ascii_case("host") {
        spec.mounts.extend(prepare_dns_and_hosts_mounts(
            bundle_dir,
            &hostname,
            &args.dns,
            &args.extra_hosts,
        )?);
    } else {
        anyhow::bail!(
            "unsupported --network '{}' (expected 'host', 'bridge', or 'none')",
            args.network
        );
    }

    for vol in &args.volumes {
        spec.mounts.push(parse_volume_spec(vol)?);
    }
    for dev in &args.devices {
        spec.mounts.push(parse_device_mount(dev)?);
    }
    let mut extra_gpu_envs = Vec::new();
    if let Some(gpus_spec) = &args.gpus
        && !gpus_spec.trim().is_empty()
    {
        let (gpu_mounts, gpu_envs) = discover_gpu_mounts_and_envs(gpus_spec)?;
        spec.mounts.extend(gpu_mounts);
        extra_gpu_envs = gpu_envs;
    }

    let img_cfg = OciImageConfig::load_for_rootfs(&rootfs_path);
    if args.publish_all {
        let extra = img_cfg.publish_all_specs(&args.ports);
        args.ports.extend(extra);
    }
    let effective_user = args
        .user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| (!img_cfg.user.trim().is_empty()).then(|| img_cfg.user.clone()));
    if let Some(u) = effective_user {
        spec.annotations.insert("coral.user".into(), u);
    }

    let ep_override = args.entrypoint.as_deref().map(|s| {
        if s.trim().is_empty() {
            vec![String::new()]
        } else {
            vec![s.to_string()]
        }
    });
    let resolved_args = resolve_entrypoint_and_cmd(&img_cfg, ep_override.as_deref(), &args.cmd);

    if let Some(proc_cfg) = spec.process.as_mut() {
        proc_cfg.terminal = args.tty;
        proc_cfg.args = resolved_args;
        if let Some(wd) = args.workdir.as_deref()
            && !wd.trim().is_empty()
        {
            proc_cfg.cwd = wd.to_string();
        } else if !img_cfg.working_dir.trim().is_empty() {
            proc_cfg.cwd = img_cfg.working_dir.clone();
        }
        let base_envs = merge_env_vars(&proc_cfg.env, &img_cfg.env, &extra_gpu_envs);
        proc_cfg.env = merge_env_vars(&base_envs, &[], &args.envs);
    }

    if (args.memory_mb > 0 || args.cpu_percent > 0 || args.pids_limit > 0)
        && let Some(linux) = spec.linux.as_mut()
    {
        let mut res = LinuxResources::default();
        if args.memory_mb > 0 {
            res.memory = Some(LinuxMemory {
                limit: Some(args.memory_mb * 1024 * 1024),
                reservation: None,
                swap: None,
            });
        }
        if args.cpu_percent > 0 {
            res.cpu = Some(LinuxCpu {
                shares: Some(1024),
                quota: Some(args.cpu_percent * 1_000),
                period: Some(100_000),
            });
        }
        if args.pids_limit > 0 {
            res.pids = Some(LinuxPids {
                limit: args.pids_limit,
            });
        }
        linux.resources = Some(res);
    }

    spec.to_file(bundle_dir.join("config.json"))
        .context("write OCI config.json")?;
    Ok((spec, is_bridge_net))
}

pub use crate::local_commit::{commit_local_container, resolve_local_container_overlay};
