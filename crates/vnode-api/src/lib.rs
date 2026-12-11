use std::net::SocketAddr;
use std::sync::Arc;
use vnode_core::AppState;

pub mod routes;
mod res_codes;
mod res_type;
mod http;
mod middleware;

pub async fn serve(
    state: Arc<AppState>,
    addr: &str,
    log_msg: Option<&str>,
) -> Result<(), std::io::Error> {
    let app = routes::routes(state);

    let listener = tokio::net::TcpListener::bind(addr).await?;

    if let Some(log) = log_msg {
        tracing::info!("{}", log);
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    ).await
}