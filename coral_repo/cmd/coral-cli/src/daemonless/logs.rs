//! Local log streaming for daemonless containers (`coral logs <id>` fallback).

use super::{container_dir, monitor_state};
use coral_monitor::state::MonitorState;
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

/// Prints (and optionally follows) the container log file.
pub fn show_logs(id: &str, tail: Option<usize>, follow: bool) -> Result<()> {
    let state = monitor_state();
    let record = state
        .reconcile(id)
        .with_context(|| format!("container '{id}' not found in daemonless state"))?;
    let path = record.log_path.clone();
    if !path.exists() {
        bail!("no log file yet for container '{id}' (path: {})", path.display());
    }

    let start = if let Some(n) = tail.filter(|n| *n > 0) {
        tail_offset(&path, n)?
    } else {
        0
    };
    let mut file = File::open(&path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut inode = file.metadata()?.ino();

    loop {
        let mut buf = [0u8; 8192];
        let n = file.read(&mut buf)?;
        if n > 0 {
            let mut out = std::io::stdout();
            out.write_all(&buf[..n])?;
            out.flush()?;
            continue;
        }
        if !follow {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
        // Rotation renames the active file; reopen when the inode changes.
        let current_inode = std::fs::metadata(&path).map(|m| m.ino()).unwrap_or(inode);
        if current_inode != inode {
            inode = current_inode;
            file = File::open(&path)?;
            file.seek(SeekFrom::Start(0))?;
            continue;
        }
        // Stop following once the container is gone and the file is drained.
        let alive = state
            .load(id)
            .map(|r| r.is_active())
            .unwrap_or(false);
        if !alive && container_dir(id).join("stop.requested").exists() {
            break;
        }
    }
    Ok(())
}

/// Byte offset that leaves the last `n` lines in view.
fn tail_offset(path: &std::path::Path, n: usize) -> Result<u64> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(0);
    }
    let mut pos = len;
    let mut seen = 0usize;
    let mut buf = [0u8; 4096];
    while pos > 0 && seen <= n {
        let read_len = pos.min(buf.len() as u64);
        pos -= read_len;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut buf[..read_len as usize])?;
        for byte in buf[..read_len as usize].iter().rev() {
            if *byte == b'\n' {
                seen += 1;
                if seen > n {
                    return Ok(pos + 1);
                }
            }
        }
    }
    Ok(0)
}
