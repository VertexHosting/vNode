use super::instance::{Instance, Traffic};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
};
use vnode_incus::stats::Space;

#[derive(Default, Serialize)]
pub struct Host {
    pub cpu: Value,
    pub memory: Value,
    pub storage: Value,
    pub uptime_seconds: Option<u64>,
    pub load: Option<Load>,
    pub load_average: Option<[f64; 3]>,
    pub network: Option<BTreeMap<String, Traffic>>,
    pub instances: Value,
    pub provisioning: Value,
    #[serde(skip)]
    ticks: Option<(u64, u64)>,
    #[serde(skip)]
    sustained_cpu: Option<f64>,
}

#[derive(Serialize)]
pub struct Load {
    score: u8,
    cpu: u8,
    memory: u8,
    disk: u8,
}

impl Load {
    fn new(cpu: f64, memory: f64, disk: f64) -> Self {
        let highest = cpu.max(memory).max(disk);
        let average = (cpu + memory + disk) / 3.0;
        Self {
            score: (highest * 0.7 + average * 0.3).round() as u8,
            cpu: cpu.round() as u8,
            memory: memory.round() as u8,
            disk: disk.round() as u8,
        }
    }
}

// Remaining capacity already accounts for both usage and guest limits.
fn pressure(total: Option<u64>, remaining: Option<u64>) -> Option<f64> {
    let total = total.filter(|n| *n > 0)?;
    Some(100.0 * total.saturating_sub(remaining?) as f64 / total as f64)
}

fn read(file: &str) -> String {
    fs::read_to_string(file).unwrap_or_default()
}

fn ticks() -> Option<(u64, u64)> {
    let stat = read("/proc/stat");
    let ticks = stat
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some((ticks.iter().sum(), ticks.get(3)? + ticks.get(4)?))
}

#[derive(Default)]
pub struct Local {
    pub total: Option<u64>,
    available: Option<u64>,
    host: Host,
    logical: Option<u64>,
}

fn traffic(previous: Option<&Host>, seconds: f64) -> Option<BTreeMap<String, Traffic>> {
    let net = fs::read_to_string("/proc/net/dev").ok()?;
    Some(
        net.lines()
            .filter_map(|line| {
                let (name, values) = line.rsplit_once(':')?;
                let name = name.trim();
                let mut fields = values.split_whitespace();
                let rx = fields.next()?.parse().ok()?;
                let tx = fields.nth(7)?.parse().ok()?;
                let old = previous.and_then(|p| p.network.as_ref()?.get(name));
                Some((name.into(), Traffic::new(rx, tx, old, seconds)))
            })
            .collect(),
    )
}

impl Local {
    pub fn sample(previous: Option<&Host>, seconds: f64) -> Self {
        let mem = read("/proc/meminfo");
        let field = |key: &str| {
            mem.lines()
                .find_map(|line| line.strip_prefix(key))?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        };
        let total = field("MemTotal:");
        let available = field("MemAvailable:");
        let used = total.zip(available).map(|(t, a)| t.saturating_sub(a));
        let info = read("/proc/cpuinfo");
        let mut physical = HashSet::new();
        let mut model = None;
        let mut count = 0;
        for cpu in info.split("\n\n") {
            let get = |key: &str| {
                cpu.lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(k, _)| k.trim() == key)
                    .map(|(_, v)| v.trim())
            };
            if get("processor").is_some() {
                count += 1;
            }
            if let Some(pair) = get("physical id").zip(get("core id")) {
                physical.insert(pair);
            }
            model = model
                .or_else(|| get("model name"))
                .or_else(|| get("Hardware"));
        }
        let logical = (count > 0).then_some(count);
        let current = ticks();
        let percent = current.and_then(|(total, idle)| {
            let (last, old_idle) = previous?.ticks?;
            let elapsed = total.checked_sub(last)?;
            let busy = elapsed.checked_sub(idle.checked_sub(old_idle)?)?;
            (elapsed > 0).then_some(100. * busy as f64 / elapsed as f64)
        });
        // Sampling slows down when idle. Weight by elapsed time, not sample count.
        let sustained_cpu = percent.map(|current| {
            let last = previous.and_then(|h| h.sustained_cpu).unwrap_or(current);
            current + (last - current) * (-seconds / 60.0).exp()
        });
        let load = read("/proc/loadavg");
        let mut numbers = load.split_whitespace().take(3).map(str::parse::<f64>);
        let load_average = (|| {
            Some([
                numbers.next()?.ok()?,
                numbers.next()?.ok()?,
                numbers.next()?.ok()?,
            ])
        })();
        Self {
            total,
            available,
            logical,
            host: Host {
                ticks: current,
                sustained_cpu,
                cpu: json!({"model":model,"architecture":std::env::consts::ARCH,"physical_cores":(!physical.is_empty()).then_some(physical.len()),"logical_cores":logical,"utilization_percent":percent}),
                memory: json!({"total_bytes":total,"available_bytes":available,"used_bytes":used}),
                network: traffic(previous, seconds),
                uptime_seconds: read("/proc/uptime")
                    .split('.')
                    .next()
                    .and_then(|v| v.parse().ok()),
                load_average,
                ..Host::default()
            },
        }
    }

    pub fn finish(
        mut self,
        pool: &str,
        space: Option<Space>,
        instances: Option<&BTreeMap<String, Instance>>,
    ) -> Host {
        let free = space.as_ref().map(|s| s.total.saturating_sub(s.used));
        let capacity = space.as_ref().map(|s| s.total);
        self.host.storage = json!({"pool":pool,"total_bytes":capacity,"used_bytes":space.map(|s|s.used),"available_bytes":free});
        if let Some(all) = instances {
            let mut cpu = 0u64;
            let mut memory = 0u64;
            let mut disk = 0u64;
            let mut missing = [0usize; 3];
            let mut running = 0;
            let mut unknown = 0;
            let mut used_cpu = 0.;
            let mut used_memory = 0u64;
            let mut used_disk = 0u64;
            let mut measured = [0usize; 3];
            for g in all.values() {
                running += usize::from(g.status.as_deref() == Some("Running"));
                unknown += usize::from(g.status.is_none());
                cpu = cpu.saturating_add(g.cpu_limit_cores.unwrap_or_default());
                memory = memory.saturating_add(g.memory_limit_bytes.unwrap_or_default());
                missing[0] += usize::from(g.cpu_limit_cores.is_none());
                missing[1] += usize::from(g.memory_limit_bytes.is_none());
                if g.disk_pool.as_deref().is_none_or(|p| p == pool) {
                    disk = disk.saturating_add(g.disk_limit_bytes.unwrap_or_default());
                    missing[2] += usize::from(g.disk_limit_bytes.is_none());
                    used_disk = used_disk.saturating_add(g.disk_used_bytes.unwrap_or_default());
                    measured[2] += usize::from(g.disk_used_bytes.is_some());
                }
                used_memory = used_memory.saturating_add(g.memory_used_bytes.unwrap_or_default());
                used_cpu += g.cpu_percent.unwrap_or_default() / 100.;
                measured[0] += usize::from(g.cpu_percent.is_some());
                measured[1] += usize::from(g.memory_used_bytes.is_some());
            }
            self.host.instances = json!({
                "total":all.len(),"running":running,"unknown":unknown,
                "allocated":{"cpu_cores":cpu,"memory_bytes":memory,"disk_bytes":disk},
                "missing_limits":{"cpu":missing[0],"memory":missing[1],"disk":missing[2]},
                "usage":{"cpu_cores":(measured[0]>0).then_some(used_cpu),"memory_bytes":(measured[1]>0).then_some(used_memory),"disk_bytes":(measured[2]>0).then_some(used_disk)},
                "measured":{"cpu":measured[0],"memory":measured[1],"disk":measured[2]}
            });
            let cpu_left = self.logical.map(|n| n.saturating_sub(cpu));
            let memory_left = headroom(self.total, self.available, memory);
            let disk_left = headroom(capacity, free, disk);
            let complete = missing == [0; 3];
            self.host.provisioning = json!({
                "cpu_cores": cpu_left,
                "memory_bytes": memory_left,
                "disk_bytes": disk_left,
                "limits_complete": complete
            });
            if complete
                && unknown == 0
                && let (Some(allocated_cpu), Some(sustained_cpu), Some(memory), Some(disk)) = (
                    pressure(self.logical, cpu_left),
                    self.host.sustained_cpu,
                    pressure(self.total, memory_left),
                    pressure(capacity, disk_left),
                )
            {
                // Guests can share idle cores. Give unused CPU allocations a
                // quarter of the weight of sustained usage when ranking nodes.
                let idle_cpu = (allocated_cpu - sustained_cpu).max(0.0);
                let cpu = sustained_cpu + 0.25 * idle_cpu;
                self.host.load = Some(Load::new(cpu, memory, disk));
            }
        }
        self.host
    }
}

fn headroom(total: Option<u64>, available: Option<u64>, allocated: u64) -> Option<u64> {
    Some(total?.saturating_sub(allocated).min(available?))
}

#[test]
fn headroom_accounts_for_reservations_and_host_pressure() {
    assert_eq!(headroom(Some(10), Some(9), 7), Some(3));
    assert_eq!(headroom(Some(10), Some(1), 7), Some(1));
    assert_eq!(headroom(Some(10), Some(9), 17), Some(0));
    assert_eq!(headroom(None, Some(9), 7), None);
}
