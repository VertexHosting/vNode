use std::sync::Arc;
use vnode_db::repository::Repository;
use vnode_incus::IncusClient;
use crate::env::Env;

pub mod env;

pub struct AppState {
    pub env: Arc<Env>,
    pub incus: IncusClient,
    pub db: Repository,
}

impl AppState {
    pub fn new(
        env: Arc<Env>,
        incus: IncusClient,
        db: Repository,
    ) -> Self {
        Self {
            env,
            incus,
            db,
        }
    }
}