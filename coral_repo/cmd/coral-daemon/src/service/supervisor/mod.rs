//! Container execution supervisor: live log streaming to disk while running,
//! Auto-Restart Policies (`always`, `unless-stopped`, `on-failure[:N]`), and
//! background Healthcheck probes (`coral.health.cmd`).

mod health;
pub(crate) mod live_restore;
mod spawn;
#[cfg(test)]
mod tests;

pub use coral_monitor::{LogRotationPolicy, RestartPolicy};
#[allow(unused_imports)]
pub(crate) use spawn::{SupervisorLaunch, spawn_container_supervisor};
