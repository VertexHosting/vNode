use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    BlueprintReference, Error, ResolvedApplication, invalid,
    resolved::{absolute, env_key, safe_path, shell, timeout, valid_identifier},
};

pub const FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub blueprint: Blueprint,
    pub environment: Option<Environment>,
    pub requirements: Option<Requirements>,
    pub installation: Option<Installation>,
    pub application: Option<Application>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, Variable>,
    pub network: Option<Network>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blueprint {
    pub format: u32,
    pub identifier: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub icon: Option<String>,
    pub readme: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub image: String,
    pub architecture: Option<String>,
    pub instance_type: Option<InstanceType>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstanceType {
    Container,
    VirtualMachine,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    pub memory_mib: Option<u32>,
    pub storage_mib: Option<u64>,
    pub vcpus: Option<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    pub script: String,
    #[serde(default = "shell")]
    pub shell: String,
    #[serde(default = "timeout")]
    pub timeout: u32,
    #[serde(default)]
    pub assets: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Application {
    pub name: String,
    pub executable: String,
    #[serde(default)]
    pub arguments: Vec<String>,
    pub working_directory: String,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    pub stop_command: Option<String>,
    #[serde(default)]
    pub start_automatically: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub kind: VariableType,
    pub default: Option<Value>,
    #[serde(default = "editable")]
    pub editable: bool,
    pub min: Option<i64>,
    pub max: Option<i64>,
    #[serde(default)]
    pub choices: Vec<Value>,
}

fn editable() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VariableType {
    String,
    Integer,
    Boolean,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    String(String),
    Integer(i64),
    Boolean(bool),
}

impl Value {
    pub fn from_input(kind: VariableType, raw: &str) -> Result<Self, Error> {
        match kind {
            VariableType::String => Ok(Self::String(raw.into())),
            VariableType::Integer => raw
                .parse()
                .map(Self::Integer)
                .map_err(|_| invalid("Expected an integer")),
            VariableType::Boolean => raw
                .parse()
                .map(Self::Boolean)
                .map_err(|_| invalid("Expected true or false")),
        }
    }

    fn as_text(&self) -> String {
        match self {
            Self::String(value) => value.clone(),
            Self::Integer(value) => value.to_string(),
            Self::Boolean(value) => value.to_string(),
        }
    }
}

impl Variable {
    fn accepts_type_and_range(&self, value: &Value) -> bool {
        match (self.kind, value) {
            (VariableType::String, Value::String(value)) => {
                value.len() <= 4096 && !value.contains('\0')
            }
            (VariableType::Integer, Value::Integer(value)) => {
                self.min.is_none_or(|min| *value >= min) && self.max.is_none_or(|max| *value <= max)
            }
            (VariableType::Boolean, Value::Boolean(_)) => true,
            _ => false,
        }
    }

    fn accepts(&self, value: &Value) -> bool {
        self.accepts_type_and_range(value)
            && (self.choices.is_empty() || self.choices.contains(value))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    #[serde(default)]
    pub ports: Vec<Port>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Port {
    pub name: String,
    pub port: u16,
    pub protocol: Protocol,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, Error> {
        #[derive(Deserialize)]
        struct Header {
            blueprint: Format,
        }
        #[derive(Deserialize)]
        struct Format {
            format: u32,
        }
        let header: Header = toml::from_str(text)?;
        if header.blueprint.format != FORMAT_VERSION {
            return Err(Error::Version(header.blueprint.format));
        }
        let manifest: Self = toml::from_str(text)?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn to_toml(&self) -> Result<String, Error> {
        self.validate()?;
        Ok(toml::to_string_pretty(self)?)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.blueprint.format != FORMAT_VERSION {
            return Err(Error::Version(self.blueprint.format));
        }
        if !valid_identifier(&self.blueprint.identifier)
            || !label(&self.blueprint.name, 100)
            || !label(&self.blueprint.version, 64)
        {
            return Err(invalid("Invalid blueprint identifier, name or version"));
        }
        if let Some(environment) = &self.environment
            && (!label(&environment.image, 128)
                || environment
                    .architecture
                    .as_ref()
                    .is_some_and(|arch| !label(arch, 32)))
        {
            return Err(invalid("Invalid environment image or architecture"));
        }
        if let Some(requirements) = &self.requirements
            && (requirements.memory_mib == Some(0)
                || requirements.storage_mib == Some(0)
                || requirements.vcpus == Some(0))
        {
            return Err(invalid("Resource requirements must be positive"));
        }
        if self.variables.len() > 128 {
            return Err(invalid("Too many variables"));
        }
        for (key, variable) in &self.variables {
            if !env_key(key)
                || key.starts_with("VNODE_")
                || !label(&variable.name, 100)
                || (!matches!(variable.kind, VariableType::Integer)
                    && (variable.min.is_some() || variable.max.is_some()))
                || variable
                    .min
                    .zip(variable.max)
                    .is_some_and(|(min, max)| min > max)
                || (!variable.editable && variable.default.is_none())
                || variable
                    .choices
                    .iter()
                    .any(|value| !variable.accepts_type_and_range(value))
                || variable
                    .default
                    .as_ref()
                    .is_some_and(|value| !variable.accepts(value))
            {
                return Err(invalid(format!("Invalid variable definition {key}")));
            }
        }
        let variables = self
            .variables
            .keys()
            .map(|key| (key.clone(), String::from("value")))
            .collect();
        if let Some(installation) = &self.installation {
            if !absolute(&installation.shell)
                || !(1..=3600).contains(&installation.timeout)
                || !installation.script.starts_with("Scripts/")
                || !safe_path(&installation.script)
            {
                return Err(invalid(
                    "Invalid installation shell, timeout or script reference",
                ));
            }
            if installation.assets.iter().collect::<BTreeSet<_>>().len()
                != installation.assets.len()
            {
                return Err(invalid("Duplicate installation asset reference"));
            }
            if installation
                .environment
                .keys()
                .any(|key| key.starts_with("VNODE_") || self.variables.contains_key(key))
            {
                return Err(invalid(
                    "Installation environment keys cannot use VNODE_ or duplicate variables",
                ));
            }
            expand_env(&installation.environment, &variables)?;
        }
        for path in self.references() {
            if !safe_path(path) || path == "Blueprint.toml" {
                return Err(invalid(format!("Invalid package reference {path:?}")));
            }
        }
        for resource in [&self.blueprint.icon, &self.blueprint.readme]
            .into_iter()
            .flatten()
        {
            if !resource.starts_with("Resources/") {
                return Err(invalid(
                    "Icon and README references must be under Resources/",
                ));
            }
        }
        if let Some(application) = &self.application {
            if !label(&application.name, 100)
                || application.executable.trim().is_empty()
                || !absolute(&application.working_directory)
            {
                return Err(invalid(
                    "Invalid application name, executable or working directory",
                ));
            }
            application.resolve(&variables)?;
        }
        if let Some(network) = &self.network {
            let mut ports = BTreeSet::new();
            for entry in &network.ports {
                if entry.port == 0
                    || !label(&entry.name, 100)
                    || !ports.insert((entry.port, entry.protocol))
                {
                    return Err(invalid("Invalid or duplicate network port"));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn reference(&self) -> BlueprintReference {
        BlueprintReference {
            identifier: self.blueprint.identifier.clone(),
            version: self.blueprint.version.clone(),
        }
    }

    pub fn references(&self) -> impl Iterator<Item = &str> {
        self.blueprint
            .icon
            .iter()
            .chain(self.blueprint.readme.iter())
            .map(String::as_str)
            .chain(self.installation.iter().flat_map(|installation| {
                std::iter::once(installation.script.as_str())
                    .chain(installation.assets.iter().map(String::as_str))
            }))
    }

    pub(crate) fn values(
        &self,
        supplied: &BTreeMap<String, Value>,
    ) -> Result<BTreeMap<String, String>, Error> {
        if let Some(key) = supplied
            .keys()
            .find(|key| !self.variables.contains_key(*key))
        {
            return Err(invalid(format!("Unknown variable {key}")));
        }
        self.variables
            .iter()
            .map(|(key, variable)| {
                if supplied.contains_key(key) && !variable.editable {
                    return Err(invalid(format!("Variable {key} is read-only")));
                }
                let value = supplied
                    .get(key)
                    .or(variable.default.as_ref())
                    .ok_or_else(|| invalid(format!("Missing required variable {key}")))?;
                if !variable.accepts(value) {
                    return Err(invalid(format!("Invalid value for variable {key}")));
                }
                Ok((key.clone(), value.as_text()))
            })
            .collect()
    }
}

impl Application {
    pub(crate) fn resolve(
        &self,
        variables: &BTreeMap<String, String>,
    ) -> Result<ResolvedApplication, Error> {
        Ok(ResolvedApplication {
            name: self.name.clone(),
            command: expand(&self.executable, variables)?,
            args: self
                .arguments
                .iter()
                .map(|argument| expand(argument, variables))
                .collect::<Result<_, _>>()?,
            working_directory: expand(&self.working_directory, variables)?,
            environment: expand_env(&self.environment, variables)?,
            stop_command: self
                .stop_command
                .as_ref()
                .map(|text| expand(text, variables))
                .transpose()?,
            start_automatically: self.start_automatically,
        })
    }
}

fn label(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

pub(crate) fn expand_env(
    env: &BTreeMap<String, String>,
    variables: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, Error> {
    env.iter()
        .map(|(key, value)| {
            if !env_key(key) {
                return Err(invalid(format!("Invalid environment key {key:?}")));
            }
            Ok((key.clone(), expand(value, variables)?))
        })
        .collect()
}

fn expand(text: &str, variables: &BTreeMap<String, String>) -> Result<String, Error> {
    let mut expanded = String::new();
    let mut remaining = text;
    while let Some((before, after)) = remaining.split_once("${") {
        expanded.push_str(before);
        let (key, rest) = after
            .split_once('}')
            .ok_or_else(|| invalid("Unclosed variable placeholder"))?;
        let value = variables
            .get(key)
            .ok_or_else(|| invalid(format!("Unknown variable placeholder {key:?}")))?;
        expanded.push_str(value);
        if expanded.len() > 8192 {
            return Err(invalid("Expanded value exceeds 8 KiB"));
        }
        remaining = rest;
    }
    expanded.push_str(remaining);
    if expanded.len() > 8192 || expanded.contains('\0') {
        return Err(invalid("Invalid expanded value"));
    }
    Ok(expanded)
}
