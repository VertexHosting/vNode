use std::sync::Arc;
use crate::env::Env;

pub mod env;
pub mod doctor;
mod host_checks;
pub mod services;
mod types;

pub use services::Services;

pub struct AppState {
    pub env: Arc<Env>,
    pub services: Services,
}

impl AppState {
    pub fn new(
        env: Arc<Env>,
        services: Services,
    ) -> Self {
        Self {
            env,
            services,
        }
    }
}
