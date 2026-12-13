use std::{path::Path, time::Duration};
use tokio::{process::Command, time::timeout};
use tracing_indicatif::{indicatif_eprintln, indicatif_println};
use vnode_incus::IncusClient;

fn link_mtu(name: &str) -> Option<u32> {
    if name.contains('/') || matches!(name, "" | "." | "..") {
        return None;
    }
    std::fs::read_to_string(Path::new("/sys/class/net").join(name).join("mtu"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn route_mtu(data: &[u8], lookup: impl FnOnce(&str) -> Option<u32>) -> Option<u32> {
    let routes: serde_json::Value = serde_json::from_slice(data).ok()?;
    let route = routes.get(0)?;
    let link = lookup(route["dev"].as_str()?)?;
    let metric = route["mtu"]
        .as_u64()
        .or_else(|| route["metrics"]["mtu"].as_u64())
        .or_else(|| route["metrics"][0]["mtu"].as_u64());
    Some(metric.map_or(link, |mtu| u64::from(link).min(mtu) as u32))
}

async fn probe(destination: &str) -> Option<u32> {
    // A kernel lookup honors policy routing without sending traffic to the address.
    let output = timeout(
        Duration::from_secs(2),
        Command::new("ip")
            .args(["-j", "route", "get", destination])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    route_mtu(&output.stdout, link_mtu)
}

pub(crate) async fn detect() -> Option<u32> {
    let (v4, v6) = tokio::join!(probe("1.1.1.1"), probe("2606:4700:4700::1111"));
    [v4, v6]
        .into_iter()
        .flatten()
        .filter(|v| (1280..=65535).contains(v))
        .min()
}

pub(crate) async fn check(client: &IncusClient, configured: Option<u16>) {
    let detected = detect().await;
    let Some(target) = configured
        .map(u32::from)
        .or_else(|| detected.map(|v| v.min(1500)))
    else {
        indicatif_eprintln!(
            "WARN  Network MTU unavailable. Check iproute2 and routes or set INCUS_NETWORK_MTU."
        );
        return;
    };
    indicatif_println!("INFO  Network MTU target {target} bytes");
    if let Some(path) = detected
        && target > path
    {
        indicatif_eprintln!("WARN  INCUS_NETWORK_MTU exceeds detected outbound MTU {path}");
    }
    let Ok(networks) = client.networks().await else {
        indicatif_eprintln!("WARN  Could not inspect Incus bridge MTUs");
        return;
    };
    let recommended = detected.map_or(target, |v| v.min(target));
    for network in networks {
        if network.kind == "bridge"
            && network.managed
            && let Some(actual) =
                link_mtu(&network.name).or_else(|| network.config.get("bridge.mtu")?.parse().ok())
            && actual > recommended
        {
            indicatif_eprintln!(
                "WARN  Incus bridge {} MTU {actual} exceeds recommended {}. Review bridge.mtu before attaching guests.",
                network.name,
                recommended
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_route_and_path_limit() {
        assert_eq!(
            route_mtu(br#"[{"dev":"wg0","table":"51820"}]"#, |name| (name
                == "wg0")
                .then_some(1420)),
            Some(1420)
        );
        assert_eq!(
            route_mtu(br#"[{"dev":"eth0","metrics":[{"mtu":1350}]}]"#, |_| Some(
                1500
            )),
            Some(1350)
        );
        assert_eq!(route_mtu(b"[]", |_| Some(1500)), None);
        assert_eq!(link_mtu("../lo"), None);
    }
}
