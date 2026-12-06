//! `coral upgrade` (alias `coral self-update`) — SHA-256 verified self-updater for Coral CLI & daemon.

mod github;
mod install;

use anyhow::Result;
use std::process::ExitCode;

/// Checks GitHub Releases for a newer Coral version and optionally downloads, verifies (SHA-256),
/// and installs it atomically.
pub async fn cmd_upgrade(
    check_only: bool,
    target_version: Option<String>,
    force: bool,
    json: bool,
) -> Result<ExitCode> {
    let current = env!("CARGO_PKG_VERSION");
    let arch = github::host_linux_arch();
    let release = github::fetch_release(target_version.as_deref()).await?;
    let sel = github::select_assets(&release, current, arch)?;

    if json {
        println!("{}", serde_json::to_string_pretty(&sel)?);
        if check_only {
            return Ok(ExitCode::SUCCESS);
        }
    }

    if check_only {
        if sel.update_available {
            println!(
                "Update available: v{} -> v{} ({})\nRelease: {}\nRun `coral upgrade` to install.",
                sel.current_version, sel.latest_version, sel.arch, sel.release_url
            );
        } else {
            println!(
                "Coral is already up to date (v{}, latest v{}).",
                sel.current_version, sel.latest_version
            );
        }
        return Ok(ExitCode::SUCCESS);
    }

    if !sel.update_available && !force && target_version.is_none() {
        println!(
            "Coral is already up to date (v{}). Pass `--force` to reinstall.",
            sel.current_version
        );
        return Ok(ExitCode::SUCCESS);
    }

    install::perform_upgrade(&sel).await?;
    Ok(ExitCode::SUCCESS)
}
