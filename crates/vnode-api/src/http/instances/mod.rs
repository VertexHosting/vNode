pub(crate) mod applications;
pub mod create;
mod exec;
pub(crate) mod installation;
mod terminal;
pub use terminal::instance_terminal;
mod get;
mod lifecycle;

pub use create::create_instance;
pub use exec::{execute_instance, instance_logs};
pub use get::get_instance;
pub use lifecycle::{
    delete_instance, force_stop_instance, instance_details, start_instance, stop_instance,
    update_resources,
};
