use serde::{Serialize, Deserialize};

#[derive(Serialize)]
pub enum InstanceType {
    #[serde(rename = "container")]
    Container,

    #[serde(rename = "virtual-machine")]
    VirtualMachine,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Architecture {
    I686,
    X86_64,
    Armv6l,
    Armv7l,
    Armv8l,
    Aarch64,
    Ppc,
    Ppc64,
    Ppc64le,
    S390x,
    Mips,
    Mips64,
    Riscv32,
    Riscv64,
    Loongarch64,
}

#[derive(Serialize)]
pub struct InstanceSource {
    #[serde(rename = "type")]
    pub kind: String,
    pub alias: String,
    pub server: String,
    pub protocol: String,
    pub mode: String,
    pub certificate: String,
    pub allow_inconsistent: bool,
}

pub const DEFAULT_SERVER_URL: &str = "https://images.linuxcontainers.org";

impl InstanceSource {
    pub fn image(alias: &str) -> Self {
        Self {
            kind: "image".into(),
            alias: alias.into(),
            server: DEFAULT_SERVER_URL.into(),
            protocol: "simplestreams".into(),
            mode: "pull".into(),
            certificate: "".into(),
            allow_inconsistent: false,
        }
    }

    pub fn image_with_server(alias: &str, server: Option<&str>) -> Self {
        Self {
            kind: "image".into(),
            alias: alias.into(),
            server: server
                .unwrap_or("https://images.linuxcontainers.org")
                .into(),
            protocol: "simplestreams".into(),
            mode: "pull".into(),
            certificate: "".into(),
            allow_inconsistent: false,
        }
    }
}

#[derive(Deserialize, Debug)]
pub struct ErrorResponse {
    pub error: String,
    pub error_code: u16,
    pub r#type: String,
}