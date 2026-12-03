//! `coral generate` — render deployment artifacts for a container
//! (Podman-parity `generate systemd`).

use clap::{Args, Subcommand};
use std::path::PathBuf;

/// Arguments for `coral generate`.
#[derive(Debug, Args)]
pub struct GenerateArgs {
    #[command(subcommand)]
    pub action: GenerateAction,
}

#[derive(Debug, Subcommand)]
pub enum GenerateAction {
    /// Render a systemd user unit that recreates and supervises a container
    Systemd {
        /// Container name or ID
        container: String,

        /// Unit name override (defaults to `coral-<container>.service`)
        #[arg(long)]
        name: Option<String>,

        /// systemd `Restart=` policy (`always`, `on-failure`, `no`)
        #[arg(long = "restart-policy", value_name = "POLICY")]
        restart_policy: Option<String>,

        /// Write the unit to this path instead of stdout
        #[arg(long, short)]
        output: Option<PathBuf>,

        /// Supervise with the daemonless monitor (`coral run -d --local`) instead of coral-daemon
        #[arg(long)]
        local: bool,
    },
}
