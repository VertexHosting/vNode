use std::collections::HashMap;

use serde::{Deserialize, Deserializer};
use vnode_incus::{InstanceRequestError, ProfileDevices};

use super::{InstanceActionError as Error, InstanceService};
use crate::services::stats::bytes;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourcePatch {
    #[serde(default, deserialize_with = "present")]
    pub cpu: Option<u16>,
    #[serde(default, deserialize_with = "present")]
    pub memory_mib: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub disk_mib: Option<u64>,
}

// Omitted fields are unchanged. Explicit null must not silently skip an update.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

const MIB: u64 = 1 << 20;

impl ResourcePatch {
    fn validate(&self) -> Result<(), Error> {
        if self.cpu.is_none() && self.memory_mib.is_none() && self.disk_mib.is_none() {
            return Err(Error::InvalidInput("Specify cpu, memory_mib or disk_mib"));
        }
        if self.cpu == Some(0)
            || [self.memory_mib, self.disk_mib]
                .into_iter()
                .flatten()
                .any(|v| v == 0 || v > i64::MAX as u64 / MIB)
        {
            return Err(Error::InvalidInput(
                "Resource limits must be positive and fit in the supported range",
            ));
        }
        Ok(())
    }
}

fn grow_root(devices: &ProfileDevices, mib: u64) -> Result<ProfileDevices, Error> {
    let mut roots = devices.iter().filter(|(_, device)| {
        device.get("type").is_some_and(|v| v == "disk")
            && device.get("path").is_some_and(|v| v == "/")
    });
    let (key, root) = roots
        .next()
        .filter(|_| roots.next().is_none())
        .ok_or(Error::ResourceConflict("Expected exactly one root disk"))?;
    let current = root
        .get("size")
        .and_then(|size| bytes(size, None))
        .filter(|n| *n > 0)
        .ok_or(Error::ResourceConflict(
            "Cannot safely resize a root disk without a known size limit",
        ))?;
    let requested = mib * MIB;
    if requested < current {
        return Err(Error::ResourceConflict(
            "Root disks can only grow. Request at least the current size",
        ));
    }
    if requested == current {
        return Ok(ProfileDevices::new());
    }
    let mut disk = root.clone();
    disk.insert("size".into(), format!("{mib}MiB"));
    Ok(ProfileDevices::from([(key.clone(), disk)]))
}

impl InstanceService {
    pub async fn update_resources(&self, id: &str, patch: ResourcePatch) -> Result<(), Error> {
        patch.validate()?;
        let _guard = self.idle_installation(id).await?;
        let name = self.action_target(id).await?;
        let (details, etag) = self
            .incus
            .instance_details_with_etag(&name)
            .await?
            .ok_or(Error::NotFound)?;
        let mut config = HashMap::new();
        if let Some(cpu) = patch.cpu {
            config.insert("limits.cpu".into(), cpu.to_string());
        }
        if let Some(memory) = patch.memory_mib {
            config.insert("limits.memory".into(), format!("{memory}MiB"));
        }
        let devices = match patch.disk_mib {
            Some(mib) => grow_root(
                &details
                    .expanded_devices
                    .or(details.devices)
                    .unwrap_or_default(),
                mib,
            )?,
            None => ProfileDevices::new(),
        };
        if config.is_empty() && devices.is_empty() {
            return Ok(());
        }
        self.incus
            .patch_instance(&name, &etag, config, devices)
            .await
            .map_err(|error| {
                tracing::warn!(instance_id = id, %error, "Incus resource update failed");
                match error {
                    e if e.is_not_found() => Error::NotFound,
                    e if e.is_conflict() => Error::ResourceConflict(
                        "Instance configuration changed. Refresh details and retry",
                    ),
                    InstanceRequestError::Rejected { message, .. }
                        if message.contains("Cannot increase memory size beyond boot time size") =>
                        Error::ResourceConflict("Stop the VM before increasing memory above its boot-time limit"),
                    InstanceRequestError::OperationFailed(_) => Error::ResourceConflict(
                        "Resize failed. Check capacity and storage support or try with the instance stopped",
                    ),
                    InstanceRequestError::Rejected { status, .. } if status.is_client_error() =>
                        Error::ResourceConflict("Incus rejected these limits for the current instance"),
                    other => Error::Incus(other),
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_preserves_root_properties_and_ignores_other_disks() {
        let devices = serde_json::from_str::<ProfileDevices>(
            r#"{
            "os":{"type":"disk","path":"/","pool":"local","size":"2GiB","limits.read":"5MB"},
            "data":{"type":"disk","path":"/data","size":"1GiB"}
        }"#,
        )
        .unwrap();
        assert!(grow_root(&devices, 2047).is_err());
        assert!(grow_root(&devices, 2048).unwrap().is_empty());
        let patch = grow_root(&devices, 2049).unwrap();
        assert_eq!(patch.len(), 1);
        let mut expected = devices["os"].clone();
        expected.insert("size".into(), "2049MiB".into());
        assert_eq!(patch["os"], expected);
    }

    #[test]
    fn reject_unknown_or_ambiguous_size() {
        let mut devices = ProfileDevices::new();
        assert!(grow_root(&devices, 1).is_err());
        let disk = HashMap::from([("type".into(), "disk".into()), ("path".into(), "/".into())]);
        devices.insert("root".into(), disk.clone());
        assert!(grow_root(&devices, 1).is_err());
        for size in ["0", "unknown", "50%", "18446744073709551615GiB"] {
            devices
                .get_mut("root")
                .unwrap()
                .insert("size".into(), size.into());
            assert!(grow_root(&devices, 1).is_err());
        }
        devices
            .get_mut("root")
            .unwrap()
            .insert("size".into(), "1MB".into());
        assert!(grow_root(&devices, 1).is_ok());
        devices.insert("other".into(), devices["root"].clone());
        assert!(grow_root(&devices, 1).is_err());
    }
}
