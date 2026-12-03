//! Linux network namespace (`CLONE_NEWNET`) loopback bring-up, TCP/UDP port mapping parser,
//! and rootless cross-NetNS TCP/UDP socket connector via `fork()` + `setns()` + `SCM_RIGHTS`.

mod connector;
#[cfg(test)]
mod tests;

use crate::NetError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub use connector::{connect_container_port, connect_container_udp};

/// Brings the `lo` loopback interface UP inside the caller's current Linux network namespace.
///
/// Must be called inside a newly unshared `CLONE_NEWNET` namespace where the process has `CAP_NET_ADMIN`.
pub fn bring_loopback_up() -> Result<(), NetError> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(NetError::Io(std::io::Error::last_os_error()));
    }

    let mut ifr: libc::ifreq = unsafe { std::mem::zeroed() };
    let name = b"lo\0";
    for (dst, src) in ifr.ifr_name.iter_mut().zip(name.iter()) {
        *dst = *src as libc::c_char;
    }

    let res = unsafe {
        if libc::ioctl(fd, libc::SIOCGIFFLAGS, &mut ifr) < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            ifr.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
            if libc::ioctl(fd, libc::SIOCSIFFLAGS, &ifr) < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    };

    unsafe {
        libc::close(fd);
    }

    res.map_err(NetError::Io)
}

/// Transport protocol for published container ports.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum PortProtocol {
    #[default]
    Tcp,
    Udp,
}

impl std::fmt::Display for PortProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp => f.write_str("tcp"),
            Self::Udp => f.write_str("udp"),
        }
    }
}

/// Port publish specification (`HOST_PORT:CONTAINER_PORT[/tcp|/udp]`,
/// `BIND_IP:HOST_PORT:CONTAINER_PORT[/tcp|/udp]`, or `PORT[/tcp|/udp]`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortMapping {
    pub bind_ip: String,
    pub host_port: u16,
    pub container_port: u16,
    #[serde(default)]
    pub protocol: PortProtocol,
}

impl PortMapping {
    /// Parses exactly one mapping; ranges are rejected.
    pub fn parse(raw: &str) -> Result<Self, NetError> {
        let mut all = Self::parse_many(raw)?;
        if all.len() != 1 {
            return Err(NetError::Validation(format!(
                "expected a single port mapping in '{raw}', got {} (use `parse_many` for ranges)",
                all.len()
            )));
        }
        Ok(all.remove(0))
    }

    /// Expands `HOST[-HOST]:CTR[-CTR][/tcp|/udp]` (optionally prefixed with a bind IP) into one
    /// mapping per port pair, mirroring Docker's `-p 8000-8010:8000-8010`.
    ///
    /// A range on one side requires the same number of ports on the other, as in Docker.
    pub fn parse_many(raw: &str) -> Result<Vec<Self>, NetError> {
        let trimmed = raw.trim();
        let (addr_part, protocol) = match trimmed.rsplit_once('/') {
            Some((base, proto_raw)) => {
                let proto = match proto_raw.trim().to_ascii_lowercase().as_str() {
                    "tcp" => PortProtocol::Tcp,
                    "udp" => PortProtocol::Udp,
                    other => {
                        return Err(NetError::Validation(format!(
                            "unsupported port protocol '{other}' in '{raw}' (expected 'tcp' or 'udp')"
                        )));
                    }
                };
                (base.trim(), proto)
            }
            None => (trimmed, PortProtocol::Tcp),
        };

        let parts: Vec<&str> = addr_part.split(':').collect();
        let (bind_ip, host_str, ctr_str) = match parts.as_slice() {
            [p] => ("0.0.0.0", *p, *p),
            [h, c] => ("0.0.0.0", *h, *c),
            [ip, h, c] => (if ip.trim().is_empty() { "0.0.0.0" } else { ip.trim() }, *h, *c),
            _ => {
                return Err(NetError::Validation(format!(
                    "invalid port mapping '{raw}' (expected HOST_PORT:CONTAINER_PORT[/tcp|/udp] or IP:HOST_PORT:CONTAINER_PORT[/tcp|/udp])"
                )));
            }
        };

        // `-p 0:80` asks the kernel for a free host port, so zero is valid on the host side only.
        let (host_start, host_end) = parse_port_range(host_str, "host", raw, true)?;
        let (ctr_start, ctr_end) = parse_port_range(ctr_str, "container", raw, false)?;
        let host_len = u32::from(host_end) - u32::from(host_start) + 1;
        let ctr_len = u32::from(ctr_end) - u32::from(ctr_start) + 1;
        if host_len != ctr_len {
            return Err(NetError::Validation(format!(
                "port ranges must have the same length in '{raw}' ({host_len} host port(s) vs {ctr_len} container port(s))"
            )));
        }

        Ok((0..host_len)
            .map(|offset| Self {
                bind_ip: bind_ip.to_string(),
                host_port: host_start + offset as u16,
                container_port: ctr_start + offset as u16,
                protocol,
            })
            .collect())
    }

    /// Expands every spec and rejects a host socket published twice, as Docker does.
    ///
    /// `parse_many` only sees one spec at a time, so collisions *across* specs (`-p 8080:80
    /// -p 8080:81`, or a range that overlaps a later single port) have to be caught here, before
    /// anything binds. Ephemeral (`:0`) specs are exempt: the kernel hands out a distinct free
    /// port per request, so two of them can never collide. Mappings come back in request order,
    /// with `:0` still unresolved for the binder to fill in.
    pub fn resolve_specs<I, S>(specs: I) -> Result<Vec<Self>, NetError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut resolved = Vec::new();
        let mut published: HashSet<(String, u16, PortProtocol)> = HashSet::new();
        for raw in specs {
            for pm in Self::parse_many(raw.as_ref())? {
                if !pm.is_ephemeral()
                    && !published.insert((pm.bind_ip.clone(), pm.host_port, pm.protocol))
                {
                    return Err(NetError::DuplicatePort(format!(
                        "host port {}:{}/{} is published more than once",
                        pm.bind_ip, pm.host_port, pm.protocol
                    )));
                }
                resolved.push(pm);
            }
        }
        Ok(resolved)
    }

    /// True when the host port is `0`, i.e. the kernel picks a free port at bind time.
    pub fn is_ephemeral(&self) -> bool {
        self.host_port == 0
    }

    /// Serializes back to a `coral.ports` spec, so a resolved ephemeral port can be persisted and
    /// re-published by `coral port` / `coral ps`.
    pub fn to_spec(&self) -> String {
        let base = if self.bind_ip == "0.0.0.0" {
            format!("{}:{}", self.host_port, self.container_port)
        } else {
            format!("{}:{}:{}", self.bind_ip, self.host_port, self.container_port)
        };
        match self.protocol {
            PortProtocol::Tcp => base,
            PortProtocol::Udp => format!("{base}/udp"),
        }
    }
}

/// Parses `PORT` or `START-END` into an inclusive range.
///
/// `allow_zero` admits the single port `0`, which asks the kernel for an ephemeral port; it is
/// only meaningful for the host side of a mapping and never for a range.
fn parse_port_range(
    text: &str,
    what: &str,
    raw: &str,
    allow_zero: bool,
) -> Result<(u16, u16), NetError> {
    let (start_str, end_str) = match text.split_once('-') {
        Some((a, b)) => (a, b),
        None => (text, text),
    };
    let start: u16 = start_str.trim().parse().map_err(|_| {
        NetError::Validation(format!("invalid {what} port '{text}' in '{raw}'"))
    })?;
    let end: u16 = end_str.trim().parse().map_err(|_| {
        NetError::Validation(format!("invalid {what} port '{text}' in '{raw}'"))
    })?;
    if allow_zero && start == 0 && end == 0 {
        return Ok((0, 0));
    }
    if start == 0 || end == 0 {
        return Err(NetError::Validation(format!(
            "port numbers must be non-zero in '{raw}' (only a single `0` host port is allowed, for an ephemeral port)"
        )));
    }
    if end < start {
        return Err(NetError::Validation(format!(
            "invalid {what} port range '{text}' in '{raw}' (end is below start)"
        )));
    }
    Ok((start, end))
}

impl std::fmt::Display for PortMapping {
    /// Docker's `ps` notation: `0.0.0.0:8080->80/tcp`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}->{}/{}",
            self.bind_ip, self.host_port, self.container_port, self.protocol
        )
    }
}

/// Binds an IPv6 wildcard socket with `IPV6_V6ONLY=1`.
///
/// `V6ONLY` is required so this listener can coexist with the IPv4 wildcard listener on the same
/// port: on Linux the default (`net.ipv6.bindv6only=0`) makes `[::]:8080` and `0.0.0.0:8080`
/// collide. The descriptor is returned still un-listened so TCP and UDP can share the setup.
fn bind_v6_any(port: u16, socket_type: libc::c_int) -> std::io::Result<libc::c_int> {
    let fd = unsafe { libc::socket(libc::AF_INET6, socket_type | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }

    let one: libc::c_int = 1;
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            (&raw const one).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }

    let mut addr: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
    addr.sin6_family = libc::AF_INET6 as libc::sa_family_t;
    addr.sin6_port = port.to_be();
    addr.sin6_addr = unsafe { libc::in6addr_any };
    let rc = unsafe {
        libc::bind(
            fd,
            (&raw const addr).cast(),
            std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }
    Ok(fd)
}

/// Binds an IPv6 wildcard TCP listener on `port` (dual-stack with a separate IPv4 listener).
pub fn bind_tcp_v6_any(port: u16) -> std::io::Result<std::net::TcpListener> {
    use std::os::fd::FromRawFd;

    let fd = bind_v6_any(port, libc::SOCK_STREAM)?;
    if unsafe { libc::listen(fd, 1024) } < 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }
    Ok(unsafe { std::net::TcpListener::from_raw_fd(fd) })
}

/// Binds an IPv6 wildcard UDP socket on `port` (dual-stack with a separate IPv4 socket).
pub fn bind_udp_v6_any(port: u16) -> std::io::Result<std::net::UdpSocket> {
    use std::os::fd::FromRawFd;

    let fd = bind_v6_any(port, libc::SOCK_DGRAM)?;
    Ok(unsafe { std::net::UdpSocket::from_raw_fd(fd) })
}
