mod host;
mod instance;

use crate::env::Env;
pub use host::Host;
pub use instance::Instance;
pub(crate) use instance::bytes;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, watch};
use vnode_db::repository::Repository;
use vnode_incus::{IncusClient, stats::DiskMetrics};

#[derive(serde::Serialize)]
pub struct Snapshot {
    pub sampled_at_ms: u64,
    pub host: Host,
    pub instances: Option<BTreeMap<String, Instance>>,
    #[serde(skip)]
    sampled: Instant,
}

pub type Subscription = watch::Receiver<Option<Arc<Snapshot>>>;

pub struct StatsService {
    snapshots: watch::Sender<Option<Arc<Snapshot>>>,
    wake: Arc<Notify>,
    interval: Duration,
    worker: tokio::task::JoinHandle<()>,
}

impl Drop for StatsService {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl StatsService {
    pub fn new(incus: IncusClient, db: Arc<Repository>, env: &Env) -> Self {
        let interval = Duration::from_secs(env.vnode_stats_interval_seconds.get().into());
        let pool = env.incus_storage_pool.clone();
        let (snapshots, _) = watch::channel(None);
        let wake = Arc::new(Notify::new());
        let sender = snapshots.clone();
        let notify = wake.clone();
        let worker = tokio::spawn(async move {
            let mut disks = DiskCache::default();
            loop {
                if sender.receiver_count() == 0 {
                    notify.notified().await;
                    if sender.receiver_count() == 0 {
                        continue;
                    }
                }
                let previous = sender.borrow().clone();
                let snapshot = collect(&incus, &db, &pool, &mut disks, previous).await;
                sender.send_replace(Some(Arc::new(snapshot)));
                tokio::time::sleep(interval).await;
            }
        });
        Self {
            snapshots,
            wake,
            interval,
            worker,
        }
    }

    pub async fn subscribe(&self) -> Option<Subscription> {
        let mut rx = self.snapshots.subscribe();
        self.wake.notify_one();
        let fresh = rx
            .borrow()
            .as_ref()
            .is_some_and(|s| s.sampled.elapsed() < self.interval);
        if !fresh {
            rx.changed().await.ok()?;
        }
        Some(rx)
    }
}

#[derive(Default)]
struct DiskCache {
    fetched: Option<Instant>,
    metrics: HashMap<String, DiskMetrics>,
}

impl DiskCache {
    async fn refresh(&mut self, incus: &IncusClient) {
        // Incus 6.0 caches project metrics for eight seconds.
        if self
            .fetched
            .is_some_and(|t| t.elapsed() < Duration::from_secs(8))
        {
            return;
        }
        self.metrics = incus.disk_metrics().await.unwrap_or_else(|error| {
            tracing::warn!(%error,"Incus disk metrics unavailable");
            HashMap::new()
        });
        self.fetched = Some(Instant::now());
    }
}

async fn collect(
    incus: &IncusClient,
    db: &Repository,
    pool: &str,
    disks: &mut DiskCache,
    previous: Option<Arc<Snapshot>>,
) -> Snapshot {
    let (guests, inventory, space, ()) = tokio::join!(
        incus.guest_stats(),
        db.instances.inventory(),
        incus.pool_resources(pool),
        disks.refresh(incus)
    );
    let sampled = Instant::now();
    let sampled_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let seconds = previous
        .as_ref()
        .map_or(0., |s| sampled.duration_since(s.sampled).as_secs_f64());
    let baseline = previous.clone();
    let local = tokio::task::spawn_blocking(move || {
        host::Local::sample(baseline.as_ref().map(|s| &s.host), seconds)
    })
    .await
    .unwrap_or_else(|error| {
        tracing::error!(%error,"Could not sample host resources");
        host::Local::default()
    });
    let guests = guests
        .inspect_err(|error| tracing::error!(%error,"Could not read Incus states"))
        .ok();
    let inventory = inventory
        .inspect_err(|error| tracing::error!(%error,"Could not read instance inventory"))
        .ok();
    let space = space
        .inspect_err(|error| tracing::warn!(%error,"Could not read pool capacity"))
        .ok();
    let instances = inventory.zip(guests).map(|(inventory, guests)| {
        let mut by_name: HashMap<_, _> = guests.into_iter().map(|g| (g.name.clone(), g)).collect();
        inventory
            .into_iter()
            .map(|(id, name)| {
                let old = previous
                    .as_ref()
                    .and_then(|s| s.instances.as_ref()?.get(&id));
                let stats = by_name
                    .remove(&name)
                    .map(|g| {
                        let disk = disks.metrics.get(&name);
                        Instance::collect(g, old, disk, local.total, sampled_at_ms / 1000, seconds)
                    })
                    .unwrap_or_default();
                (id, stats)
            })
            .collect()
    });
    let host = local.finish(pool, space, instances.as_ref());
    Snapshot {
        sampled,
        sampled_at_ms,
        host,
        instances,
    }
}
