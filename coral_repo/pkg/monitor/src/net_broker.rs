//! Per-network broker for daemonless containers.
//!
//! The first container joining a custom Coral network starts `coral __net-broker`, which owns
//! the rootless L2 switch for that network. Containers register after their process exists so
//! the broker can plug their network namespace into the switch, maintain a sibling `/etc/hosts`
//! mesh, and exit once the last member leaves.

use anyhow::{Context, Result, anyhow, bail};
use coral_net::RootlessVSwitch;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Request sent by a monitor over the broker socket.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum BrokerRequest {
    Attach {
        id: String,
        name: String,
        pid: i32,
        #[serde(default)]
        aliases: Vec<String>,
        bundle: PathBuf,
    },
    Detach {
        id: String,
    },
    List,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerMember {
    pub id: String,
    pub name: String,
    pub ip: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub bundle: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BrokerReply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<BrokerMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BrokerReply {
    fn fail(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            ip: None,
            members: Vec::new(),
            error: Some(msg.into()),
        }
    }
}

/// Paths owned by one network's broker.
pub struct BrokerPaths {
    pub dir: PathBuf,
    pub socket: PathBuf,
    pub pid_file: PathBuf,
    pub lock: PathBuf,
    pub members_dir: PathBuf,
}

impl BrokerPaths {
    pub fn new(containers_root: &Path, network: &str) -> Self {
        let dir = containers_root
            .parent()
            .unwrap_or(Path::new("."))
            .join("networks")
            .join(network);
        Self {
            socket: dir.join("broker.sock"),
            pid_file: dir.join("broker.pid"),
            lock: dir.join("broker.lock"),
            members_dir: dir.join("members"),
            dir,
        }
    }

    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.members_dir)
            .with_context(|| format!("create broker dir '{}'", self.dir.display()))
    }
}

/// `true` for a user-defined network (anything but host/none/bridge that exists on disk).
pub fn is_custom_network(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && !name.eq_ignore_ascii_case("host")
        && !name.eq_ignore_ascii_case("none")
        && !name.eq_ignore_ascii_case("bridge")
        && !name.eq_ignore_ascii_case("isolated")
        && coral_net::find_network(name).is_some()
}

/// Runs the broker until the last member detaches.
///
/// The `flock` on `broker.lock` makes concurrent starts safe: the loser exits immediately
/// instead of unlinking the winner's socket.
pub fn serve(network: &str, containers_root: &Path) -> Result<()> {
    let rec = coral_net::find_network(network).ok_or_else(|| {
        anyhow!("network '{network}' not found — create it with `coral network create {network}`")
    })?;
    let paths = BrokerPaths::new(containers_root, network);
    paths.ensure()?;

    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&paths.lock)
        .with_context(|| format!("open broker lock '{}'", paths.lock.display()))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }

    let _ = std::fs::remove_file(&paths.socket);
    let mut switch = RootlessVSwitch::start(&rec.subnet).context("start rootless vswitch")?;
    let listener = UnixListener::bind(&paths.socket)
        .with_context(|| format!("bind broker socket '{}'", paths.socket.display()))?;
    listener.set_nonblocking(true)?;
    std::fs::write(&paths.pid_file, std::process::id().to_string())?;

    let mut members: BTreeMap<String, (BrokerMember, i32)> = BTreeMap::new();
    let mut assigned: BTreeMap<String, Ipv4Addr> = BTreeMap::new();
    let mut ever_had_members = false;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let Ok(mut writer) = stream.try_clone() else {
                    continue;
                };
                let (reply, was_detach) =
                    match handle(&mut switch, &paths, &mut members, &mut assigned, stream) {
                        Ok(result) => result,
                        Err(err) => (BrokerReply::fail(err.to_string()), false),
                    };
                let _ = write_reply(&mut writer, &reply);
                if reply.ok && !members.is_empty() {
                    ever_had_members = true;
                }
                if was_detach && members.is_empty() {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                // Sweep members whose process died without detaching (SIGKILL, state-root
                // wipe, monitor crash) so an abandoned broker cannot linger forever.
                std::thread::sleep(Duration::from_millis(200));
                if prune_dead_members(&mut switch, &paths, &mut members) {
                    rewrite_hosts(&members)?;
                }
                if ever_had_members && members.is_empty() {
                    break;
                }
            }
            Err(_) => continue,
        }
    }

    let _ = std::fs::remove_file(&paths.socket);
    let _ = std::fs::remove_file(&paths.pid_file);
    Ok(())
}

fn write_reply(writer: &mut UnixStream, reply: &BrokerReply) -> Result<()> {
    let mut payload = serde_json::to_string(reply)?;
    payload.push('\n');
    writer.write_all(payload.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// Handles one request; the bool is `true` when it was a detach (the broker may now exit).
fn handle(
    switch: &mut RootlessVSwitch,
    paths: &BrokerPaths,
    members: &mut BTreeMap<String, (BrokerMember, i32)>,
    assigned: &mut BTreeMap<String, Ipv4Addr>,
    stream: UnixStream,
) -> Result<(BrokerReply, bool)> {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let request: BrokerRequest = serde_json::from_str(line.trim())?;

    match request {
        BrokerRequest::Attach {
            id,
            name,
            pid,
            aliases,
            bundle,
        } => {
            // Reuse the address across restarts of the same container.
            let ip = match assigned.get(&id) {
                Some(ip) => *ip,
                None => {
                    let ip = switch.allocate_ip();
                    assigned.insert(id.clone(), ip);
                    ip
                }
            };
            switch
                .attach_container(&id, pid, ip)
                .with_context(|| format!("attach container '{id}' to the switch"))?;
            let member = BrokerMember {
                id: id.clone(),
                name,
                ip: ip.to_string(),
                aliases,
                bundle,
            };
            members.insert(id.clone(), (member.clone(), pid));
            write_member_file(paths, &member)?;
            rewrite_hosts(members)?;
            Ok((
                BrokerReply {
                    ok: true,
                    ip: Some(ip.to_string()),
                    members: members.values().map(|(m, _)| m.clone()).collect(),
                    error: None,
                },
                false,
            ))
        }
        BrokerRequest::Detach { id } => {
            switch.detach_container(&id);
            members.remove(&id);
            let _ = std::fs::remove_file(paths.members_dir.join(format!("{id}.json")));
            rewrite_hosts(members)?;
            Ok((
                BrokerReply {
                    ok: true,
                    ip: None,
                    members: members.values().map(|(m, _)| m.clone()).collect(),
                    error: None,
                },
                true,
            ))
        }
        BrokerRequest::List => Ok((
            BrokerReply {
                ok: true,
                ip: None,
                members: members.values().map(|(m, _)| m.clone()).collect(),
                error: None,
            },
            false,
        )),
    }
}

/// Drops members whose process is gone; returns `true` when the mesh changed.
fn prune_dead_members(
    switch: &mut RootlessVSwitch,
    paths: &BrokerPaths,
    members: &mut BTreeMap<String, (BrokerMember, i32)>,
) -> bool {
    let dead: Vec<String> = members
        .iter()
        .filter(|(_, (_, pid))| !crate::state::pid_alive(*pid))
        .map(|(id, _)| id.clone())
        .collect();
    for id in &dead {
        switch.detach_container(id);
        members.remove(id);
        let _ = std::fs::remove_file(paths.members_dir.join(format!("{id}.json")));
    }
    !dead.is_empty()
}

fn write_member_file(paths: &BrokerPaths, member: &BrokerMember) -> Result<()> {
    let body = serde_json::to_vec_pretty(member)?;
    let target = paths.members_dir.join(format!("{}.json", member.id));
    let tmp = paths.members_dir.join(format!(".{}.tmp", member.id));
    std::fs::write(&tmp, body)?;
    std::fs::rename(tmp, target)?;
    Ok(())
}

/// Rewrites the `# coral-mesh` block of every member's `coral-hosts` file.
///
/// The file is truncated in place (never renamed) because it is bind-mounted read-only into a
/// running container: replacing the inode would hide the update from the container.
fn rewrite_hosts(members: &BTreeMap<String, (BrokerMember, i32)>) -> Result<()> {
    let mut block = String::from("# coral-mesh\n");
    for (member, _) in members.values() {
        let mut names = vec![member.name.clone()];
        names.extend(member.aliases.iter().cloned());
        names.push(member.id.clone());
        names.sort();
        names.dedup();
        block.push_str(&format!("{}\t{}\n", member.ip, names.join(" ")));
    }
    for (member, _) in members.values() {
        let hosts = member.bundle.join("coral-hosts");
        let Ok(existing) = std::fs::read_to_string(&hosts) else {
            continue;
        };
        let base = existing
            .split("# coral-mesh")
            .next()
            .unwrap_or_default()
            .trim_end();
        write_in_place(&hosts, &format!("{base}\n{block}"))?;
    }
    Ok(())
}

fn write_in_place(path: &Path, body: &str) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .with_context(|| format!("open '{}' for rewrite", path.display()))?;
    file.write_all(body.as_bytes())?;
    file.flush()?;
    Ok(())
}

/// Ensures a broker is running for `network` and returns its socket path.
pub fn ensure_broker(containers_root: &Path, network: &str) -> Result<PathBuf> {
    let paths = BrokerPaths::new(containers_root, network);
    paths.ensure()?;
    if broker_alive(&paths) {
        return Ok(paths.socket);
    }
    spawn_broker(containers_root, network)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if paths.socket.exists() && broker_alive(&paths) {
            return Ok(paths.socket);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    bail!("network broker for '{network}' did not start within 5s")
}

fn broker_alive(paths: &BrokerPaths) -> bool {
    let Ok(raw) = std::fs::read_to_string(&paths.pid_file) else {
        return false;
    };
    let Ok(pid) = raw.trim().parse::<i32>() else {
        return false;
    };
    crate::state::pid_alive(pid) && paths.socket.exists()
}

fn spawn_broker(containers_root: &Path, network: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().context("resolve coral executable")?;
    let paths = BrokerPaths::new(containers_root, network);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.dir.join("broker.log"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("__net-broker")
        .arg("--network")
        .arg(network)
        .arg("--root")
        .arg(containers_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().context("spawn network broker")?;
    Ok(())
}

mod client;

pub use client::{attach, detach};

#[cfg(test)]
mod tests;
