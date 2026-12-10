pub mod ascii;

use std::sync::Arc;
use indicatif::ProgressStyle;
use tracing_indicatif::{span_ext::IndicatifSpanExt, IndicatifLayer};
use tracing_subscriber::{util::SubscriberInitExt, layer::SubscriberExt};
use crate::ascii::make_ascii_rand;

pub const VNODE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[tokio::main]
async fn main() {
    // Initialize status bar library
    let layer = IndicatifLayer::new()
        .with_progress_style(
            ProgressStyle::with_template("{spinner} {span_name}")
                .unwrap(),
        );
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(layer.get_stderr_writer()),
        )
        .with(layer)
        .init();

    let span = tracing::info_span!("Starting vNode");
    span.pb_set_style(
        &ProgressStyle::with_template(
            "{spinner} [{bar:30.cyan/white}] {pos}/{len} {msg}"
        ).expect("Invalid progress template")
    );
    // Number of startup tasks
    span.pb_set_length(3);
    span.pb_start();

    // 1. Load environment
    span.pb_set_message("Loading environment variables");
    let env = Arc::new(
        match vnode_core::env::Env::load() {
            Ok(env) => env,
            Err(err) => {
                drop(span);
                tracing::error!(?err, "Failed to load environment variables");
                std::process::exit(1);
            }
        }
    );
    span.pb_inc(1);

    // 2. Connect to Incus
    span.pb_set_message("Connecting to Incus");
    let incus = match vnode_incus::IncusClient::connect(
        &env.incus_socket_path,
    ).await {
        Ok(incus) => incus,
        Err(err) => {
            drop(span);
            tracing::error!(?err, "Failed to connect to Incus");
            std::process::exit(1);
        }
    };
    span.pb_inc(1);

    // 3. Initialize DB connection
    span.pb_set_message("Connecting to the database");
    let db = match vnode_db::connect(
        vnode_db::DatabaseDriver::Turso,
        &env.db_dsn,
    ).await {
        Ok(db) => db,
        Err(err) => {
            drop(span);
            tracing::error!(?err, "Failed to connect to the database");
            std::process::exit(1);
        }
    };
    span.pb_inc(1);

    // Construct AppState
    let state = Arc::new(
        vnode_core::AppState::new(
            env.clone(),
            incus,
            db,
        ),
    );

    drop(span);
    println!("{}", make_ascii_rand());
    tracing::info!("Initialization finished");

    // Start the API
    // omg RustRover I'm aware that http is not secure there's NO NEED TO GIVE ME A WARNING TELLING ME TO REPLACE IT WITH HTTPS I DON'T NEED HTTPS HERE IT LITERALLY WOULDN'T MAKE ANY SENSE OH MY GOD AND NOW IT'S GIVING ME PUNCTUATION WARNINGS
    let protocol = "http";
    // but yeah that ^^ is a workaround bcs if u type "http://" it'll give u a warning, so I needed to split it omg I do not need a comma there after "warning" okay I don't use commas
    if let Err(err) = vnode_api::serve(
        state,
        &env.api_host,
        Some(&format!("vNode API listening on {}://{}", protocol, env.api_host))
    ).await {
        tracing::error!(?err, "Failed to start the vNode API");
        std::process::exit(1);
    }
}
