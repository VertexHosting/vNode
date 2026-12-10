use std::sync::Arc;
use vnode_core::AppState;

pub mod routes;
mod res_codes;
mod res_type;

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
    axum::serve(listener, app).await
}