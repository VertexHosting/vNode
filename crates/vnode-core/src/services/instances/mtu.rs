use super::InstanceService;
use std::time::Duration;
use vnode_incus::{InstanceDetails, ProfileDevices};

// Incus rejects mtu alongside network= on an inherited NIC. Keep its network
// association and security settings intact and only lower the guest link.
const LOWER_MTU: &str = r#"
current=$(cat "/sys/class/net/$1/mtu") || exit 1
[ "$current" -le "$2" ] || exec ip link set dev "$1" mtu "$2"
"#;

fn inherited_nic<'a>(
    local: Option<&ProfileDevices>,
    expanded: &'a ProfileDevices,
) -> Option<&'a str> {
    let mut nics = expanded
        .iter()
        .filter(|(_, device)| device.get("type").is_some_and(|t| t == "nic"));
    let (key, device) = nics.next()?;
    if nics.next().is_some()
        || local.is_some_and(|d| d.contains_key(key))
        || device.contains_key("mtu")
        || !(device.contains_key("network")
            || device.get("nictype").is_some_and(|t| t == "bridged"))
    {
        return None;
    }
    let name = device.get("name")?;
    (!name.is_empty()
        && name.len() <= 15
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !matches!(name.as_str(), "." | ".."))
    .then_some(name)
}

impl InstanceService {
    pub(super) async fn apply_profile_mtu(&self, details: &InstanceDetails) {
        let Some([profile]) = details.profiles.as_deref() else {
            return;
        };
        if profile != "default" {
            return;
        }
        let Some(nic) = details
            .expanded_devices
            .as_ref()
            .and_then(|devices| inherited_nic(details.devices.as_ref(), devices))
        else {
            return;
        };
        let Some(target) = self.networking.target_mtu().await.filter(|v| *v < 1500) else {
            return;
        };
        let command = [
            "/bin/sh",
            "-c",
            LOWER_MTU,
            "vnode",
            nic,
            &target.to_string(),
        ]
        .map(String::from);
        let result = self
            .collect_exec(&details.name, &command, &[], Duration::from_secs(4))
            .await;
        if !result.is_ok_and(|r| r.exit_code == 0) {
            tracing::warn!(instance = %details.name, nic, target, "Could not lower guest MTU; check guest readiness and iproute2");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_single_inherited_nic_without_explicit_mtu() {
        let mut devices = ProfileDevices::from([(
            "eth0".into(),
            std::collections::HashMap::from([
                ("type".into(), "nic".into()),
                ("network".into(), "incusbr0".into()),
                ("name".into(), "eth0".into()),
            ]),
        )]);
        assert_eq!(inherited_nic(None, &devices), Some("eth0"));
        assert_eq!(inherited_nic(Some(&devices), &devices), None);
        devices.insert("eth1".into(), devices["eth0"].clone());
        assert_eq!(inherited_nic(None, &devices), None);
        devices.remove("eth1");
        devices
            .get_mut("eth0")
            .unwrap()
            .insert("mtu".into(), "1300".into());
        assert_eq!(inherited_nic(None, &devices), None);
    }
}
