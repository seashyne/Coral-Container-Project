use super::*;
use std::os::unix::fs::PermissionsExt;
use tempfile::tempdir;

fn write_helper(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn config_from(path: &Path) -> DockerConfig {
    load_config(Some(path))
}

#[test]
fn resolves_helpers_config_and_static_stores_in_order() {
    let tmp = tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let cfg = tmp.path().join("docker");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    write_helper(
        &bin,
        "docker-credential-ecr",
        r#"read -r server
echo "{\"ServerURL\":\"$server\",\"Username\":\"AWS\",\"Secret\":\"ecr-token\"}""#,
    );
    write_helper(
        &bin,
        "docker-credential-store",
        r#"read -r server
echo "{\"ServerURL\":\"$server\",\"Username\":\"store-user\",\"Secret\":\"store-pass\"}""#,
    );

    let config_path = cfg.join("config.json");
    std::fs::write(
        &config_path,
        r#"{
          "credsStore": "store",
          "credHelpers": { "public.ecr.aws": "ecr" },
          "auths": {
            "registry.example.com": { "auth": "ZG9ja2VyOnBhc3M=" }
          }
        }"#,
    )
    .unwrap();

    let coral_cfg = tmp.path().join("coral-auth.json");
    super::super::auth::login_registry_at(&coral_cfg, "public.ecr.aws", "coral", "static").unwrap();
    let podman = DockerConfig::default();

    // Per-registry helper wins over everything else.
    assert_eq!(
        resolve_with(
            &config_from(&config_path),
            &coral_cfg,
            &podman,
            "public.ecr.aws",
            Some(&bin)
        ),
        Some(("AWS".into(), "ecr-token".into()))
    );
    // Fallback store handles every other registry.
    assert_eq!(
        resolve_with(
            &config_from(&config_path),
            &coral_cfg,
            &podman,
            "ghcr.io",
            Some(&bin)
        ),
        Some(("store-user".into(), "store-pass".into()))
    );

    // Without helpers, Coral's own login wins, then the Docker auths entry.
    std::fs::write(&config_path, r#"{"auths":{}}"#).unwrap();
    assert_eq!(
        resolve_with(
            &config_from(&config_path),
            &coral_cfg,
            &podman,
            "public.ecr.aws",
            Some(&bin)
        ),
        Some(("coral".into(), "static".into()))
    );
    std::fs::write(
        &config_path,
        r#"{"auths":{"registry.example.com":{"auth":"ZG9ja2VyOnBhc3M="}}}"#,
    )
    .unwrap();
    assert_eq!(
        resolve_with(
            &config_from(&config_path),
            &coral_cfg,
            &podman,
            "registry.example.com",
            Some(&bin)
        ),
        Some(("docker".into(), "pass".into()))
    );

    // Podman's auth file is the last resort.
    let podman_path = tmp.path().join("podman-auth.json");
    std::fs::write(
        &podman_path,
        r#"{"auths":{"quay.io":{"auth":"cG9kbWFuOnNlY3JldA=="}}}"#,
    )
    .unwrap();
    assert_eq!(
        resolve_with(
            &config_from(&config_path),
            &coral_cfg,
            &config_from(&podman_path),
            "quay.io",
            Some(&bin)
        ),
        Some(("podman".into(), "secret".into()))
    );

    // A helper that is configured but not installed falls back instead of failing.
    std::fs::write(
        &config_path,
        r#"{"credHelpers":{"ghcr.io":"missing-helper"},"auths":{}}"#,
    )
    .unwrap();
    assert_eq!(
        resolve_with(
            &config_from(&config_path),
            &coral_cfg,
            &podman,
            "ghcr.io",
            Some(&bin)
        ),
        None
    );
}

#[test]
fn helper_gets_docker_hub_legacy_server_name() {
    let tmp = tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_helper(
        &bin,
        "docker-credential-hub",
        r#"read -r server
echo "{\"ServerURL\":\"$server\",\"Username\":\"hub\",\"Secret\":\"$server\"}""#,
    );
    let got = helper_get("hub", &helper_server("registry-1.docker.io"), Some(&bin))
        .unwrap()
        .unwrap();
    assert_eq!(got, ("hub".into(), DOCKER_HUB_SERVER.into()));
}

#[test]
fn identity_token_entries_map_to_token_username() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"auths":{"id.example.com":{"identitytoken":"id-tok"}}}"#,
    )
    .unwrap();
    assert_eq!(
        docker_config_auth(&config_from(&path), "id.example.com"),
        Some((TOKEN_USERNAME.to_string(), "id-tok".to_string()))
    );
}

#[test]
fn rejects_helper_names_that_escape_path_lookup() {
    let mut config = DockerConfig::default();
    config
        .cred_helpers
        .insert("evil.example.com".into(), "../../bin/sh".into());
    assert!(helper_name(&config, "evil.example.com").is_none());
    config.creds_store = Some("ok".into());
    assert_eq!(
        helper_name(&config, "evil.example.com"),
        Some("ok".to_string())
    );
}
