//! GitHub Releases client, SemVer comparison, SHA256SUMS parser, and arch asset selector
//! for `coral upgrade`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::time::Duration;

pub const DEFAULT_REPO: &str = "seashyne/Coral-Container-Project";
const DEFAULT_API_BASE: &str = "https://api.github.com";

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseSelection {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub arch: String,
    pub release_url: String,
    pub published_at: String,
    pub tarball_name: String,
    pub tarball_url: String,
    pub deb_name: Option<String>,
    pub deb_url: Option<String>,
    pub checksums_url: Option<String>,
}

/// Returns the canonical Coral Linux release architecture (`x86_64` or `aarch64`).
pub fn host_linux_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        _ => "x86_64",
    }
}

/// Compares two semantic version strings (ignoring optional leading `v` and pre-release suffix).
pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let parse = |raw: &str| -> (u64, u64, u64, bool) {
        let stripped = raw.trim().trim_start_matches('v');
        let (core, is_pre) = match stripped.split_once('-') {
            Some((c, _)) => (c, true),
            None => (stripped, false),
        };
        let mut parts = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
        let maj = parts.next().unwrap_or(0);
        let min = parts.next().unwrap_or(0);
        let pat = parts.next().unwrap_or(0);
        (maj, min, pat, !is_pre)
    };
    parse(a).cmp(&parse(b))
}

/// Parses a `SHA256SUMS.txt` file and returns the expected lowercase hex SHA-256 for `filename`.
pub fn lookup_sha256(sums_text: &str, filename: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((digest, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let target = rest.trim_start().trim_start_matches('*');
        let basename = target.rsplit('/').next().unwrap_or(target);
        if basename == filename && digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

/// Fetches the latest (or specific `target_tag`) GitHub Release for Coral.
pub async fn fetch_release(target_tag: Option<&str>) -> Result<GitHubRelease> {
    let repo = std::env::var("CORAL_UPDATE_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_string());
    let api_base = std::env::var("CORAL_UPDATE_API_BASE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string());

    let url = match target_tag.map(str::trim).filter(|s| !s.is_empty()) {
        Some(tag) => {
            let normalized = if tag.starts_with('v') {
                tag.to_string()
            } else {
                format!("v{tag}")
            };
            format!("{}/repos/{repo}/releases/tags/{normalized}", api_base.trim_end_matches('/'))
        }
        None => format!("{}/repos/{repo}/releases/latest", api_base.trim_end_matches('/')),
    };

    let client = reqwest::Client::builder()
        .user_agent(format!("coral-cli/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()
        .context("build GitHub HTTP client")?;

    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .with_context(|| format!("fetch release metadata from {url}"))?;

    if !resp.status().is_success() {
        bail!("GitHub Releases API returned HTTP {} for {url}", resp.status());
    }
    resp.json::<GitHubRelease>()
        .await
        .context("parse GitHub Release JSON")
}

/// Picks the host-matching tarball, `.deb`, and `SHA256SUMS.txt` URLs from a GitHub release.
pub fn select_assets(release: &GitHubRelease, current_version: &str, arch: &str) -> Result<ReleaseSelection> {
    let latest = release.tag_name.trim_start_matches('v').to_string();
    let tar_suffix = format!("linux-{arch}.tar.gz");
    let deb_arch = if arch == "aarch64" { "arm64" } else { "amd64" };
    let deb_suffix = format!("_{deb_arch}.deb");

    let tarball = release
        .assets
        .iter()
        .find(|a| a.name.starts_with("coral-") && a.name.ends_with(&tar_suffix))
        .ok_or_else(|| anyhow::anyhow!("release {} has no Linux {arch} tarball asset", release.tag_name))?;

    let deb = release
        .assets
        .iter()
        .find(|a| a.name.starts_with("coral-runtime_") && a.name.ends_with(&deb_suffix));
    let sums = release.assets.iter().find(|a| a.name == "SHA256SUMS.txt");

    Ok(ReleaseSelection {
        current_version: current_version.trim_start_matches('v').to_string(),
        latest_version: latest.clone(),
        update_available: compare_semver(current_version, &latest) == Ordering::Less,
        arch: arch.to_string(),
        release_url: release.html_url.clone(),
        published_at: release.published_at.clone(),
        tarball_name: tarball.name.clone(),
        tarball_url: tarball.browser_download_url.clone(),
        deb_name: deb.map(|d| d.name.clone()),
        deb_url: deb.map(|d| d.browser_download_url.clone()),
        checksums_url: sums.map(|s| s.browser_download_url.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_and_prerelease_cleanly() {
        assert_eq!(compare_semver("2.10.0", "v2.11.0"), Ordering::Less);
        assert_eq!(compare_semver("v2.11.0", "2.11.0"), Ordering::Equal);
        assert_eq!(compare_semver("2.11.1", "2.11.0"), Ordering::Greater);
        assert_eq!(compare_semver("2.11.0-rc1", "2.11.0"), Ordering::Less);
    }

    #[test]
    fn parses_sha256sums_and_selects_arch_assets() {
        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  coral-v2.11.0-linux-x86_64.tar.gz\n\
                    bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *coral-runtime_2.11.0_arm64.deb\n\
                    cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc  Coral Desktop_2.11.0_amd64.deb\n";
        assert_eq!(
            lookup_sha256(sums, "coral-v2.11.0-linux-x86_64.tar.gz").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(
            lookup_sha256(sums, "coral-runtime_2.11.0_arm64.deb").as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert_eq!(
            lookup_sha256(sums, "Coral Desktop_2.11.0_amd64.deb").as_deref(),
            Some("cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc")
        );
        assert_eq!(lookup_sha256(sums, "missing.tar.gz"), None);

        let rel = GitHubRelease {
            tag_name: "v2.11.0".into(),
            html_url: "https://example/releases/v2.11.0".into(),
            published_at: "2026-12-06T00:00:00Z".into(),
            assets: vec![
                GitHubAsset {
                    name: "coral-v2.11.0-linux-aarch64.tar.gz".into(),
                    browser_download_url: "https://example/arm.tar.gz".into(),
                },
                GitHubAsset {
                    name: "coral-runtime_2.11.0_arm64.deb".into(),
                    browser_download_url: "https://example/arm.deb".into(),
                },
                GitHubAsset {
                    name: "SHA256SUMS.txt".into(),
                    browser_download_url: "https://example/SHA256SUMS.txt".into(),
                },
            ],
        };
        let sel = select_assets(&rel, "2.10.0", "aarch64").unwrap();
        assert!(sel.update_available);
        assert_eq!(sel.tarball_name, "coral-v2.11.0-linux-aarch64.tar.gz");
        assert_eq!(sel.deb_name.as_deref(), Some("coral-runtime_2.11.0_arm64.deb"));
    }
}
