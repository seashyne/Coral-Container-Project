//! Verified download, SHA-256 digest checking, and atomic binary replacement for `coral upgrade`.

use super::github::{ReleaseSelection, lookup_sha256};
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tar::Archive;

/// Downloads an artifact URL to `dest` and returns its lowercase hex SHA-256 digest.
pub async fn download_and_hash(url: &str, dest: &Path) -> Result<String> {
    let client = reqwest::Client::builder()
        .user_agent(format!("coral-cli/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(120))
        .build()
        .context("build download HTTP client")?;

    let mut resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("download {url}"))?;
    if !resp.status().is_success() {
        bail!("download {url} failed with HTTP {}", resp.status());
    }

    let mut file = File::create(dest)
        .with_context(|| format!("create temporary file '{}'", dest.display()))?;
    let mut hasher = Sha256::new();
    while let Some(chunk) = resp.chunk().await.context("read download stream")? {
        file.write_all(&chunk).context("write download chunk")?;
        hasher.update(&chunk);
    }
    file.flush()?;
    Ok(hex_lower(&hasher.finalize()))
}

/// Fetches `SHA256SUMS.txt` and verifies `actual_hex` matches the entry for `asset_name`.
pub async fn verify_release_checksum(
    checksums_url: Option<&str>,
    asset_name: &str,
    actual_hex: &str,
) -> Result<()> {
    let Some(url) = checksums_url else {
        bail!("release is missing SHA256SUMS.txt — refusing unverified upgrade");
    };
    let client = reqwest::Client::builder()
        .user_agent(format!("coral-cli/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .build()?;
    let sums_text = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("fetch {url}"))?
        .error_for_status()
        .context("fetch SHA256SUMS.txt status")?
        .text()
        .await
        .context("read SHA256SUMS.txt body")?;

    verify_checksum_against_text(&sums_text, asset_name, actual_hex)
}

pub fn verify_checksum_against_text(sums_text: &str, asset_name: &str, actual_hex: &str) -> Result<()> {
    let expected = lookup_sha256(sums_text, asset_name)
        .ok_or_else(|| anyhow::anyhow!("SHA256SUMS.txt has no entry for '{asset_name}'"))?;
    if !expected.eq_ignore_ascii_case(actual_hex) {
        bail!(
            "SHA-256 mismatch for {asset_name}!\n  expected: {expected}\n  actual:   {actual_hex}"
        );
    }
    Ok(())
}

/// Returns `true` if `dir` is writable by the current user (user-local install such as `~/.local/bin`).
pub fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".coral-upgrade-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Atomically installs `coral` and `coral-daemon` binaries extracted from a verified `.tar.gz`.
pub fn install_tarball_atomically(tarball_path: &Path, target_bin_dir: &Path) -> Result<Vec<String>> {
    let file = File::open(tarball_path)
        .with_context(|| format!("open tarball '{}'", tarball_path.display()))?;
    let gz = GzDecoder::new(file);
    let mut archive = Archive::new(gz);
    let mut installed = Vec::new();

    for entry in archive.entries().context("read release tarball entries")? {
        let mut entry = entry.context("read tarball entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let fname = {
            let path = entry.path().context("tarball entry path")?;
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name != "coral" && name != "coral-daemon" {
                continue;
            }
            name.to_string()
        };
        let staged = target_bin_dir.join(format!(".{fname}.new-{}", std::process::id()));
        entry
            .unpack(&staged)
            .with_context(|| format!("unpack {fname} to '{}'", staged.display()))?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("chmod 0755 '{}'", staged.display()))?;
        let dest = target_bin_dir.join(fname);
        fs::rename(&staged, &dest)
            .with_context(|| format!("atomically replace '{}'", dest.display()))?;
        installed.push(dest.display().to_string());
    }

    if installed.is_empty() {
        bail!("release tarball did not contain `coral` or `coral-daemon` binaries");
    }
    Ok(installed)
}

/// Performs the full verified upgrade flow (user-local atomic install, or verified `.deb` download
/// with exact `sudo dpkg -i` instructions for root-owned system installs such as `/usr/bin/coral`).
pub async fn perform_upgrade(sel: &ReleaseSelection) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current coral executable path")?;
    let bin_dir = exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("resolve parent directory of '{}'", exe.display()))?;

    if !is_dir_writable(bin_dir) {
        // System/root-owned package install (e.g. /usr/bin/coral from dpkg):
        // download & SHA-256 verify the matching .deb without silently invoking sudo.
        let cache_dir = default_update_cache_dir();
        fs::create_dir_all(&cache_dir)?;
        if let (Some(deb_name), Some(deb_url)) = (&sel.deb_name, &sel.deb_url) {
            let dest = cache_dir.join(deb_name);
            eprintln!("Downloading verified Debian package {deb_name}...");
            let digest = download_and_hash(deb_url, &dest).await?;
            if let Err(err) =
                verify_release_checksum(sel.checksums_url.as_deref(), deb_name, &digest).await
            {
                let _ = fs::remove_file(&dest);
                return Err(err);
            }
            println!("Verified SHA-256 ({digest}) -> {}", dest.display());
            println!("`{}` is owned by root (dpkg package). Install with:", exe.display());
            println!("  sudo dpkg -i '{}' && systemctl --user restart coral-daemon", dest.display());
            warn_shadowed_coral_binaries(&exe);
            return Ok(());
        }
        bail!(
            "directory '{}' is not writable by current user and no .deb asset is available",
            bin_dir.display()
        );
    }

    let tmp_dir = std::env::temp_dir().join(format!("coral-upgrade-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).context("create temporary upgrade directory")?;
    let tar_path = tmp_dir.join(&sel.tarball_name);
    eprintln!("Downloading {}...", sel.tarball_name);
    let download_res = async {
        let digest = download_and_hash(&sel.tarball_url, &tar_path).await?;
        eprintln!("Verifying SHA-256 against SHA256SUMS.txt...");
        verify_release_checksum(sel.checksums_url.as_deref(), &sel.tarball_name, &digest).await?;
        install_tarball_atomically(&tar_path, bin_dir)
    }
    .await;
    let _ = fs::remove_dir_all(&tmp_dir);
    let installed = download_res?;
    for p in &installed {
        println!("Updated {p}");
    }

    // Best-effort restart of user systemd service if active.
    if let Ok(st) = Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", "coral-daemon"])
        .status()
        && st.success()
    {
        let _ = Command::new("systemctl")
            .args(["--user", "restart", "coral-daemon"])
            .status();
        println!("Restarted systemd --user coral-daemon service.");
    }
    println!("Coral upgraded to v{} (SHA-256 verified).", sel.latest_version);
    warn_shadowed_coral_binaries(&exe);
    Ok(())
}

/// Finds other executable `coral` binaries in `path_env` whose canonical path differs from `current_exe`.
pub fn find_shadowed_coral_binaries(current_exe: &Path, path_env: &str) -> Vec<PathBuf> {
    let canonical_self = fs::canonicalize(current_exe).unwrap_or_else(|_| current_exe.to_path_buf());
    let mut shadows = Vec::new();
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join("coral");
        if !candidate.is_file() {
            continue;
        }
        let canonical = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        if canonical != canonical_self && !shadows.contains(&canonical) {
            shadows.push(canonical);
        }
    }
    shadows
}

fn warn_shadowed_coral_binaries(current_exe: &Path) {
    let Ok(path_env) = std::env::var("PATH") else {
        return;
    };
    let shadows = find_shadowed_coral_binaries(current_exe, &path_env);
    if !shadows.is_empty() {
        eprintln!(
            "Warning: found other `coral` binaries in PATH that may shadow `{}`:",
            current_exe.display()
        );
        for s in shadows {
            eprintln!("  - {}", s.display());
        }
        eprintln!("Remove stale copies or run `hash -r` if `coral --version` shows an older build.");
    }
}

fn default_update_cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("coral").join("updates");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".cache").join("coral").join("updates");
    }
    std::env::temp_dir().join("coral-updates")
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    #[test]
    fn checksum_verification_accepts_match_and_rejects_tampering() {
        let sums = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  coral-v2.11.0-linux-x86_64.tar.gz\n";
        assert!(
            verify_checksum_against_text(
                sums,
                "coral-v2.11.0-linux-x86_64.tar.gz",
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            )
            .is_ok()
        );
        assert!(
            verify_checksum_against_text(
                sums,
                "coral-v2.11.0-linux-x86_64.tar.gz",
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
            )
            .is_err()
        );
    }

    #[test]
    fn atomic_tarball_install_replaces_existing_coral_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(bin_dir.join("coral"), b"old-binary").unwrap();

        let tar_path = tmp.path().join("release.tar.gz");
        {
            let f = File::create(&tar_path).unwrap();
            let gz = GzEncoder::new(f, Compression::fast());
            let mut tar = tar::Builder::new(gz);
            // Mirror CI release tarballs which include a top-level `coral/` directory entry.
            let mut dir_hdr = tar::Header::new_gnu();
            dir_hdr.set_entry_type(tar::EntryType::Directory);
            dir_hdr.set_size(0);
            dir_hdr.set_mode(0o755);
            dir_hdr.set_cksum();
            tar.append_data(&mut dir_hdr, "coral/", std::io::empty())
                .unwrap();

            let payload = b"#!/bin/sh\necho new-coral\n";
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(payload.len() as u64);
            hdr.set_mode(0o755);
            hdr.set_cksum();
            tar.append_data(&mut hdr, "coral/coral", &payload[..])
                .unwrap();
            tar.finish().unwrap();
        }

        let installed = install_tarball_atomically(&tar_path, &bin_dir).unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(
            fs::read(bin_dir.join("coral")).unwrap(),
            b"#!/bin/sh\necho new-coral\n"
        );
    }

    #[test]
    fn detects_shadowed_coral_binaries_in_path() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("local");
        let dir_b = tmp.path().join("usr");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        let shadow = dir_a.join("coral");
        let active = dir_b.join("coral");
        fs::write(&shadow, b"old").unwrap();
        fs::write(&active, b"new").unwrap();

        let path_env = format!("{}:{}", dir_a.display(), dir_b.display());
        let found = find_shadowed_coral_binaries(&active, &path_env);
        assert_eq!(found, vec![fs::canonicalize(&shadow).unwrap()]);
    }
}
