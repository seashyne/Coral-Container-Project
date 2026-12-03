//! Asynchronous Tokio TCP & UDP port forwarders for `HOST_PORT:CONTAINER_PORT[/tcp|/udp]`
//! mappings across both `--network host` and `--network bridge` (`CLONE_NEWNET`).

use coral_net::{PortMapping, PortProtocol};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tonic::Status;
use tracing::info;

type UdpPeerMap = Arc<Mutex<HashMap<SocketAddr, (Arc<UdpSocket>, JoinHandle<()>)>>>;

/// Forwarders started for one container, plus the mappings they actually bound.
pub(crate) struct PortForwarders {
    pub handles: Vec<JoinHandle<()>>,
    /// Every requested mapping in order, with `host_port` filled in for ephemeral (`:0`) specs.
    pub resolved: Vec<PortMapping>,
    /// Whether any spec asked for an ephemeral host port, i.e. whether `resolved` must be
    /// written back into the container's `coral.ports` annotation.
    pub had_ephemeral: bool,
}

struct AbortPeersOnDrop(UdpPeerMap);

impl Drop for AbortPeersOnDrop {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.try_lock() {
            for (_, (_, handle)) in guard.drain() {
                handle.abort();
            }
        }
    }
}

async fn resolve_bridge_pid(is_bridge_net: bool, runtime_root: &Path, cid: &str) -> Option<i32> {
    if !is_bridge_net {
        return None;
    }
    for _ in 0..50 {
        if let Some(pid) = coral_runtime::StateStore::new(runtime_root)
            .load(cid)
            .ok()
            .and_then(|st| st.pid)
        {
            return Some(pid);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    None
}

#[allow(clippy::result_large_err)]
pub(crate) async fn spawn_port_forwarders(
    container_id: &str,
    raw_ports: &str,
    is_bridge_net: bool,
    runtime_root: &Path,
) -> Result<PortForwarders, Status> {
    let specs: Vec<&str> = raw_ports
        .split(['\n', ','])
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .collect();
    let mappings = PortMapping::resolve_specs(specs).map_err(|err| match err {
        // A conflict is a 409-style answer, not a malformed request.
        coral_net::NetError::DuplicatePort(msg) => Status::already_exists(msg),
        other => Status::invalid_argument(format!("invalid port mapping: {other}")),
    })?;
    let had_ephemeral = mappings.iter().any(PortMapping::is_ephemeral);
    let mut handles = Vec::new();
    let mut resolved = Vec::with_capacity(mappings.len());
    for pm in mappings {
        if !is_bridge_net && pm.host_port == pm.container_port && pm.bind_ip == "0.0.0.0" {
            resolved.push(pm);
            continue;
        }
        let listen_addr = format!("{}:{}", pm.bind_ip, pm.host_port);
        let rt_root = runtime_root.to_path_buf();
        let cid_for_port = container_id.to_string();

        match pm.protocol {
            PortProtocol::Tcp => {
                let listener = TcpListener::bind(&listen_addr).await.map_err(|e| {
                    Status::failed_precondition(format!("bind port forwarder {listen_addr}: {e}"))
                })?;
                let mut bound = pm;
                bound.host_port = listener
                    .local_addr()
                    .map_err(|e| Status::internal(format!("resolve bound port: {e}")))?
                    .port();
                info!(
                    container_id = %container_id,
                    from = %format!("{}:{}", bound.bind_ip, bound.host_port),
                    container_port = bound.container_port,
                    proto = "tcp",
                    bridge = is_bridge_net,
                    "forwarding container port"
                );
                handles.push(spawn_tcp_forwarder(
                    listener,
                    bound.container_port,
                    is_bridge_net,
                    rt_root.clone(),
                    cid_for_port.clone(),
                ));
                if let Some(v6) = tcp_v6_companion(&bound) {
                    handles.push(spawn_tcp_forwarder(
                        v6,
                        bound.container_port,
                        is_bridge_net,
                        rt_root,
                        cid_for_port,
                    ));
                }
                resolved.push(bound);
            }
            PortProtocol::Udp => {
                let host_sock = UdpSocket::bind(&listen_addr).await.map_err(|e| {
                    Status::failed_precondition(format!(
                        "bind UDP port forwarder {listen_addr}: {e}"
                    ))
                })?;
                let mut bound = pm;
                bound.host_port = host_sock
                    .local_addr()
                    .map_err(|e| Status::internal(format!("resolve bound port: {e}")))?
                    .port();
                info!(
                    container_id = %container_id,
                    from = %format!("{}:{}", bound.bind_ip, bound.host_port),
                    container_port = bound.container_port,
                    proto = "udp",
                    bridge = is_bridge_net,
                    "forwarding container port"
                );
                handles.push(spawn_udp_forwarder(
                    Arc::new(host_sock),
                    bound.container_port,
                    is_bridge_net,
                    rt_root.clone(),
                    cid_for_port.clone(),
                ));
                if let Some(v6) = udp_v6_companion(&bound) {
                    handles.push(spawn_udp_forwarder(
                        Arc::new(v6),
                        bound.container_port,
                        is_bridge_net,
                        rt_root,
                        cid_for_port,
                    ));
                }
                resolved.push(bound);
            }
        }
    }
    Ok(PortForwarders {
        handles,
        resolved,
        had_ephemeral,
    })
}

/// IPv6 companion listener for a wildcard publish.
///
/// Best-effort: hosts with IPv6 disabled must still publish over IPv4, so failures are logged.
fn tcp_v6_companion(bound: &PortMapping) -> Option<TcpListener> {
    if bound.bind_ip != "0.0.0.0" {
        return None;
    }
    let bound_res = coral_net::bind_tcp_v6_any(bound.host_port).and_then(|listener| {
        listener.set_nonblocking(true)?;
        TcpListener::from_std(listener)
    });
    match bound_res {
        Ok(listener) => Some(listener),
        Err(err) => {
            tracing::warn!(
                port = bound.host_port,
                "IPv6 listener unavailable, publishing over IPv4 only: {err}"
            );
            None
        }
    }
}

fn udp_v6_companion(bound: &PortMapping) -> Option<UdpSocket> {
    if bound.bind_ip != "0.0.0.0" {
        return None;
    }
    let bound_res = coral_net::bind_udp_v6_any(bound.host_port).and_then(|sock| {
        sock.set_nonblocking(true)?;
        UdpSocket::from_std(sock)
    });
    match bound_res {
        Ok(sock) => Some(sock),
        Err(err) => {
            tracing::warn!(
                port = bound.host_port,
                "IPv6 listener unavailable, publishing over IPv4 only: {err}"
            );
            None
        }
    }
}

fn spawn_tcp_forwarder(
    listener: TcpListener,
    container_port: u16,
    is_bridge_net: bool,
    rt_root: PathBuf,
    cid_for_port: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((mut inbound, _)) = listener.accept().await {
            let rt_root_inner = rt_root.clone();
            let cid_inner = cid_for_port.clone();
            tokio::spawn(async move {
                let mut outbound_opt = None;
                for _ in 0..50 {
                    let target_pid =
                        resolve_bridge_pid(is_bridge_net, &rt_root_inner, &cid_inner).await;
                    if is_bridge_net && target_pid.is_none() {
                        break;
                    }

                    let connect_res = tokio::task::spawn_blocking(move || {
                        coral_net::connect_container_port(target_pid, container_port)
                    })
                    .await;

                    match connect_res {
                        Ok(Ok(std_stream)) => {
                            if std_stream.set_nonblocking(true).is_ok()
                                && let Ok(tk_stream) = TcpStream::from_std(std_stream)
                            {
                                outbound_opt = Some(tk_stream);
                            }
                            break;
                        }
                        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                        _ => break,
                    }
                }
                if let Some(mut outbound) = outbound_opt {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    })
}

fn spawn_udp_forwarder(
    host_sock: Arc<UdpSocket>,
    container_port: u16,
    is_bridge_net: bool,
    rt_root: PathBuf,
    cid_for_port: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let peers: UdpPeerMap = Arc::new(Mutex::new(HashMap::new()));
        let _drop_guard = AbortPeersOnDrop(Arc::clone(&peers));
        let mut buf = vec![0u8; 65_536];

        while let Ok((n, peer_addr)) = host_sock.recv_from(&mut buf).await {
            let existing = {
                let guard = peers.lock().await;
                guard.get(&peer_addr).map(|(s, _)| Arc::clone(s))
            };

            let ctr_sock = if let Some(s) = existing {
                s
            } else {
                let target_pid = resolve_bridge_pid(is_bridge_net, &rt_root, &cid_for_port).await;
                if is_bridge_net && target_pid.is_none() {
                    continue;
                }
                let Ok(Ok(std_udp)) = tokio::task::spawn_blocking(move || {
                    coral_net::connect_container_udp(target_pid, container_port)
                })
                .await
                else {
                    continue;
                };
                if std_udp.set_nonblocking(true).is_err() {
                    continue;
                }
                let Ok(tk_udp) = UdpSocket::from_std(std_udp) else {
                    continue;
                };
                let ctr_arc = Arc::new(tk_udp);

                let ctr_for_rx = Arc::clone(&ctr_arc);
                let host_for_rx = Arc::clone(&host_sock);
                let peers_for_rx = Arc::clone(&peers);
                let rx_task = tokio::spawn(async move {
                    let mut rbuf = vec![0u8; 65_536];
                    while let Ok(Ok(rn)) = tokio::time::timeout(
                        std::time::Duration::from_secs(60),
                        ctr_for_rx.recv(&mut rbuf),
                    )
                    .await
                    {
                        if host_for_rx.send_to(&rbuf[..rn], peer_addr).await.is_err() {
                            break;
                        }
                    }
                    let mut guard = peers_for_rx.lock().await;
                    if let Some((cur, _)) = guard.get(&peer_addr)
                        && Arc::ptr_eq(cur, &ctr_for_rx)
                    {
                        guard.remove(&peer_addr);
                    }
                });

                let mut guard = peers.lock().await;
                if let Some((_prev, prev_handle)) =
                    guard.insert(peer_addr, (Arc::clone(&ctr_arc), rx_task))
                {
                    prev_handle.abort();
                }
                ctr_arc
            };

            if ctr_sock.send(&buf[..n]).await.is_err() {
                let mut guard = peers.lock().await;
                if let Some((_, handle)) = guard.remove(&peer_addr) {
                    handle.abort();
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every rejection happens before the first bind, so these run without extra privileges.
    #[tokio::test]
    async fn rejects_duplicate_and_malformed_specs_before_binding() {
        let err = spawn_port_forwarders("c1", "8080:80,8080:81", false, Path::new("/tmp"))
            .await
            .err()
            .expect("a host port published twice must fail");
        assert_eq!(err.code(), tonic::Code::AlreadyExists);
        assert_eq!(
            err.message(),
            "host port 0.0.0.0:8080/tcp is published more than once"
        );

        // The same collision can come out of a range expansion, and newlines are separators too.
        let err =
            spawn_port_forwarders("c1", "9000-9001:80-81\n9001:8080", false, Path::new("/tmp"))
                .await
                .err()
                .expect("an overlapping range must fail");
        assert_eq!(err.code(), tonic::Code::AlreadyExists);

        let err = spawn_port_forwarders("c1", "8080:80,bogus", false, Path::new("/tmp"))
            .await
            .err()
            .expect("a malformed spec must fail");
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }
}
