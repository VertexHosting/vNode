use crate::error::DbError;
use crate::Instance;
use crate::repositories::instances::InstanceRepository;

pub struct TursoInstanceRepository {
    db: turso::Connection,
}

impl TursoInstanceRepository {
    pub fn new(db: turso::Connection) -> Self {
        Self { db }
    }
}

#[async_trait::async_trait]
impl InstanceRepository for TursoInstanceRepository {
    async fn get_instance(&self, id: &str) -> Result<Option<Instance>, DbError> {
        todo!();
    }
}