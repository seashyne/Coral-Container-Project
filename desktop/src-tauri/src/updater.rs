//! GitHub Releases update checker for Coral Desktop (`check_for_updates` Tauri command).

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::time::Duration;

const REPO: &str = "seashyne/Coral-Container-Project";

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub download_url: String,
    pub asset_name: String,
    pub published_at: String,
}

pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let parse = |raw: &str| -> (u64, u64, u64, bool) {
        let stripped = raw.trim().trim_start_matches('v');
        let (core, is_pre) = match stripped.split_once('-') {
            Some((c, _)) => (c, true),
            None => (stripped, false),
        };
        let mut parts = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            !is_pre,
        )
    };
    parse(a).cmp(&parse(b))
}

fn pick_desktop_asset<'a>(assets: &'a [GhAsset], os: &str, arch: &str) -> Option<&'a GhAsset> {
    let suffixes: &[&str] = match (os, arch) {
        ("windows", _) => &["x64-setup.exe", ".msi"],
        ("macos", "aarch64") => &["aarch64.dmg", ".dmg"],
        ("macos", _) => &["x64.dmg", ".dmg"],
        ("linux", "aarch64") => &["arm64.deb", "aarch64.AppImage", ".deb"],
        _ => &["amd64.deb", "amd64.AppImage", ".rpm"],
    };
    for suffix in suffixes {
        if let Some(hit) = assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().contains("desktop") && a.name.ends_with(suffix))
        {
            return Some(hit);
        }
    }
    None
}

#[tauri::command]
pub async fn check_for_updates() -> Result<UpdateInfo, String> {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let client = reqwest::Client::builder()
        .user_agent(format!("coral-desktop/{current}"))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("init HTTP client: {e}"))?;

    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("check GitHub Releases: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub API returned HTTP {}", resp.status()));
    }
    let rel: GhRelease = resp
        .json()
        .await
        .map_err(|e| format!("parse release JSON: {e}"))?;

    let latest = rel.tag_name.trim_start_matches('v').to_string();
    let picked = pick_desktop_asset(&rel.assets, std::env::consts::OS, std::env::consts::ARCH);

    Ok(UpdateInfo {
        update_available: compare_semver(&current, &latest) == Ordering::Less,
        current_version: current,
        latest_version: latest,
        release_url: rel.html_url.clone(),
        download_url: picked
            .map(|a| a.browser_download_url.clone())
            .unwrap_or(rel.html_url),
        asset_name: picked.map(|a| a.name.clone()).unwrap_or_default(),
        published_at: rel.published_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_matching_desktop_installer_per_os_and_arch() {
        let assets = vec![
            GhAsset {
                name: "Coral.Desktop_2.11.0_amd64.deb".into(),
                browser_download_url: "https://example/linux.deb".into(),
            },
            GhAsset {
                name: "Coral.Desktop_2.11.0_x64-setup.exe".into(),
                browser_download_url: "https://example/win.exe".into(),
            },
            GhAsset {
                name: "Coral.Desktop_2.11.0_aarch64.dmg".into(),
                browser_download_url: "https://example/mac.dmg".into(),
            },
        ];
        assert_eq!(
            pick_desktop_asset(&assets, "linux", "x86_64").unwrap().name,
            "Coral.Desktop_2.11.0_amd64.deb"
        );
        assert_eq!(
            pick_desktop_asset(&assets, "windows", "x86_64").unwrap().name,
            "Coral.Desktop_2.11.0_x64-setup.exe"
        );
        assert_eq!(
            pick_desktop_asset(&assets, "macos", "aarch64").unwrap().name,
            "Coral.Desktop_2.11.0_aarch64.dmg"
        );
        assert_eq!(compare_semver("2.10.0", "2.11.0"), Ordering::Less);
    }
}
