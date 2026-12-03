//! Unit tests for the daemonless Compose helpers.

use super::*;
use coral_daemon::compose::ComposeService;

fn service(name: &str) -> ComposeService {
    ComposeService {
        name: name.into(),
        image: Some("alpine:3.20".into()),
        ..ComposeService::default()
    }
}

#[test]
fn replica_one_keeps_the_plain_service_name() {
    assert_eq!(container_id("demo", "web", 1), "demo-web");
    assert_eq!(container_id("demo", "web", 2), "demo-web-2");
    assert_eq!(container_id("demo", "web", 12), "demo-web-12");
}

#[test]
fn config_hash_is_stable_and_tracks_the_creation_arguments() {
    let base = service("web");
    let hash = config_hash("demo", &base, "alpine:3.20");
    assert_eq!(hash, config_hash("demo", &base, "alpine:3.20"));

    // Any argument that shapes the container changes the fingerprint.
    let mut with_env = base.clone();
    with_env.envs.push("A=1".into());
    assert_ne!(hash, config_hash("demo", &with_env, "alpine:3.20"));

    let mut with_cmd = base.clone();
    with_cmd.command.push("sleep".into());
    assert_ne!(hash, config_hash("demo", &with_cmd, "alpine:3.20"));

    assert_ne!(hash, config_hash("demo", &base, "alpine:3.21"));
    assert_ne!(hash, config_hash("other", &base, "alpine:3.20"));
}

#[test]
fn config_hash_ignores_the_replica_count_so_scaling_keeps_existing_replicas() {
    let mut svc = service("web");
    let single = config_hash("demo", &svc, "alpine:3.20");
    svc.replicas = 3;
    assert_eq!(single, config_hash("demo", &svc, "alpine:3.20"));
}

#[test]
fn service_aliases_always_include_the_service_name() {
    let mut svc = service("web");
    svc.network_aliases = vec!["frontend".into()];
    assert_eq!(service_aliases(&svc), vec!["frontend", "web"]);
    // No duplicate when the file already lists the service name.
    svc.network_aliases = vec!["web".into()];
    assert_eq!(service_aliases(&svc), vec!["web"]);
}

#[test]
fn mesh_extra_hosts_drops_sibling_loopback_shortcuts_on_a_real_network() {
    let mut svc = service("web");
    svc.extra_hosts = vec![
        "db:127.0.0.1".into(),
        "redis:127.0.0.1".into(),
        "metrics:10.0.0.9".into(),
    ];
    let siblings = vec!["db".to_string(), "redis".to_string(), "web".to_string()];

    let filtered = mesh_extra_hosts(&svc, "demolab", &siblings);
    assert_eq!(filtered, vec!["metrics:10.0.0.9".to_string()]);

    // Host networking keeps them: every service shares localhost there.
    assert_eq!(mesh_extra_hosts(&svc, "host", &siblings), svc.extra_hosts);
}

#[test]
fn project_record_round_trips_through_disk() {
    let root = std::env::temp_dir().join(format!("coral-compose-test-{}", std::process::id()));
    // SAFETY: tests in this module run in one process and only this test touches the variable.
    unsafe { std::env::set_var("CORAL_STATE_ROOT", &root) };

    let record = ProjectRecord {
        project: "demo".into(),
        file: Some("/tmp/coral-compose.yml".into()),
        services: [(
            "web".to_string(),
            vec![ServiceContainer {
                id: "demo-web".into(),
                config_hash: "abc".into(),
            }],
        )]
        .into_iter()
        .collect(),
        volumes: vec!["demo-data".into()],
    };
    save_project(&record).unwrap();
    assert_eq!(load_project("demo").as_ref(), Some(&record));
    assert_eq!(record.container_count(), 1);

    delete_project("demo").unwrap();
    assert!(load_project("demo").is_none());

    // SAFETY: see above.
    unsafe { std::env::remove_var("CORAL_STATE_ROOT") };
    let _ = std::fs::remove_dir_all(&root);
}
