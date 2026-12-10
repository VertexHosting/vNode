use crate::repositories::*;

pub struct Repository {
    pub instances: Box<dyn instances::InstanceRepository>,
}