use serde::Deserialize;

#[derive(Copy, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseDriver {
    Turso,
}

pub struct Instance {
    pub id: String,
    pub name: String,
}