//! Local OverlayFS CoW resolution (`coral diff`) and container commit (`coral commit`).

use crate::catalog;
use anyhow::{Context, Result};
use coral_daemon::images;
use coral_oci::OciSpec;
use coral_runtime::StateStore;
use coral_runtime::overlay::commit_overlay_to_rootfs;
use std::fs;
use std::path::{Path, PathBuf};

pub fn resolve_local_container_overlay(state_root: &Path, id: &str) -> Result<(PathBuf, PathBuf)> {
    let bundle_dir = if let Ok(st) = StateStore::new(state_root).load(id) {
        st.bundle
    } else if let Ok(st) = StateStore::new(state_root.join("daemon/runtime-state")).load(id) {
        st.bundle
    } else {
        let daemon_bundle = state_root.join("daemon/bundles").join(id);
        let cli_bundle = state_root.join(".cli-bundles").join(id);
        if daemon_bundle.join("config.json").is_file() {
            daemon_bundle
        } else if cli_bundle.join("config.json").is_file() {
            cli_bundle
        } else {
            anyhow::bail!(
                "container '{id}' not found in local runtime state or coral-daemon (tip: pass `--keep` when using local `coral run`, or run via `--daemon`)"
            );
        }
    };

    let spec = OciSpec::from_file(bundle_dir.join("config.json"))
        .with_context(|| format!("read OCI config.json from {}", bundle_dir.display()))?;
    let raw_root = spec
        .root
        .as_ref()
        .map(|r| r.path.as_str())
        .unwrap_or("rootfs");
    let lower_rootfs = if Path::new(raw_root).is_absolute() {
        PathBuf::from(raw_root)
    } else {
        bundle_dir.join(raw_root)
    };
    let upperdir = bundle_dir.join("overlay/upper");
    Ok((lower_rootfs, upperdir))
}

pub fn commit_local_container(
    state_root: &Path,
    images_dir: &Path,
    container_id: &str,
    new_image: &str,
) -> Result<()> {
    let (lower_rootfs, upperdir) = resolve_local_container_overlay(state_root, container_id)?;
    let slug: String = new_image
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dest_rootfs = images_dir.join(&slug).join("rootfs");
    commit_overlay_to_rootfs(&lower_rootfs, &upperdir, &dest_rootfs).with_context(|| {
        format!(
            "commit container '{container_id}' to '{}'",
            dest_rootfs.display()
        )
    })?;

    let abs_rootfs = fs::canonicalize(&dest_rootfs).unwrap_or(dest_rootfs);
    let size = images::dir_size(&abs_rootfs);
    let id = format!(
        "sha256:commit-{}-{}-{}",
        container_id,
        slug,
        chrono::Utc::now().timestamp_millis()
    );
    let rootfs_str = abs_rootfs.to_string_lossy().into_owned();
    let stored = images::StoredImage {
        id: id.clone(),
        repo_tags: vec![new_image.to_string()],
        size,
        rootfs_path: rootfs_str.clone(),
        managed: true,
    };

    let mut index = images::load_index(images_dir);
    let orphaned = images::upsert_image(&mut index, stored);
    for old in orphaned {
        let _ = images::cleanup_unused_managed_dir(images_dir, &index, &old);
    }
    images::save_index(images_dir, &index)?;
    println!(
        "Committed {container_id} -> {new_image}\n  ID:     {id}\n  Size:   {}\n  Rootfs: {rootfs_str}",
        catalog::format_bytes(size)
    );
    Ok(())
}
