//! CNI v1.0.0 networking configuration and Linux network namespace utilities.

pub mod cni;
pub mod cni_runner;
pub mod dns_server;
pub mod egress;
pub mod netns;
pub mod networks;
pub mod vswitch;
pub mod vswitch_gw;
pub mod vswitch_nat;
pub mod vswitch_tap;

use std::io;
use thiserror::Error;

pub use cni::{
    CNI_SPEC_VERSION, CniInterface, CniIpConfig, CniNetworkConfig, CniResult, CniRoute, IpamConfig,
};
pub use cni_runner::{
    CniAddOutcome, CniExecRequest, CniNetworkList, CniPluginChain, extract_primary_ip,
    has_cni_configs,
};
pub use dns_server::{EmbeddedDnsServer, build_dns_query_packet, handle_dns_packet};
pub use vswitch::RootlessVSwitch;
pub use vswitch_tap::open_tap_in_netns;
pub use egress::{EgressBackend, RootlessEgressGuard, detect_egress_backend};
pub use netns::{
    PortMapping, PortProtocol, bind_tcp_v6_any, bind_udp_v6_any, bring_loopback_up,
    connect_container_port, connect_container_udp,
};
pub use networks::{
    NetworkRecord, builtin_networks, create_network, create_network_at, default_networks_file,
    find_network, find_network_at, is_valid_network_name, list_networks, list_networks_at,
    remove_network, remove_network_at,
};

#[derive(Debug, Error)]
pub enum NetError {
    #[error("network I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid CNI JSON configuration: {0}")]
    Json(#[from] serde_json::Error),
    /// Validation failures for CNI configs, network records *and* port mappings, so the message
    /// carries its own context instead of a prefix that only fits one of them.
    #[error("{0}")]
    Validation(String),
    /// Two specs resolved to the same host socket. Kept apart from `Validation` so the daemon can
    /// answer `AlreadyExists` (a conflict) rather than `InvalidArgument` (a malformed request).
    #[error("{0}")]
    DuplicatePort(String),
}
