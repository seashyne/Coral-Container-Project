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
