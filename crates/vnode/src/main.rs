#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

     let incus =
         match vnode_incus::IncusClient::connect("/var/lib/incus/unix.socket").await {
         Ok(incus) => incus,
         Err(err) => {
             tracing::error!(?err, "Failed to connect to Incus");
             std::process::exit(1);
         }
    };
}
