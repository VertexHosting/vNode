use super::{CheckError, Env};
use std::{collections::HashMap, time::Duration};
use tokio::{process::Command, time::timeout};
use tracing_indicatif::{indicatif_eprintln, indicatif_println};
use vnode_incus::{
    CreateInstanceInput, IncusClient, InstancePowerAction,
    types::{InstanceSource, InstanceType},
};

pub async fn probe_ready(client: &IncusClient, env: &Env) -> bool {
    let bridge = env.vnode_default_bridge.as_deref().unwrap_or("vnodebr0");
    if bridge.is_empty() {
        return true;
    }
    let (network, pool) = tokio::join!(
        client.network(bridge),
        client.storage_pool(&env.incus_storage_pool),
    );
    matches!((network, pool), (Ok(Some(_)), Ok(Some(_))))
}

pub async fn check_network(client: &IncusClient, env: &Env, progress: impl Fn(&str)) {
    let bridge = env.vnode_default_bridge.as_deref().unwrap_or("vnodebr0");
    if bridge.is_empty() {
        indicatif_println!("SKIP  Default networking disabled");
        return;
    }
    progress("Checking the default Incus bridge");
    match client.network(bridge).await {
        Ok(Some((network, _)))
            if network.managed
                && network.kind == "bridge"
                && network.config.contains_key("user.vnode.network") => {}
        Ok(None) => {
            indicatif_eprintln!(
                "WARN  {bridge} is missing. Startup prepares the bridge before testing connectivity."
            );
            return;
        }
        Ok(Some(_)) => {
            indicatif_eprintln!("WARN  Skipping probe on unmanaged bridge {bridge}");
            return;
        }
        Err(error) => {
            indicatif_eprintln!("WARN  Cannot inspect {bridge} — {error}");
            return;
        }
    }
    let marker = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("vnode-doctor-{marker}");
    let mut input = CreateInstanceInput {
        name: Some(name.clone()),
        description: Some("Temporary vNode connectivity check".into()),
        source: InstanceSource::image("debian/13"),
        instance_type: Some(InstanceType::Container),
        architecture: None,
        // A slow remote image pull must never boot a guest after doctor times out.
        start_after_creation: false,
        profiles: Some(vec![]),
        ephemeral: Some(true),
        config: Some(HashMap::from([
            ("user.vnode.probe".into(), marker.clone()),
            ("limits.memory".into(), "256MiB".into()),
            ("limits.cpu".into(), "1".into()),
            ("boot.autostart".into(), "false".into()),
        ])),
        devices: Some(HashMap::from([
            (
                "root".into(),
                HashMap::from([
                    ("type".into(), "disk".into()),
                    ("path".into(), "/".into()),
                    ("pool".into(), env.incus_storage_pool.clone()),
                ]),
            ),
            (
                "eth0".into(),
                HashMap::from([
                    ("type".into(), "nic".into()),
                    ("name".into(), "eth0".into()),
                    ("network".into(), bridge.into()),
                    ("security.mac_filtering".into(), "true".into()),
                    ("security.ipv4_filtering".into(), "true".into()),
                    ("security.port_isolation".into(), "true".into()),
                ]),
            ),
        ])),
    };
    progress("Starting disposable Debian network probe");
    let result = timeout(Duration::from_secs(50), async {
        let operation = client.create_instance(&mut input).await?;
        client.wait_for_operation(&operation.metadata.id).await?;
        client
            .change_instance_power(&name, InstancePowerAction::Start)
            .await?;
        probe(client, &name, &progress).await
    })
    .await;
    progress("Removing the network probe");
    match timeout(Duration::from_secs(10), client.remove_probe(&name, &marker)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => indicatif_eprintln!("WARN  Check probe cleanup for {name} — {error}"),
        Err(_) => indicatif_eprintln!("WARN  Cleanup timed out for {name}"),
    }
    match result {
        Ok(Ok(true)) => indicatif_println!("OK    {bridge} — DHCP, DNS and outbound TCP"),
        Ok(Ok(false)) => firewall_hints(bridge).await,
        Ok(Err(error)) => indicatif_eprintln!(
            "WARN  Network probe incomplete on {bridge} — {error}. Check Incus images, storage and {name}."
        ),
        Err(_) => indicatif_eprintln!(
            "WARN  Network probe timed out on {bridge}. Check Incus operations for {name}."
        ),
    }
}

async fn probe(
    client: &IncusClient,
    name: &str,
    progress: &impl Fn(&str),
) -> Result<bool, CheckError> {
    progress("Waiting for DHCP and an IPv4 default route");
    const DHCP: &str = r#"for i in {1..10}; do
        if ip -4 -o addr show dev eth0 scope global | grep -q 'inet ' && ip -4 route show default | grep -q 'dev eth0'; then exit 0; fi
        sleep 1
    done
    exit 1"#;
    if !run(client, name, DHCP).await? {
        indicatif_eprintln!(
            "WARN  No IPv4 lease or default route after 10s. Check DHCP (UDP 67/68) and bridge address availability. DNS and outbound checks skipped."
        );
        return Ok(false);
    }
    indicatif_println!("OK    Guest DHCP and IPv4 route");
    progress("Testing guest DNS and outbound TCP");
    let (dns, tcp) = tokio::try_join!(
        run(client, name, "timeout 6 getent ahostsv4 deb.debian.org"),
        run(
            client,
            name,
            "timeout 6 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443'"
        )
    )?;
    if dns {
        indicatif_println!("OK    Guest DNS");
    } else {
        indicatif_eprintln!(
            "WARN  Guest DNS failed for deb.debian.org. Check the bridge resolver and UDP/TCP 53."
        );
    }
    if tcp {
        indicatif_println!("OK    Guest outbound TCP");
    } else {
        indicatif_eprintln!(
            "WARN  Guest TCP connection to 1.1.1.1:443 failed. Check forwarding, NAT, VPN routing and egress policy."
        );
    }
    Ok(dns && tcp)
}

async fn run(client: &IncusClient, name: &str, script: &str) -> Result<bool, CheckError> {
    let mut exec = client
        .open_exec(name, &["/bin/bash".into(), "-c".into(), script.into()])
        .await?;
    while exec.next_output().await?.is_some() {}
    Ok(exec.exit_code().await? == 0)
}

async fn output(binary: &str, args: &[&str]) -> String {
    match timeout(
        Duration::from_secs(2),
        Command::new(binary)
            .args(args)
            .env("LC_ALL", "C")
            .kill_on_drop(true)
            .output(),
    )
    .await
    {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

async fn firewall_hints(bridge: &str) {
    let (ufw, firewalld, route) = tokio::join!(
        output("ufw", &["status"]),
        output("firewall-cmd", &["--state"]),
        output("ip", &["-4", "route", "get", "1.1.1.1"])
    );
    indicatif_eprintln!(
        "INFO  Review firewall policy for {bridge}. No firewall rules were changed."
    );
    if ufw.starts_with("Status: active") {
        indicatif_eprintln!(
            "INFO  UFW active. Review 'ufw status verbose'. Suggested bridge rules:"
        );
        for (port, proto) in [(67, "udp"), (53, "udp"), (53, "tcp")] {
            indicatif_eprintln!("      ufw allow in on {bridge} proto {proto} to any port {port}");
        }
        let mut words = route.split_whitespace();
        if let Some(uplink) = words.find(|word| *word == "dev").and_then(|_| words.next())
            && uplink
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        {
            indicatif_eprintln!(
                "      If {uplink} is the intended guest uplink, review this forwarding rule"
            );
            indicatif_eprintln!("      ufw route allow in on {bridge} out on {uplink}");
        }
    }
    if firewalld.trim() == "running" {
        indicatif_eprintln!(
            "INFO  firewalld active. Check 'firewall-cmd --get-zone-of-interface={bridge}', DHCP/DNS services and forwarding policies."
        );
    }
    if !ufw.starts_with("Status: active") && firewalld.trim() != "running" {
        indicatif_eprintln!(
            "INFO  Inspect 'nft list ruleset', 'iptables -S INPUT' and 'iptables -S FORWARD' where applicable."
        );
    }
}
