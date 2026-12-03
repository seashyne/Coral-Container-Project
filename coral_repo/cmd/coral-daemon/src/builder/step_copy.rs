//! `COPY` / `ADD` Dockerfile instruction execution.

use super::cache::{compute_step_key, hash_sources, restore_cached_rootfs, save_cached_rootfs};
use super::context::{copy_context_item, resolve_or_pull_base_image, safe_join_context};
use super::dockerfile::parse_copy_args;
use super::dockerignore::{DockerIgnore, copy_context_filtered, glob_match};
use super::exec::{StepExec, StepInfo};
use anyhow::{Result, anyhow, bail};
use coral_runtime::rootfs::safe_join_rootfs;
use std::fs;
use std::path::Path;
use tracing::warn;

/// Outcome of a `COPY` / `ADD` step.
pub(super) struct CopyOutcome {
    /// Chain key after the step.
    pub chain_key: String,
    /// `true` when the step was served from the build cache.
    pub cached: bool,
}

/// Resolves the copy sources, applies them to the staging rootfs, and updates the build cache.
pub(super) async fn copy_or_add_step(
    exec: &StepExec<'_, '_>,
    step: &StepInfo<'_>,
    chain_key: &str,
    cache_active: &mut bool,
) -> Result<CopyOutcome> {
    let verb = step.verb;
    let arg = step.arg;
    let (from_ref, path_args) = parse_copy_args(arg);
    if path_args.len() < 2 {
        bail!("{verb} requires <src>... <dest>");
    }
    let sources = &path_args[..path_args.len() - 1];
    let dest_raw = &path_args[path_args.len() - 1];

    // Resolve either a build context source or `--from=<stage|index|image>` source.
    let (src_root, is_stage_src, extra_tag) = if let Some(ref fref) = from_ref {
        if exec
            .active_stage_name
            .is_some_and(|n| n.eq_ignore_ascii_case(fref))
            || fref.parse::<usize>().ok() == Some(exec.active_stage_idx)
        {
            bail!("{verb} --from='{fref}' cannot reference the currently building stage");
        } else if let Some(&idx) = exec.stage_names.get(&fref.to_ascii_lowercase())
            && let Some(st) = exec.stages.get(&idx)
        {
            (st.rootfs_dir.clone(), true, st.chain_key.as_bytes().to_vec())
        } else if let Ok(idx) = fref.parse::<usize>()
            && let Some(st) = exec.stages.get(&idx)
        {
            (st.rootfs_dir.clone(), true, st.chain_key.as_bytes().to_vec())
        } else {
            let img_root =
                resolve_or_pull_base_image(fref, exec.opts.images_dir, exec.opts.platform).await?;
            let tag_bytes = img_root.to_string_lossy().as_bytes().to_vec();
            (img_root, true, tag_bytes)
        }
    } else {
        let ctx_dir = exec.opts.context_dir.ok_or_else(|| {
            anyhow!("{verb} instruction requires a build context directory")
        })?;
        (ctx_dir.to_path_buf(), false, Vec::new())
    };

    let sources = expand_glob_sources(sources, &src_root, is_stage_src)?;
    if sources.len() > 1 && !dest_raw.ends_with('/') {
        bail!("{verb} with multiple sources requires a destination directory ending in '/'");
    }

    let src_hash = hash_sources(&src_root, &sources, is_stage_src, &extra_tag)?;
    let next_key = compute_step_key(chain_key, verb, arg, exec.workdir, exec.envs, &src_hash);
    let cache_dir = exec.cache_root.join(&next_key).join("rootfs");

    if *cache_active && cache_dir.is_dir() {
        eprintln!(
            "Step {}/{} : {verb} {arg} [CACHED]",
            step.step_num, step.total_steps
        );
        restore_cached_rootfs(&cache_dir, exec.staging_dir, exec.staging_rootfs)?;
        return Ok(CopyOutcome {
            chain_key: next_key,
            cached: true,
        });
    }

    *cache_active = false;
    eprintln!(
        "Step {}/{} : {verb} {arg}",
        step.step_num, step.total_steps
    );
    let dest_in_container = if dest_raw.starts_with('/') {
        dest_raw.clone()
    } else if exec.workdir == "/" {
        format!("/{dest_raw}")
    } else {
        format!("{}/{dest_raw}", exec.workdir)
    };
    let dest_target = safe_join_rootfs(exec.staging_rootfs, &dest_in_container)?;

    let dockerignore = if !is_stage_src {
        DockerIgnore::load(&src_root)
    } else {
        DockerIgnore::default()
    };
    for src_rel in sources {
        if is_stage_src {
            let src_path = safe_join_rootfs(&src_root, &src_rel)?;
            copy_context_item(&src_path, &dest_target, dest_raw.ends_with('/'))?;
        } else {
            let src_path = safe_join_context(&src_root, &src_rel)?;
            if dockerignore.is_empty() {
                copy_context_item(&src_path, &dest_target, dest_raw.ends_with('/'))?;
            } else {
                copy_context_filtered(
                    &src_path,
                    &dest_target,
                    dest_raw.ends_with('/'),
                    &src_root,
                    &dockerignore,
                )?;
            }
        }
    }
    if !exec.opts.no_cache
        && let Err(err) = save_cached_rootfs(exec.staging_rootfs, exec.staging_dir, &cache_dir)
    {
        warn!(step = step.step_num, error = %err, "failed to save COPY/ADD build cache entry");
    }
    Ok(CopyOutcome {
        chain_key: next_key,
        cached: false,
    })
}

fn has_glob_meta(source: &str) -> bool {
    source.contains('*') || source.contains('?')
}

/// Leading path segments of `pattern` that contain no wildcard (the directory to walk from).
fn glob_base_dir(pattern: &str) -> String {
    let mut base = String::new();
    for segment in pattern.split('/') {
        if has_glob_meta(segment) {
            break;
        }
        if !base.is_empty() {
            base.push('/');
        }
        base.push_str(segment);
    }
    base
}

fn path_depth(rel: &str) -> usize {
    if rel.is_empty() { 0 } else { rel.split('/').count() }
}

/// Expands Dockerfile `COPY`/`ADD` source wildcards (`*`, `?`, `**`) the way Docker does:
/// patterns are matched against source-relative paths and `*` never crosses a `/`.
fn expand_glob_sources(sources: &[String], root: &Path, is_stage_src: bool) -> Result<Vec<String>> {
    let mut expanded = Vec::with_capacity(sources.len());
    for src in sources {
        if !has_glob_meta(src) {
            expanded.push(src.clone());
            continue;
        }
        let pattern = src.trim_start_matches('/');
        let base_rel = glob_base_dir(pattern);
        let base_abs = if is_stage_src {
            safe_join_rootfs(root, &base_rel)?
        } else {
            safe_join_context(root, &base_rel)?
        };
        let depth_budget = if pattern.contains("**") {
            32
        } else {
            (path_depth(pattern) - path_depth(&base_rel)).max(1)
        };
        let mut matched = Vec::new();
        if base_abs.is_dir() {
            collect_glob_matches(&base_abs, &base_rel, pattern, depth_budget, &mut matched)?;
        }
        if matched.is_empty() {
            bail!(
                "COPY source pattern '{src}' matched no files in {}",
                if is_stage_src { "stage rootfs" } else { "build context" }
            );
        }
        matched.sort();
        drop_nested_matches(&mut matched);
        expanded.extend(matched);
    }
    Ok(expanded)
}

fn collect_glob_matches(
    dir: &Path,
    base_rel: &str,
    pattern: &str,
    depth_budget: usize,
    out: &mut Vec<String>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if base_rel.is_empty() {
            name
        } else {
            format!("{base_rel}/{name}")
        };
        if glob_match(pattern, &rel) {
            out.push(rel.clone());
        }
        if depth_budget > 1 && entry.file_type()?.is_dir() {
            collect_glob_matches(&entry.path(), &rel, pattern, depth_budget - 1, out)?;
        }
    }
    Ok(())
}

/// Drops matches already covered by a matched ancestor directory (avoids copying twice).
fn drop_nested_matches(matches: &mut Vec<String>) {
    let all: std::collections::HashSet<String> = matches.iter().cloned().collect();
    matches.retain(|path| {
        let mut offset = 0;
        while let Some(pos) = path[offset..].find('/') {
            if all.contains(&path[..offset + pos]) {
                return false;
            }
            offset += pos + 1;
        }
        true
    });
}

#[cfg(test)]
mod glob_tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        for rel in [
            "package.json",
            "package-lock.json",
            "src/a.js",
            "src/b.txt",
            "src/nested/c.js",
        ] {
            fs::write(dir.path().join(rel), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn expands_copy_wildcards_like_docker() {
        let dir = fixture();
        let ctx = dir.path();

        let lock = expand_glob_sources(&["package-lock.json*".into()], ctx, false).unwrap();
        assert_eq!(lock, vec!["package-lock.json"]);

        let json = expand_glob_sources(&["*.json".into()], ctx, false).unwrap();
        assert_eq!(json, vec!["package-lock.json", "package.json"]);

        let js = expand_glob_sources(&["src/*.js".into()], ctx, false).unwrap();
        assert_eq!(js, vec!["src/a.js"]);

        let deep = expand_glob_sources(&["src/**/*.js".into()], ctx, false).unwrap();
        assert_eq!(deep, vec!["src/a.js", "src/nested/c.js"]);

        let literal = expand_glob_sources(&["src/b.txt".into()], ctx, false).unwrap();
        assert_eq!(literal, vec!["src/b.txt"]);
    }

    #[test]
    fn rejects_patterns_that_match_nothing() {
        let dir = fixture();
        let err = expand_glob_sources(&["*.missing".into()], dir.path(), false).unwrap_err();
        assert!(err.to_string().contains("matched no files"));
    }
}
