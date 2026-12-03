//! Rendering of systemd user units for existing containers (`coral generate systemd`),
//! matching the Podman `generate systemd --new` behaviour: the unit recreates the
//! container on start and removes it on stop, so systemd owns the lifecycle.

/// The subset of container configuration a generated unit needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerView {
    pub name: String,
    pub image: String,
    pub command: Vec<String>,
    pub envs: Vec<String>,
    pub ports: Vec<String>,
    pub network: Option<String>,
    pub restart_policy: String,
}

/// Builds a [`ContainerView`] from the daemon's `inspect` JSON payload.
pub fn view_from_inspect(json: &serde_json::Value) -> ContainerView {
    let str_of = |v: &serde_json::Value, key: &str| -> Option<String> {
        v.get(key).and_then(|x| x.as_str()).map(str::to_string)
    };
    let list_of = |v: &serde_json::Value, key: &str| -> Vec<String> {
        v.get(key)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let annotation = |key: &str| -> Option<String> {
        json.get("annotations")
            .and_then(|a| a.get(key))
            .and_then(|x| x.as_str())
            .map(str::to_string)
    };

    let mut command = list_of(json, "command");
    command.extend(list_of(json, "args"));

    ContainerView {
        name: str_of(json, "name").unwrap_or_default(),
        image: str_of(json, "image").unwrap_or_default(),
        command,
        envs: list_of(json, "envs"),
        ports: annotation("coral.ports")
            .map(|p| p.split(',').map(str::to_string).collect())
            .unwrap_or_default(),
        network: annotation("coral.network").filter(|n| n != "host"),
        restart_policy: str_of(json, "restartPolicy").unwrap_or_else(|| "no".into()),
    }
}

/// systemd unit name for a container (`coral-<name>.service`).
pub fn unit_name(view: &ContainerView, override_name: Option<&str>) -> String {
    let base = override_name
        .map(str::to_string)
        .unwrap_or_else(|| format!("coral-{}", view.name));
    let base = base.trim_end_matches(".service").to_string();
    format!("{base}.service")
}

fn systemd_restart(policy: &str, override_policy: Option<&str>) -> String {
    match override_policy.unwrap_or(policy) {
        "always" | "unless-stopped" => "always".into(),
        "on-failure" => "on-failure".into(),
        _ => "no".into(),
    }
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,%".contains(c))
    {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Renders the full unit file text for `view`, using `coral_bin` in `Exec*` lines.
pub fn render_systemd_unit(
    view: &ContainerView,
    coral_bin: &str,
    restart_policy: Option<&str>,
    daemonless: bool,
) -> String {
    let mut run = vec![
        shell_quote(coral_bin),
        "run".into(),
        "--name".into(),
        shell_quote(&view.name),
        "-d".into(),
    ];
    if daemonless {
        run.push("--local".into());
    }
    if let Some(net) = &view.network {
        run.push("--network".into());
        run.push(shell_quote(net));
    }
    for port in &view.ports {
        run.push("-p".into());
        run.push(shell_quote(port));
    }
    for env in &view.envs {
        run.push("-e".into());
        run.push(shell_quote(env));
    }
    run.push(shell_quote(&view.image));
    run.extend(view.command.iter().map(|c| shell_quote(c)));

    format!(
        "[Unit]\n\
         Description=Coral container {name}\n\
         Wants=network-online.target\n\
         After=network-online.target\n\
         \n\
         [Service]\n\
         Restart={restart}\n\
         ExecStart={run}\n\
         ExecStop={bin} stop {name}\n\
         {cleanup}\
         TimeoutStartSec=0\n\
         KillMode=mixed\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        name = view.name,
        restart = systemd_restart(&view.restart_policy, restart_policy),
        run = run.join(" "),
        bin = shell_quote(coral_bin),
        cleanup = if daemonless {
            String::new()
        } else {
            format!("ExecStopPost=-{} rm {}\n", shell_quote(coral_bin), view.name)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> serde_json::Value {
        serde_json::json!({
            "name": "web",
            "image": "my-bot-ai:latest",
            "command": ["node"],
            "args": ["server.js"],
            "envs": ["NODE_ENV=production", "GREETING=hello world"],
            "restartPolicy": "unless-stopped",
            "annotations": { "coral.ports": "3000:3000,8443:443", "coral.network": "appnet" }
        })
    }

    #[test]
    fn parses_inspect_payload() {
        let view = view_from_inspect(&sample());
        assert_eq!(view.name, "web");
        assert_eq!(view.image, "my-bot-ai:latest");
        assert_eq!(view.command, vec!["node", "server.js"]);
        assert_eq!(view.ports, vec!["3000:3000", "8443:443"]);
        assert_eq!(view.network.as_deref(), Some("appnet"));
        assert_eq!(view.restart_policy, "unless-stopped");
    }

    #[test]
    fn renders_recreating_unit() {
        let view = view_from_inspect(&sample());
        let unit = render_systemd_unit(&view, "/home/u/.local/bin/coral", None, false);
        assert!(unit.contains("Description=Coral container web"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains(
            "ExecStart=/home/u/.local/bin/coral run --name web -d --network appnet -p 3000:3000 -p 8443:443 -e NODE_ENV=production -e \"GREETING=hello world\" my-bot-ai:latest node server.js"
        ));
        assert!(unit.contains("ExecStop=/home/u/.local/bin/coral stop web"));
        assert!(unit.contains("ExecStopPost=-/home/u/.local/bin/coral rm web"));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn honours_restart_override_and_unit_name() {
        let view = view_from_inspect(&sample());
        assert_eq!(unit_name(&view, None), "coral-web.service");
        assert_eq!(unit_name(&view, Some("myunit")), "myunit.service");
        assert_eq!(unit_name(&view, Some("myunit.service")), "myunit.service");
        let unit = render_systemd_unit(&view, "coral", Some("no"), true);
        assert!(unit.contains("Restart=no\n"));
    }
}
