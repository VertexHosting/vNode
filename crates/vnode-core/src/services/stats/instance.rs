use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use vnode_incus::stats::{DiskMetrics, Guest, IoCounters};

#[derive(Serialize, Default)]
pub struct Instance {
    pub status: Option<String>,
    pub kind: Option<String>,
    pub uptime_seconds: Option<u64>,
    pub cpu_limit_cores: Option<u64>,
    pub cpu_usage_ns_total: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub memory_used_bytes: Option<u64>,
    pub memory_limit_bytes: Option<u64>,
    pub disk_pool: Option<String>,
    pub disk_used_bytes: Option<u64>,
    pub disk_limit_bytes: Option<u64>,
    pub disk_io: Option<std::collections::HashMap<String, IoCounters>>,
    pub network: Option<BTreeMap<String, Traffic>>,
    #[serde(skip)]
    started_at: Option<String>,
}

#[derive(Serialize)]
pub struct Traffic {
    pub received_bytes_total: u64,
    pub transmitted_bytes_total: u64,
    pub received_bytes_per_second: Option<f64>,
    pub transmitted_bytes_per_second: Option<f64>,
}

fn rate(value: u64, old: Option<u64>, seconds: f64) -> Option<f64> {
    (seconds > 0.).then_some(value.checked_sub(old?)? as f64 / seconds)
}

impl Traffic {
    pub fn new(rx: u64, tx: u64, old: Option<&Self>, seconds: f64) -> Self {
        Self {
            received_bytes_total: rx,
            transmitted_bytes_total: tx,
            received_bytes_per_second: rate(rx, old.map(|v| v.received_bytes_total), seconds),
            transmitted_bytes_per_second: rate(tx, old.map(|v| v.transmitted_bytes_total), seconds),
        }
    }
}

pub(crate) fn bytes(value: &str, total: Option<u64>) -> Option<u64> {
    if let Some(percent) = value.strip_suffix('%') {
        let n = percent.parse::<u64>().ok()?;
        return (n <= 100).then_some(total?.checked_mul(n)? / 100);
    }
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (n, suffix) = value.split_at(split);
    let factor: u64 = match suffix {
        "" | "B" => 1,
        "kB" | "KB" => 1000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "PB" => 1_000_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        "PiB" => 1 << 50,
        _ => return None,
    };
    n.parse::<u64>().ok()?.checked_mul(factor)
}

fn cores(value: &str) -> Option<u64> {
    if let Ok(count) = value.parse::<u64>() {
        return (count > 0).then_some(count);
    }
    let mut ids = HashSet::new();
    for part in value.split(',') {
        let (start, end) = part.split_once('-').unwrap_or((part, part));
        let (start, end) = (start.parse::<u16>().ok()?, end.parse::<u16>().ok()?);
        if end < start {
            return None;
        }
        ids.extend(start..=end);
    }
    Some(ids.len() as u64)
}

fn unsigned(value: Option<i64>) -> Option<u64> {
    value?.try_into().ok()
}

impl Instance {
    pub fn collect(
        guest: Guest,
        old: Option<&Self>,
        disk: Option<&DiskMetrics>,
        total: Option<u64>,
        now: u64,
        seconds: f64,
    ) -> Self {
        let config = guest.expanded_config.unwrap_or_default();
        let devices = guest.expanded_devices.unwrap_or_default();
        let root = devices.iter().find(|(_, d)| {
            d.get("type").is_some_and(|t| t == "disk") && d.get("path").is_some_and(|p| p == "/")
        });
        let live = matches!(guest.status.as_str(), "Running" | "Frozen");
        let state = guest.state.unwrap_or_default();
        let mut stats = Self {
            kind: Some(guest.kind),
            status: Some(guest.status),
            memory_limit_bytes: config.get("limits.memory").and_then(|v| bytes(v, total)),
            cpu_limit_cores: config.get("limits.cpu").and_then(|v| cores(v)),
            disk_pool: root.and_then(|(_, d)| d.get("pool")).cloned(),
            disk_limit_bytes: root
                .and_then(|(_, d)| d.get("size"))
                .and_then(|v| bytes(v, None)),
            disk_used_bytes: root
                .and_then(|(name, _)| unsigned(state.disk.as_ref()?.get(name)?.usage)),
            ..Self::default()
        };
        if !live {
            return stats;
        }
        stats.started_at = state.started_at.filter(|v| !v.starts_with("0001-"));
        stats.uptime_seconds = stats.started_at.as_ref().and_then(|v| {
            let start = chrono::DateTime::parse_from_rfc3339(v).ok()?.timestamp();
            now.checked_sub(start.try_into().ok()?)
        });
        let previous =
            old.filter(|p| p.started_at == stats.started_at && stats.started_at.is_some());
        stats.cpu_usage_ns_total = state.cpu.and_then(|u| unsigned(u.usage));
        stats.cpu_percent = stats
            .cpu_usage_ns_total
            .and_then(|n| Some(rate(n, previous?.cpu_usage_ns_total, seconds)? / 1e7));
        stats.memory_used_bytes = state.memory.and_then(|u| unsigned(u.usage));
        stats.network = state.network.map(|interfaces| {
            interfaces
                .into_iter()
                .filter_map(|(name, i)| {
                    let c = i.counters?;
                    let old = previous.and_then(|p| p.network.as_ref()?.get(&name));
                    Some((
                        name,
                        Traffic::new(
                            unsigned(c.bytes_received)?,
                            unsigned(c.bytes_sent)?,
                            old,
                            seconds,
                        ),
                    ))
                })
                .collect()
        });
        if let Some(disk) = disk {
            // Incus can report zero for a VM disk even when the guest filesystem has data.
            let is_vm = stats.kind.as_deref() == Some("virtual-machine");
            stats.disk_used_bytes = stats
                .disk_used_bytes
                .filter(|&used| !is_vm || used != 0)
                .or_else(|| disk.root_size?.checked_sub(disk.root_free?));
            if !disk.devices.is_empty() {
                stats.disk_io = Some(disk.devices.clone());
            }
        }
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incus_limits() {
        assert_eq!(bytes("2GiB", None), Some(2 << 30));
        assert_eq!(bytes("2GB", None), Some(2_000_000_000));
        assert_eq!(bytes("50%", Some(400)), Some(200));
        assert_eq!(bytes("bad", None), None);
        assert_eq!(cores("1-3,3,7"), Some(4));
        assert_eq!(cores("2"), Some(2));
    }
    #[test]
    fn rates_require_a_valid_delta() {
        assert_eq!(rate(10, None, 1.), None);
        assert_eq!(rate(10, Some(12), 1.), None);
        assert_eq!(rate(10, Some(4), 2.), Some(3.));
        assert_eq!(rate(10, Some(4), 0.), None);
    }
}
