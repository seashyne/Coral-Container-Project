//! Client side of the broker protocol (`attach` / `detach`).

use super::{BrokerReply, BrokerRequest};
use anyhow::{Context, Result, anyhow, bail};
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::os::unix::net::UnixStream;
use std::path::Path;

/// Registers a container with its network broker and returns the allocated IP.
pub fn attach(
    socket: &Path,
    id: &str,
    name: &str,
    pid: i32,
    aliases: &[String],
    bundle: &Path,
) -> Result<Ipv4Addr> {
    let reply = call(
        socket,
        &BrokerRequest::Attach {
            id: id.to_string(),
            name: name.to_string(),
            pid,
            aliases: aliases.to_vec(),
            bundle: bundle.to_path_buf(),
        },
    )?;
    reply
        .ip
        .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
        .ok_or_else(|| anyhow!("broker did not return an IP address"))
}

pub fn detach(socket: &Path, id: &str) -> Result<()> {
    call(socket, &BrokerRequest::Detach { id: id.to_string() })?;
    Ok(())
}

fn call(socket: &Path, request: &BrokerRequest) -> Result<BrokerReply> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("connect to network broker '{}'", socket.display()))?;
    let mut payload = serde_json::to_string(request)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let reply: BrokerReply = serde_json::from_str(line.trim())
        .with_context(|| format!("parse broker reply for '{}'", socket.display()))?;
    if !reply.ok {
        bail!(
            "network broker error: {}",
            reply.error.unwrap_or_else(|| "unknown".into())
        );
    }
    Ok(reply)
}
