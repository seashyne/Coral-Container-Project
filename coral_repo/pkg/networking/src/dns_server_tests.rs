use super::*;

#[test]
fn embedded_dns_supports_round_robin_replicas_and_upstream_forwarding() {
    // 1. Mock upstream DNS server answering `external.test` -> 93.184.216.34
    let up_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let up_addr = up_sock.local_addr().unwrap();
    up_sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let up_thread = thread::spawn(move || {
        let mut buf = [0u8; 512];
        if let Ok((n, peer)) = up_sock.recv_from(&mut buf) {
            let mut map = HashMap::new();
            map.insert("external.test".to_string(), Ipv4Addr::new(93, 184, 216, 34));
            let lock = RwLock::new(map);
            if let Some(reply) = handle_dns_packet(&buf[..n], &lock) {
                let _ = up_sock.send_to(&reply, peer);
            }
        }
    });

    let srv = EmbeddedDnsServer::start("127.0.0.1:0".parse().unwrap()).unwrap();
    srv.set_upstream(Some(up_addr));
    srv.add_host_ip("web", Ipv4Addr::new(10, 89, 1, 2));
    srv.add_host_ip("web", Ipv4Addr::new(10, 89, 1, 3));

    // 2. Round-robin DNS across scaled replicas (`ANCOUNT == 2`, rotating first IP)
    let q1 = build_dns_query_packet(0x1111, "web.coral.local", 1);
    let r1 = srv.answer_query(&q1).unwrap();
    let r2 = srv.answer_query(&q1).unwrap();
    assert_eq!(u16::from_be_bytes([r1[6], r1[7]]), 2);
    assert_eq!(u16::from_be_bytes([r2[6], r2[7]]), 2);
    // Last 4 bytes of r1 vs r2 differ because order rotated
    assert_ne!(&r1[r1.len() - 4..], &r2[r2.len() - 4..]);

    // 3. Upstream forwarding for unknown external domain
    let q_ext = build_dns_query_packet(0x2222, "external.test", 1);
    let r_ext = srv.answer_query(&q_ext).unwrap();
    assert_eq!(r_ext[3] & 0x0F, 0);
    assert_eq!(&r_ext[r_ext.len() - 4..], &[93, 184, 216, 34]);
    let _ = up_thread.join();
}

#[test]
fn set_hosts_replaces_the_whole_registry_and_keeps_localhost() {
    let srv = EmbeddedDnsServer::start("127.0.0.1:0".parse().unwrap()).unwrap();
    srv.add_host_ip("gone", Ipv4Addr::new(10, 89, 1, 9));
    srv.add_host_ip("web", Ipv4Addr::new(10, 89, 1, 2));

    srv.set_hosts([
        (
            "web".to_string(),
            vec![Ipv4Addr::new(10, 89, 1, 2), Ipv4Addr::new(10, 89, 1, 3)],
        ),
        ("db".to_string(), vec![Ipv4Addr::new(10, 89, 1, 4)]),
        // Empty names/IPs are ignored instead of creating a dead record.
        (String::new(), vec![Ipv4Addr::new(10, 89, 1, 5)]),
        ("empty".to_string(), Vec::new()),
    ]);

    assert_eq!(srv.lookup("gone"), None, "stale members must disappear");
    assert_eq!(
        srv.lookup_all("web"),
        vec![Ipv4Addr::new(10, 89, 1, 2), Ipv4Addr::new(10, 89, 1, 3)]
    );
    assert_eq!(srv.lookup("db.coral.local"), Some(Ipv4Addr::new(10, 89, 1, 4)));
    assert_eq!(srv.lookup("empty"), None);
    assert_eq!(srv.lookup("localhost"), Some(Ipv4Addr::LOCALHOST));
}
