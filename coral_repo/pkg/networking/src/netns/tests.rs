//! Unit tests for port-mapping parsing and cross-namespace socket bridging.

use super::*;

#[test]
fn parses_port_mappings() {
    assert_eq!(
        PortMapping::parse("8080:80").unwrap(),
        PortMapping {
            bind_ip: "0.0.0.0".into(),
            host_port: 8080,
            container_port: 80,
            protocol: PortProtocol::Tcp,
        }
    );
    assert_eq!(
        PortMapping::parse("127.0.0.1:9000:3000/udp").unwrap(),
        PortMapping {
            bind_ip: "127.0.0.1".into(),
            host_port: 9000,
            container_port: 3000,
            protocol: PortProtocol::Udp,
        }
    );
    assert_eq!(
        PortMapping::parse("5353/UDP").unwrap(),
        PortMapping {
            bind_ip: "0.0.0.0".into(),
            host_port: 5353,
            container_port: 5353,
            protocol: PortProtocol::Udp,
        }
    );
    assert!(PortMapping::parse("80:80/sctp").is_err());
    assert!(PortMapping::parse("bad").is_err());
    // `0:80` is valid now (ephemeral host port); see `accepts_ephemeral_host_ports`.
}

#[test]
fn expands_port_ranges_like_docker() {
    let list = PortMapping::parse_many("7777-7779:7777-7779/udp").unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(
        (list[0].host_port, list[0].container_port),
        (7777, 7777)
    );
    assert_eq!(
        (list[2].host_port, list[2].container_port),
        (7779, 7779)
    );
    assert!(list.iter().all(|m| m.protocol == PortProtocol::Udp));

    // Bind IP applies to every port in the range.
    let list = PortMapping::parse_many("127.0.0.1:8000-8001:9000-9001").unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|m| m.bind_ip == "127.0.0.1"));
    assert_eq!((list[1].host_port, list[1].container_port), (8001, 9001));
}

#[test]
fn rejects_mismatched_or_inverted_port_ranges() {
    // Docker requires equal-length ranges.
    assert!(PortMapping::parse_many("8000-8010:80").is_err());
    assert!(PortMapping::parse_many("8000:80-82").is_err());
    assert!(PortMapping::parse_many("8010-8000:8010-8000").is_err());
    // `parse` refuses ranges so single-mapping callers stay honest.
    assert!(PortMapping::parse("8000-8001:8000-8001").is_err());
}

#[test]
fn accepts_ephemeral_host_ports() {
    let pm = PortMapping::parse("0:80").unwrap();
    assert_eq!(pm.host_port, 0);
    assert_eq!(pm.container_port, 80);
    assert!(pm.is_ephemeral());

    // A zero *container* port is never valid, and neither is a range starting at zero.
    assert!(PortMapping::parse("8080:0").is_err());
    assert!(PortMapping::parse("0:0").is_err());
    assert!(PortMapping::parse("0-10:80-90").is_err());
}

#[test]
fn rejects_the_same_host_port_twice() {
    // Docker fails the whole `run`, so this must be an error rather than "last one wins".
    let err = PortMapping::resolve_specs(["8080:80", "8080:81"]).unwrap_err();
    match err {
        NetError::DuplicatePort(msg) => assert_eq!(
            msg,
            "host port 0.0.0.0:8080/tcp is published more than once"
        ),
        other => panic!("expected DuplicatePort, got {other:?}"),
    }

    // A repeat of the *same* spec is a duplicate too, not a no-op.
    assert!(matches!(
        PortMapping::resolve_specs(["8080:80", "8080:80"]),
        Err(NetError::DuplicatePort(_))
    ));
}

#[test]
fn rejects_duplicates_created_by_range_expansion() {
    // Neither spec is duplicated on its own; the collision only appears once the range expands.
    assert!(matches!(
        PortMapping::resolve_specs(["8000-8001:80-81", "8001:8080"]),
        Err(NetError::DuplicatePort(_))
    ));
    assert!(matches!(
        PortMapping::resolve_specs(["7000-7002:70-72", "7001:90"]),
        Err(NetError::DuplicatePort(_))
    ));
}

#[test]
fn allows_the_same_port_number_on_different_sockets() {
    // Distinct protocols and distinct bind addresses are distinct sockets, as in Docker.
    let tcp_udp = PortMapping::resolve_specs(["8080:80", "8080:80/udp"]).unwrap();
    assert_eq!(tcp_udp.len(), 2);
    assert_ne!(tcp_udp[0].protocol, tcp_udp[1].protocol);

    let two_ips = PortMapping::resolve_specs(["127.0.0.1:8080:80", "127.0.0.2:8080:80"]).unwrap();
    assert_eq!(two_ips.len(), 2);
    assert_ne!(two_ips[0].bind_ip, two_ips[1].bind_ip);
}

#[test]
fn allows_repeated_ephemeral_host_ports() {
    // Each `:0` is handed a different free port by the kernel, so it can never collide.
    let list = PortMapping::resolve_specs(["0:80", "0:81"]).unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(PortMapping::is_ephemeral));
}

#[test]
fn resolves_specs_in_request_order() {
    let list = PortMapping::resolve_specs(["9000-9001:80-81", "7000:70/udp"]).unwrap();
    let seen: Vec<(u16, u16, PortProtocol)> = list
        .iter()
        .map(|m| (m.host_port, m.container_port, m.protocol))
        .collect();
    assert_eq!(
        seen,
        vec![
            (9000, 80, PortProtocol::Tcp),
            (9001, 81, PortProtocol::Tcp),
            (7000, 70, PortProtocol::Udp),
        ]
    );

    // Parse errors still surface from the shared entry point.
    assert!(matches!(
        PortMapping::resolve_specs(["8080:80", "nope"]),
        Err(NetError::Validation(_))
    ));
}

#[test]
fn serializes_resolved_mappings_back_to_specs() {
    let pm = PortMapping {
        bind_ip: "0.0.0.0".into(),
        host_port: 49153,
        container_port: 80,
        protocol: PortProtocol::Tcp,
    };
    assert_eq!(pm.to_spec(), "49153:80");
    assert_eq!(PortMapping::parse(&pm.to_spec()).unwrap(), pm);

    let bound = PortMapping {
        bind_ip: "127.0.0.1".into(),
        ..pm.clone()
    };
    assert_eq!(bound.to_spec(), "127.0.0.1:49153:80");
    assert_eq!(PortMapping::parse(&bound.to_spec()).unwrap(), bound);

    let udp = PortMapping {
        protocol: PortProtocol::Udp,
        ..pm
    };
    assert_eq!(udp.to_spec(), "49153:80/udp");
    assert_eq!(PortMapping::parse(&udp.to_spec()).unwrap(), udp);
}

#[test]
fn ipv6_companion_shares_a_port_with_the_ipv4_listener() {
    // V6ONLY must be set, otherwise this second bind fails with EADDRINUSE on Linux defaults.
    let v4 = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = v4.local_addr().unwrap().port();
    let v6 = bind_tcp_v6_any(port).expect("IPv6 wildcard listener should bind the same port");
    assert_eq!(v6.local_addr().unwrap().port(), port);
    assert!(v6.local_addr().unwrap().is_ipv6());

    let udp_v4 = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    let udp_port = udp_v4.local_addr().unwrap().port();
    let udp_v6 =
        bind_udp_v6_any(udp_port).expect("IPv6 wildcard socket should bind the same port");
    assert_eq!(udp_v6.local_addr().unwrap().port(), udp_port);
}

#[test]
fn renders_docker_style_port_strings() {
    let pm = PortMapping::parse("8080:80").unwrap();
    assert_eq!(pm.to_string(), "0.0.0.0:8080->80/tcp");
    let pm = PortMapping::parse("127.0.0.1:5353:53/udp").unwrap();
    assert_eq!(pm.to_string(), "127.0.0.1:5353->53/udp");
}

#[test]
fn connect_container_udp_bridges_into_isolated_user_and_net_namespace() {
    use std::net::UdpSocket;

    let mut ready_pipe = [-1i32; 2];
    assert_eq!(unsafe { libc::pipe(ready_pipe.as_mut_ptr()) }, 0);

    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        unsafe {
            libc::close(ready_pipe[0]);
            if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) != 0 {
                libc::_exit(1);
            }
        }
        if bring_loopback_up().is_err() {
            unsafe { libc::_exit(2) };
        }
        let Ok(server) = UdpSocket::bind("127.0.0.1:9090") else {
            unsafe { libc::_exit(3) };
        };
        unsafe {
            let _ = libc::write(ready_pipe[1], b"R".as_ptr().cast(), 1);
            libc::close(ready_pipe[1]);
        }
        let mut buf = [0u8; 32];
        if let Ok((n, peer)) = server.recv_from(&mut buf)
            && &buf[..n] == b"UDP-PING"
        {
            let _ = server.send_to(b"UDP-PONG-NETNS", peer);
        }
        unsafe { libc::_exit(0) };
    }

    unsafe {
        libc::close(ready_pipe[1]);
    }
    let mut sig = [0u8; 1];
    let n = unsafe { libc::read(ready_pipe[0], sig.as_mut_ptr().cast(), 1) };
    unsafe {
        libc::close(ready_pipe[0]);
    }
    assert_eq!(n, 1);
    assert_eq!(sig[0], b'R');

    let udp = connect_container_udp(Some(pid), 9090).expect("connect UDP into netns");
    udp.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    udp.send(b"UDP-PING").unwrap();
    let mut reply = [0u8; 64];
    let rn = udp.recv(&mut reply).unwrap();
    assert_eq!(&reply[..rn], b"UDP-PONG-NETNS");

    let mut status = 0;
    unsafe {
        let _ = libc::waitpid(pid, &raw mut status, 0);
    }
}

#[test]
fn connect_container_port_bridges_into_isolated_user_and_net_namespace() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let mut ready_pipe = [-1i32; 2];
    assert_eq!(unsafe { libc::pipe(ready_pipe.as_mut_ptr()) }, 0);

    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        unsafe {
            libc::close(ready_pipe[0]);
            if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) != 0 {
                libc::_exit(1);
            }
        }
        if bring_loopback_up().is_err() {
            unsafe { libc::_exit(2) };
        }
        let Ok(listener) = TcpListener::bind("127.0.0.1:8080") else {
            unsafe { libc::_exit(3) };
        };
        unsafe {
            let _ = libc::write(ready_pipe[1], b"R".as_ptr().cast(), 1);
            libc::close(ready_pipe[1]);
        }
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4];
            let _ = stream.read_exact(&mut buf);
            if &buf == b"PING" {
                let _ = stream.write_all(b"PONG-FROM-NETNS");
            }
        }
        unsafe { libc::_exit(0) };
    }

    unsafe {
        libc::close(ready_pipe[1]);
    }
    let mut sig = [0u8; 1];
    let n = unsafe { libc::read(ready_pipe[0], sig.as_mut_ptr().cast(), 1) };
    unsafe {
        libc::close(ready_pipe[0]);
    }
    assert_eq!(n, 1);
    assert_eq!(sig[0], b'R');

    let mut stream = connect_container_port(Some(pid), 8080).expect("connect into netns");
    stream.write_all(b"PING").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert_eq!(reply, "PONG-FROM-NETNS");

    let mut status = 0;
    unsafe {
        let _ = libc::waitpid(pid, &raw mut status, 0);
    }
}
