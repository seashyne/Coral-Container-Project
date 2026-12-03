//! Per-container supervision engine shared by `coral-daemon` and daemonless Coral containers.
//!
//! The engine is state-agnostic: callers provide a [`state::MonitorState`] implementation
//! (in-memory for the daemon, file-backed for `coral run -d --local`).

pub mod health;
pub mod log_writer;
pub mod net_broker;
pub mod ports;
pub mod policy;
pub mod run;
pub mod spawn;
pub mod state;

pub use log_writer::{LogDriver, LogRotationPolicy, RotatingLogWriter};
pub use net_broker::{BrokerMember, BrokerPaths, BrokerReply, BrokerRequest};
pub use ports::ForkedPortProxies;
pub use policy::RestartPolicy;
pub use run::run_container_streaming_logs;
pub use spawn::{MonitorConfig, run_monitor};
pub use state::{FileMonitorState, MonitorRecord, MonitorState};
