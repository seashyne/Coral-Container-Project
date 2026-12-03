//! `docker` / `podman` CLI compatibility shim.
//!
//! When the `coral` binary is invoked through a `docker` or `podman` symlink it translates the
//! familiar subcommand/flags into the equivalent `coral` invocation, so existing scripts and
//! muscle memory keep working. Flags that have no Coral equivalent are dropped explicitly
//! instead of being forwarded and rejected by clap.

use anyhow::{Result, bail};

const SUPPORTED: &[&str] = &[
    "run", "build", "ps", "images", "pull", "push", "rmi", "rm", "start", "stop", "restart",
    "logs", "exec", "inspect", "cp", "commit", "pause", "unpause", "rename", "tag", "save",
    "load", "login", "logout", "compose", "volume", "network", "version", "info",
];

/// Returns the shim name when the executable was invoked as `docker` or `podman`.
pub fn invoked_as_container_cli(program: &str) -> Option<&'static str> {
    let stem = std::path::Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())?
        .to_ascii_lowercase();
    match stem.as_str() {
        "docker" => Some("docker"),
        "podman" => Some("podman"),
        _ => None,
    }
}

/// Translates `docker`/`podman` arguments into a full `coral` argv (program name first).
pub fn translate(program: &str, args: &[String]) -> Result<Vec<String>> {
    let mut coral = vec!["coral".to_string()];
    let mut rest = args;

    // Global flags Docker accepts before the subcommand.
    while let Some(first) = rest.first() {
        match first.as_str() {
            "--context" | "-c" | "--host" | "-H" | "--config" | "--log-level" | "-l" => {
                rest = rest.get(2..).unwrap_or(&[]);
            }
            "--debug" | "-D" | "--tls" | "--tlsverify" => rest = &rest[1..],
            _ => break,
        }
    }

    let Some(sub) = rest.first() else {
        bail!("{program}: missing command\nSupported: {}", SUPPORTED.join(", "));
    };
    let tail = &rest[1..];

    match sub.as_str() {
        // `docker container ls` / `docker image ls` / `docker volume ls` style namespacing.
        "container" | "image" => {
            let Some(inner) = tail.first() else {
                bail!("{program} {sub}: missing subcommand");
            };
            let mapped = match (sub.as_str(), inner.as_str()) {
                ("container", "ls" | "list") => "ps",
                ("container", other) => other,
                ("image", "ls" | "list") => "images",
                ("image", other) => other,
                _ => unreachable!(),
            };
            coral.push(mapped.to_string());
            coral.extend(filter(mapped, &tail[1..]));
            Ok(coral)
        }
        "compose" | "volume" | "network" => {
            coral.push(sub.clone());
            coral.extend(tail.iter().cloned());
            Ok(coral)
        }
        "ps" | "images" => {
            coral.push(sub.clone());
            coral.extend(filter(sub, tail));
            Ok(coral)
        }
        "info" => {
            coral.push("version".into());
            Ok(coral)
        }
        other if SUPPORTED.contains(&other) => {
            coral.push(other.to_string());
            coral.extend(filter(other, tail));
            Ok(coral)
        }
        other => bail!(
            "{program}: unsupported command '{other}'\nSupported: {}",
            SUPPORTED.join(", ")
        ),
    }
}

/// Drops flags Coral does not implement (with their value, when they take one).
fn filter(command: &str, args: &[String]) -> Vec<String> {
    let with_value: &[&str] = match command {
        "run" => &[
            "--rm",
            "--label",
            "-l",
            "--init",
            "--platform",
            "--cidfile",
            "--attach",
            "-a",
            "--detach-keys",
            "--ulimit",
            "--userland-proxy",
            "--ipc",
            "--pid",
            "--uts",
            "--cgroupns",
            "--stop-signal",
            "--stop-timeout",
            "--tmpfs",
            "--group-add",
        ],
        "build" => &[
            "--progress",
            "--load",
            "--rm",
            "--pull",
            "--iidfile",
            "--secret",
            "--ssh",
            "--label",
        ],
        "ps" => &["-a", "--all", "--format", "-q", "--quiet", "--filter", "-f", "--no-trunc", "-n", "--last"],
        "images" => &["--format", "-q", "--quiet", "-a", "--all", "--filter", "-f", "--no-trunc"],
        "logs" => &["--since", "--until", "-t", "--timestamps"],
        "exec" => &["-d", "--detach", "--detach-keys"],
        "stop" | "restart" => &["-t", "--time", "-s", "--signal"],
        "rm" => &["-f", "--force", "-v", "--volumes", "-l", "--link"],
        "rmi" => &["-f", "--force", "--no-prune"],
        _ => &[],
    };
    let flags_without_value = [
        "--rm", "--init", "--load", "--pull", "-a", "--all", "-q", "--quiet", "--no-trunc", "-f",
        "--force", "-v", "--volumes", "-l", "--link", "-d", "--detach", "-t", "--timestamps",
    ];

    let mut out = Vec::with_capacity(args.len());
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        let name = arg.split('=').next().unwrap_or(arg);
        if with_value.contains(&name) {
            if !arg.contains('=') && !flags_without_value.contains(&name) {
                skip_next = true;
            }
            continue;
        }
        out.push(arg.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tr(args: &[&str]) -> Vec<String> {
        translate("docker", &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn detects_shim_names() {
        assert_eq!(invoked_as_container_cli("/usr/bin/docker"), Some("docker"));
        assert_eq!(invoked_as_container_cli("podman"), Some("podman"));
        assert_eq!(invoked_as_container_cli("/home/u/.local/bin/coral"), None);
    }

    #[test]
    fn maps_core_commands() {
        assert_eq!(tr(&["ps", "-a"]), vec!["coral", "ps"]);
        assert_eq!(tr(&["images", "-q"]), vec!["coral", "images"]);
        assert_eq!(tr(&["container", "ls"]), vec!["coral", "ps"]);
        assert_eq!(tr(&["image", "ls"]), vec!["coral", "images"]);
        assert_eq!(tr(&["info"]), vec!["coral", "version"]);
    }

    #[test]
    fn forwards_run_flags_and_drops_unknown_ones() {
        let out = tr(&[
            "run", "-d", "--rm", "-p", "8080:80", "--name", "web", "-e", "A=1", "nginx",
        ]);
        assert_eq!(
            out,
            vec![
                "coral", "run", "-d", "-p", "8080:80", "--name", "web", "-e", "A=1", "nginx"
            ]
        );
    }

    #[test]
    fn forwards_build_and_compose() {
        assert_eq!(
            tr(&["build", "-t", "app:1", "--progress=plain", "-f", "Coralfile", "."]),
            vec!["coral", "build", "-t", "app:1", "-f", "Coralfile", "."]
        );
        assert_eq!(
            tr(&["compose", "-f", "coral-compose.yml", "up", "-d"]),
            vec!["coral", "compose", "-f", "coral-compose.yml", "up", "-d"]
        );
    }

    #[test]
    fn rejects_unsupported_commands() {
        let err = translate("docker", &["swarm".into()]).unwrap_err();
        assert!(err.to_string().contains("unsupported command 'swarm'"));
    }
}
