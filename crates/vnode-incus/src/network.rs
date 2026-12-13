use std::{collections::BTreeMap, time::Duration};

use reqwest::{RequestBuilder, Response, StatusCode, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    BASE_URL, IncusClient, InstanceRequestError, ProfileDevices, endpoint, instance::check_response,
};

const TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Network {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub managed: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    #[serde(default)]
    pub used_by: Vec<String>,
}

#[derive(Deserialize)]
struct Metadata<T> {
    metadata: T,
}

#[derive(Deserialize)]
struct OperationReply {
    #[serde(rename = "type")]
    kind: String,
    operation: String,
}

#[derive(Deserialize)]
pub struct NetworkLease {
    pub address: String,
}

#[derive(Deserialize)]
pub struct NetworkForward {
    pub listen_address: String,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    #[serde(default)]
    pub ports: Vec<NetworkForwardPort>,
}

#[derive(Deserialize)]
pub struct NetworkForwardPort {
    pub protocol: String,
    pub listen_port: String,
}

#[derive(Deserialize)]
struct InstanceDevices {
    #[serde(default)]
    pub expanded_devices: ProfileDevices,
}

pub type Device = std::collections::HashMap<String, String>;

impl IncusClient {
    pub async fn networks(&self) -> Result<Vec<Network>, InstanceRequestError> {
        metadata(self.client.get(format!("{BASE_URL}/networks?recursion=1"))).await
    }

    pub async fn network(
        &self,
        name: &str,
    ) -> Result<Option<(Network, String)>, InstanceRequestError> {
        optional(self.client.get(endpoint("networks", name))).await
    }

    pub async fn create_bridge(
        &self,
        name: &str,
        description: &str,
        config: &BTreeMap<String, String>,
    ) -> Result<(), InstanceRequestError> {
        self.apply_mutation(
            self.client
                .post(format!("{BASE_URL}/networks"))
                .json(&json!({
                    "name": name, "description": description, "type": "bridge", "config": config,
                })),
        )
        .await
    }

    pub async fn update_bridge(
        &self,
        name: &str,
        etag: &str,
        description: &str,
        config: &BTreeMap<String, String>,
    ) -> Result<(), InstanceRequestError> {
        self.apply_mutation(
            self.client
                .put(endpoint("networks", name))
                .header(header::IF_MATCH, etag)
                .json(&json!({ "description": description, "config": config })),
        )
        .await
    }

    pub async fn delete_bridge(&self, name: &str, etag: &str) -> Result<(), InstanceRequestError> {
        self.apply_mutation(
            self.client
                .delete(endpoint("networks", name))
                .header(header::IF_MATCH, etag),
        )
        .await
    }

    pub async fn network_leases(
        &self,
        name: &str,
    ) -> Result<Vec<NetworkLease>, InstanceRequestError> {
        let mut url = endpoint("networks", name);
        url.path_segments_mut()
            .expect("Incus URL supports segments")
            .push("leases");
        metadata(self.client.get(url)).await
    }

    pub async fn network_forwards(
        &self,
        name: &str,
    ) -> Result<Vec<NetworkForward>, InstanceRequestError> {
        let mut url = endpoint("networks", name);
        url.path_segments_mut()
            .expect("Incus URL supports segments")
            .push("forwards");
        url.query_pairs_mut().append_pair("recursion", "1");
        metadata(self.client.get(url)).await
    }

    pub async fn all_instance_devices(&self) -> Result<Vec<ProfileDevices>, InstanceRequestError> {
        let instances: Vec<InstanceDevices> = metadata(self.client.get(format!(
            "{BASE_URL}/instances?recursion=1&all-projects=true"
        )))
        .await?;
        Ok(instances
            .into_iter()
            .map(|instance| instance.expanded_devices)
            .collect())
    }

    pub async fn acl(&self, name: &str) -> Result<Option<Value>, InstanceRequestError> {
        Ok(optional(self.client.get(endpoint("network-acls", name)))
            .await?
            .map(|(value, _)| value))
    }

    pub async fn create_acl(
        &self,
        name: &str,
        marker: &str,
        destinations: &str,
    ) -> Result<(), InstanceRequestError> {
        self.apply_mutation(
            self.client
                .post(format!("{BASE_URL}/network-acls"))
                .json(&json!({
                    "name": name,
                    "description": marker,
                    "ingress": [],
                    "egress": [{
                        "action": "drop", "destination": destinations, "state": "enabled",
                        "description": "Block access to host and private management addresses"
                    }]
                })),
        )
        .await
    }

    pub async fn delete_acl(&self, name: &str) -> Result<(), InstanceRequestError> {
        self.apply_mutation(self.client.delete(endpoint("network-acls", name)))
            .await
    }

    pub async fn change_instance_device(
        &self,
        instance: &str,
        key: &str,
        previous: Option<&Device>,
        next: Option<&Device>,
    ) -> Result<(), InstanceRequestError> {
        let url = endpoint("instances", instance);
        let Some((mut fields, etag)): Option<(serde_json::Map<String, Value>, String)> =
            optional(self.client.get(url.clone())).await?
        else {
            return Err(InstanceRequestError::Rejected {
                status: StatusCode::NOT_FOUND,
                message: "Instance not found".into(),
            });
        };
        let mut devices: ProfileDevices =
            serde_json::from_value(fields.remove("devices").unwrap_or_else(|| json!({})))
                .map_err(|error| InstanceRequestError::OperationFailed(error.to_string()))?;
        if devices.get(key) != previous {
            return Err(InstanceRequestError::Rejected {
                status: StatusCode::CONFLICT,
                message: "Instance device changed externally".into(),
            });
        }
        match next {
            Some(device) => {
                devices.insert(key.into(), device.clone());
            }
            None => {
                devices.remove(key);
            }
        }
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "architecture" | "config" | "description" | "ephemeral" | "profiles" | "stateful"
            )
        });
        fields.insert("devices".into(), json!(devices));
        self.apply_mutation(
            self.client
                .put(url)
                .header(header::IF_MATCH, etag)
                .json(&fields),
        )
        .await
    }

    pub(crate) async fn apply_mutation(
        &self,
        request: RequestBuilder,
    ) -> Result<(), InstanceRequestError> {
        let response = response(request).await?;
        if response.status() == StatusCode::NO_CONTENT {
            return Ok(());
        }
        let reply: OperationReply = response.json().await?;
        if reply.kind == "async" {
            let id = reply
                .operation
                .split('/')
                .next_back()
                .filter(|id| !id.is_empty())
                .ok_or(InstanceRequestError::MissingOperation)?;
            self.wait_for_operation(id).await?;
        }
        Ok(())
    }
}

async fn response(request: RequestBuilder) -> Result<Response, InstanceRequestError> {
    check_response(request.timeout(TIMEOUT).send().await?).await
}

async fn metadata<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, InstanceRequestError> {
    Ok(response(request)
        .await?
        .json::<Metadata<T>>()
        .await?
        .metadata)
}

async fn optional<T: DeserializeOwned>(
    request: RequestBuilder,
) -> Result<Option<(T, String)>, InstanceRequestError> {
    let reply = request.timeout(TIMEOUT).send().await?;
    if reply.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let reply = check_response(reply).await?;
    let etag = reply
        .headers()
        .get(header::ETAG)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    Ok(Some((reply.json::<Metadata<T>>().await?.metadata, etag)))
}
