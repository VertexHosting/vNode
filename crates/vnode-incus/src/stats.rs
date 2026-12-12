use crate::{BASE_URL, IncusClient, ProfileDevices, endpoint};
use serde::Deserialize;
use std::{collections::HashMap, time::Duration};

#[derive(Deserialize)]
struct Envelope<T> {
    metadata: T,
}

#[derive(Deserialize)]
pub struct Guest {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
    pub expanded_config: Option<HashMap<String, String>>,
    pub expanded_devices: Option<ProfileDevices>,
    pub state: Option<State>,
}

#[derive(Deserialize, Default)]
pub struct State {
    pub started_at: Option<String>,
    pub cpu: Option<Usage>,
    pub memory: Option<Usage>,
    pub disk: Option<HashMap<String, Usage>>,
    pub network: Option<HashMap<String, Interface>>,
}

#[derive(Deserialize)]
pub struct Usage {
    pub usage: Option<i64>,
}

#[derive(Deserialize)]
pub struct Interface {
    pub counters: Option<Counters>,
}

#[derive(Deserialize)]
pub struct Counters {
    pub bytes_received: Option<i64>,
    pub bytes_sent: Option<i64>,
}

#[derive(Deserialize)]
pub struct PoolResources {
    pub space: Space,
}

#[derive(Deserialize)]
pub struct Space {
    pub total: u64,
    pub used: u64,
}

#[derive(Default)]
pub struct DiskMetrics {
    pub devices: HashMap<String, IoCounters>,
    pub root_size: Option<u64>,
    pub root_free: Option<u64>,
}

#[derive(Clone, Default, serde::Serialize)]
pub struct IoCounters {
    pub read_bytes_total: Option<u64>,
    pub written_bytes_total: Option<u64>,
}

impl IncusClient {
    pub async fn guest_stats(&self) -> Result<Vec<Guest>, reqwest::Error> {
        Ok(self
            .client
            .get(format!("{BASE_URL}/instances?recursion=2"))
            .timeout(Duration::from_secs(8))
            .send()
            .await?
            .error_for_status()?
            .json::<Envelope<Vec<Guest>>>()
            .await?
            .metadata)
    }

    pub async fn pool_resources(&self, name: &str) -> Result<Space, reqwest::Error> {
        let mut url = endpoint("storage-pools", name);
        url.path_segments_mut().unwrap().push("resources");
        Ok(self
            .client
            .get(url)
            .timeout(Duration::from_secs(5))
            .send()
            .await?
            .error_for_status()?
            .json::<Envelope<PoolResources>>()
            .await?
            .metadata
            .space)
    }

    pub async fn disk_metrics(&self) -> Result<HashMap<String, DiskMetrics>, reqwest::Error> {
        let body = self
            .client
            .get(format!("{BASE_URL}/metrics?project=default"))
            .timeout(Duration::from_secs(8))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(parse_metrics(&body))
    }
}

// Only consume Incus disk samples. Skip escaped labels rather than attributing
// a malformed or guest-controlled mount path to a different instance.
fn parse_metrics(body: &str) -> HashMap<String, DiskMetrics> {
    let mut result = HashMap::<String, DiskMetrics>::new();
    for line in body
        .lines()
        .filter(|l| l.starts_with("incus_disk_") || l.starts_with("incus_filesystem_"))
    {
        let Some((metric, rest)) = line.split_once('{') else {
            continue;
        };
        let Some((labels, raw)) = rest.rsplit_once('}') else {
            continue;
        };
        if labels.contains('\\') {
            continue;
        }
        let mut fields = HashMap::new();
        let valid = labels.split(',').all(|field| {
            let Some((key, value)) = field.split_once("=\"") else {
                return false;
            };
            let Some(value) = value.strip_suffix('"') else {
                return false;
            };
            !value.contains('"') && fields.insert(key, value).is_none()
        });
        if !valid || fields.get("project") != Some(&"default") {
            continue;
        }
        let (Some(&name), Some(&device)) = (fields.get("name"), fields.get("device")) else {
            continue;
        };
        let Ok(value) = raw.trim().parse::<f64>() else {
            continue;
        };
        if !value.is_finite() || value < 0.0 {
            continue;
        }
        let disk = result.entry(name.into()).or_default();
        let root = fields.get("mountpoint") == Some(&"/");
        match metric {
            "incus_disk_read_bytes_total" => {
                disk.devices
                    .entry(device.into())
                    .or_default()
                    .read_bytes_total = Some(value as u64)
            }
            "incus_disk_written_bytes_total" => {
                disk.devices
                    .entry(device.into())
                    .or_default()
                    .written_bytes_total = Some(value as u64)
            }
            "incus_filesystem_size_bytes" if root => disk.root_size = Some(value as u64),
            "incus_filesystem_free_bytes" if root => disk.root_free = Some(value as u64),
            _ => {}
        }
    }
    result
}

#[test]
fn disk_samples_are_scoped_by_project_device_and_mount() {
    let data = parse_metrics(
        r#"incus_disk_read_bytes_total{device="sda",name="vm",project="default"} 1.5e+03
incus_disk_read_bytes_total{device="sda",name="vm",project="other"} 999
incus_filesystem_free_bytes{project="default",name="vm",device="sda2",mountpoint="/"} 300
incus_filesystem_free_bytes{project="default",name="vm",device="sda1",mountpoint="/boot"} 200"#,
    );
    assert_eq!(data["vm"].devices["sda"].read_bytes_total, Some(1500));
    assert_eq!(data["vm"].root_free, Some(300));
}
