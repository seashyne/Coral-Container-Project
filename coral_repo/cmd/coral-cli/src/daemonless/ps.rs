//! Local (daemonless) `ps` rendering.

use super::monitor_state;
use coral_monitor::state::MonitorRecord;

fn state_label(record: &MonitorRecord) -> String {
    if !record.is_active() {
        return record.state.clone();
    }
    match record.health.as_deref() {
        Some(h) if !h.is_empty() && h != "none" && h != record.state => {
            format!("{} ({h})", record.state)
        }
        _ => record.state.clone(),
    }
}

fn created_label(nanos: i64) -> String {
    if nanos <= 0 {
        return "-".into();
    }
    chrono::DateTime::from_timestamp(nanos / 1_000_000_000, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "-".into())
}

/// Prints daemonless containers (reconciled against live PIDs). Returns the row count.
pub fn print_rows() -> usize {
    let records = monitor_state().reconcile_all();
    if records.is_empty() {
        return 0;
    }
    println!(
        "{:<24} {:<18} {:<24} {:<18} {:<22} {:<16} {:<30} SOURCE",
        "CONTAINER ID", "NAME", "IMAGE", "STATE", "CREATED", "IP", "PORTS"
    );
    for r in &records {
        println!(
            "{:<24} {:<18} {:<24} {:<18} {:<22} {:<16} {:<30} local",
            r.id,
            r.name,
            r.image,
            state_label(r),
            created_label(r.created_at),
            r.ip.as_deref().unwrap_or("-"),
            crate::units::ports_label(&r.ports)
        );
    }
    records.len()
}
