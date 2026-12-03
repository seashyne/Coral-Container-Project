//! `coral generate` dispatch: renders deployment artifacts from live daemon state.

use super::{Ctx, run_async};
use crate::args::{GenerateAction, GenerateArgs};
use crate::daemon_client;
use crate::generate::{ContainerView, render_systemd_unit, unit_name, view_from_inspect};
use anyhow::{Context, Result, bail};
use std::process::ExitCode;

pub(crate) fn generate(ctx: &Ctx, args: GenerateArgs) -> Result<ExitCode> {
    match args.action {
        GenerateAction::Systemd {
            container,
            name,
            restart_policy,
            output,
            local,
        } => systemd(ctx, &container, name, restart_policy, output, local),
    }
}

fn systemd(
    ctx: &Ctx,
    container: &str,
    name: Option<String>,
    restart_policy: Option<String>,
    output: Option<std::path::PathBuf>,
    local: bool,
) -> Result<ExitCode> {
    let view = if crate::daemonless::owns(container) {
        daemonless_view(container)?
    } else {
        let raw = run_async(daemon_client::cmd_inspect_via_daemon(&ctx.addr, container))?
            .with_context(|| {
                format!("container '{container}' not found — is coral-daemon running?")
            })?;
        let json: serde_json::Value =
            serde_json::from_str(&raw).context("parse container inspect payload")?;
        view_from_inspect(&json)
    };
    if view.name.is_empty() || view.image.is_empty() {
        bail!("container '{container}' has no name or image in its inspect payload");
    }

    let coral_bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(str::to_string))
        .unwrap_or_else(|| "coral".into());
    let unit = render_systemd_unit(&view, &coral_bin, restart_policy.as_deref(), local);
    let unit_name = unit_name(&view, name.as_deref());

    match output {
        Some(path) => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create unit directory '{}'", parent.display()))?;
            }
            std::fs::write(&path, unit)
                .with_context(|| format!("write unit file '{}'", path.display()))?;
            eprintln!(
                "Wrote {unit_name} to {}\nEnable with: systemctl --user daemon-reload && systemctl --user enable --now {unit_name}",
                path.display()
            );
        }
        None => print!("{unit}"),
    }
    Ok(ExitCode::SUCCESS)
}

/// Builds a [`ContainerView`] for a daemonless container from its monitor record and bundle.
fn daemonless_view(id: &str) -> Result<ContainerView> {
    use coral_monitor::state::MonitorState;
    let state = crate::daemonless::monitor_state();
    let record = state
        .load(id)
        .with_context(|| format!("load daemonless monitor record for '{id}'"))?;
    let spec = coral_oci::OciSpec::from_file(record.bundle.join("config.json")).ok();
    Ok(ContainerView {
        name: record.name,
        image: record.image,
        command: spec
            .and_then(|s| s.process.map(|p| p.args))
            .unwrap_or_default(),
        envs: Vec::new(),
        ports: record.ports,
        network: Some(record.network).filter(|n| !n.eq_ignore_ascii_case("host")),
        restart_policy: record.restart_policy,
    })
}
