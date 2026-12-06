//! Entry point for the `coral` CLI: parses arguments and dispatches to the command handlers.

mod args;
mod catalog;
mod compat;
mod cp;
mod daemon_client;
mod daemonless;
mod dispatch;
mod generate;
mod local_commit;
mod local_run;
mod nextgen;
mod progress_bar;
mod qr;
mod run_resolve;
mod units;
mod upgrade;

use args::Cli;
use clap::Parser;
use std::process::ExitCode;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    // Rust ignores SIGPIPE by default, so `coral ps | head` would panic on a closed pipe.
    // Restore the standard Unix behaviour and exit quietly instead.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    let argv: Vec<String> = std::env::args().collect();
    let cli = match argv.first().and_then(|program| compat::invoked_as_container_cli(program)) {
        Some(shim) => match compat::translate(shim, &argv[1..]) {
            Ok(translated) => Cli::parse_from(translated),
            Err(err) => {
                eprintln!("{err:#}");
                return ExitCode::FAILURE;
            }
        },
        None => Cli::parse(),
    };
    match dispatch::dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("coral error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
