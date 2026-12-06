use super::*;
use std::os::unix::fs::MetadataExt;

fn member(id: &str, ip: &str, bundle: &Path) -> BrokerMember {
    BrokerMember {
        id: id.into(),
        name: id.into(),
        ip: ip.into(),
        aliases: vec![],
        bundle: bundle.to_path_buf(),
    }
}

#[test]
fn rewrites_hosts_mesh_for_every_member() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("coral-hosts"), "127.0.0.1\tlocalhost a\n").unwrap();
    std::fs::write(b.join("coral-hosts"), "127.0.0.1\tlocalhost b\n").unwrap();

    let mut members = BTreeMap::new();
    members.insert("a".to_string(), (member("a", "10.89.1.2", &a), 1));
    members.insert("b".to_string(), (member("b", "10.89.1.3", &b), 2));
    rewrite_hosts(&members).unwrap();

    let hosts_a = std::fs::read_to_string(a.join("coral-hosts")).unwrap();
    assert!(hosts_a.contains("10.89.1.2\ta"));
    assert!(hosts_a.contains("10.89.1.3\tb"));
    assert!(hosts_a.contains("127.0.0.1\tlocalhost a"));
    // Idempotent: rewriting must not duplicate the mesh block.
    rewrite_hosts(&members).unwrap();
    let again = std::fs::read_to_string(a.join("coral-hosts")).unwrap();
    assert_eq!(again.matches("# coral-mesh").count(), 1);
}

#[test]
fn rewrite_keeps_the_inode_so_a_live_bind_mount_sees_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("c");
    std::fs::create_dir_all(&dir).unwrap();
    let hosts = dir.join("coral-hosts");
    std::fs::write(&hosts, "127.0.0.1\tlocalhost c\n").unwrap();
    let before = std::fs::metadata(&hosts).unwrap().ino();

    let mut members = BTreeMap::new();
    members.insert("c".to_string(), (member("c", "10.89.1.4", &dir), 3));
    rewrite_hosts(&members).unwrap();

    let after = std::fs::metadata(&hosts).unwrap().ino();
    assert_eq!(before, after, "hosts rewrite must truncate in place");
    assert!(
        std::fs::read_to_string(&hosts)
            .unwrap()
            .contains("10.89.1.4\tc")
    );
}

#[test]
fn detaching_a_member_drops_it_from_the_mesh() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("coral-hosts"), "127.0.0.1\tlocalhost a\n").unwrap();
    std::fs::write(b.join("coral-hosts"), "127.0.0.1\tlocalhost b\n").unwrap();

    let mut members = BTreeMap::new();
    members.insert("a".to_string(), (member("a", "10.89.1.2", &a), 1));
    members.insert("b".to_string(), (member("b", "10.89.1.3", &b), 2));
    rewrite_hosts(&members).unwrap();
    members.remove("b");
    rewrite_hosts(&members).unwrap();

    let hosts_a = std::fs::read_to_string(a.join("coral-hosts")).unwrap();
    assert!(hosts_a.contains("10.89.1.2\ta"));
    assert!(!hosts_a.contains("10.89.1.3"));
    // A detached member's file is left untouched (it is gone, not rewritten).
    assert!(
        std::fs::read_to_string(b.join("coral-hosts"))
            .unwrap()
            .contains("10.89.1.3")
    );
}

#[test]
fn sync_dns_publishes_names_aliases_ids_and_replica_ips() {
    let tmp = tempfile::tempdir().unwrap();
    let dns = coral_net::EmbeddedDnsServer::start("127.0.0.1:0".parse().unwrap()).unwrap();
    let mut members = BTreeMap::new();
    let mut web1 = member("web-1", "10.89.1.2", tmp.path());
    web1.name = "web".into();
    web1.aliases = vec!["frontend".into()];
    let mut web2 = member("web-2", "10.89.1.3", tmp.path());
    web2.name = "web".into();
    web2.aliases = vec!["frontend".into()];
    members.insert("web-1".into(), (web1, 1));
    members.insert("web-2".into(), (web2, 2));
    members.insert(
        "db".into(),
        (member("db", "10.89.1.4", tmp.path()), 3),
    );

    sync_dns(&dns, &members);
    assert_eq!(
        dns.lookup_all("web"),
        vec![
            "10.89.1.2".parse::<Ipv4Addr>().unwrap(),
            "10.89.1.3".parse::<Ipv4Addr>().unwrap()
        ]
    );
    assert_eq!(dns.lookup("frontend"), Some("10.89.1.2".parse().unwrap()));
    assert_eq!(dns.lookup("web-2.coral.local"), Some("10.89.1.3".parse().unwrap()));
    assert_eq!(dns.lookup("db"), Some("10.89.1.4".parse().unwrap()));

    // A member leaving must disappear instead of lingering until the broker exits.
    members.remove("db");
    sync_dns(&dns, &members);
    assert_eq!(dns.lookup("db"), None);
    assert_eq!(dns.lookup("localhost"), Some(Ipv4Addr::LOCALHOST));
}
