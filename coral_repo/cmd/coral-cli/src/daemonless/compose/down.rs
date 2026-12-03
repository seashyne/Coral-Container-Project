//! `coral compose --local down`: stop and remove a Compose project's daemonless containers.

use super::{ProjectRecord, delete_project, load_project};
use crate::daemonless::{lifecycle, monitor_state};
use anyhow::{Context, Result};
use coral_daemon::compose::ComposeSpec;
use coral_runtime::rootfs::{default_volumes_dir, remove_named_volume};
use std::path::Path;

/// Stops and removes every container of a project, then drops its record.
pub fn down(
    file: Option<&Path>,
    env_file: Option<&Path>,
    project_override: Option<&str>,
    remove_volumes: bool,
) -> Result<()> {
    let record = resolve_record(file, env_file, project_override)?;
    let containers: Vec<String> = record
        .services
        .values()
        .rev()
        .flat_map(|list| list.iter().rev().map(|c| c.id.clone()))
        .collect();

    if containers.is_empty() {
        println!("Project '{}' has no daemonless containers", record.project);
    } else {
        println!(
            "Stopping Compose project '{}' ({} container(s))...",
            record.project,
            containers.len()
        );
        for id in &containers {
            lifecycle::stop(id, 10).ok();
            lifecycle::remove(id, true).with_context(|| format!("remove container '{id}'"))?;
        }
    }

    if remove_volumes {
        let volumes_dir = default_volumes_dir();
        for name in &record.volumes {
            match remove_named_volume(&volumes_dir, name) {
                Ok(()) => println!("  [-] volume {name} removed"),
                Err(err) => eprintln!("  [!] volume {name}: {err}"),
            }
        }
    }

    delete_project(&record.project)?;
    println!("Project '{}' is down", record.project);
    Ok(())
}

/// Loads the project record, falling back to the live monitor state when the record is gone
/// (for example after `coral system prune`).
fn resolve_record(
    file: Option<&Path>,
    env_file: Option<&Path>,
    project_override: Option<&str>,
) -> Result<ProjectRecord> {
    // The project name needs the Compose file for its default (directory name), but `down` must
    // keep working after the file was deleted, so a missing file is not an error here.
    let compose_path = crate::daemon_client::compose::resolve_compose_file(file).ok();
    let spec = compose_path
        .as_deref()
        .and_then(|path| ComposeSpec::from_file_with_env(path, env_file).ok());
    let project = crate::daemon_client::compose::resolve_project_name(
        project_override,
        spec.as_ref(),
        compose_path.as_deref(),
    );

    if let Some(record) = load_project(&project) {
        return Ok(record);
    }
    let mut record = ProjectRecord {
        project: project.clone(),
        file: compose_path.map(|p| p.to_string_lossy().into_owned()),
        volumes: spec.map(|s| s.volumes).unwrap_or_default(),
        ..ProjectRecord::default()
    };
    for live in monitor_state().reconcile_all() {
        if live.project.as_deref() != Some(project.as_str()) {
            continue;
        }
        let Some(service) = live.service else {
            continue;
        };
        record
            .services
            .entry(service)
            .or_default()
            .push(super::ServiceContainer {
                id: live.id,
                config_hash: live.config_hash.unwrap_or_default(),
            });
    }
    Ok(record)
}
