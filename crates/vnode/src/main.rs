pub mod ascii;

use crate::ascii::make_ascii_rand;
use indicatif::ProgressStyle;
use nanoid::nanoid;
use std::sync::Arc;
use tracing_indicatif::{IndicatifLayer, span_ext::IndicatifSpanExt};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

pub const VNODE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[tokio::main]
async fn main() {
    match vnode_ctl::dispatch(std::env::args_os().skip(1)).await {
        Ok(true) => return,
        Ok(false) => {}
        Err(error) => {
            eprintln!("vNode: {error}");
            std::process::exit(1);
        }
    }

    // Initialize status bar library
    let layer = IndicatifLayer::new()
        .with_progress_style(ProgressStyle::with_template("{spinner} {span_name}").unwrap());
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("vnode_startup=info".parse().unwrap()),
        )
        .with(tracing_subscriber::fmt::layer().with_writer(layer.get_stderr_writer()))
        .with(layer)
        .init();

    let span = tracing::info_span!(target: "vnode_startup", "Starting vNode");
    span.pb_set_style(
        &ProgressStyle::with_template("{spinner} [{bar:30.cyan/white}] {pos}/{len} {msg}")
            .expect("Invalid progress template"),
    );
    span.pb_set_length(7);
    span.pb_start();

    // Load environment
    span.pb_set_message("Loading environment variables");
    let mut env = match vnode_core::env::Env::load() {
        Ok(env) => env,
        Err(err) => {
            drop(span);
            tracing::error!(?err, "Failed to load environment variables");
            std::process::exit(1);
        }
    };
    span.pb_inc(1);
    if env.vnode_doctor {
        span.pb_set_message("Checking startup requirements");
        if vnode_core::doctor::preflight(&env).await.is_err() {
            drop(span);
            std::process::exit(1);
        }
        span.pb_inc(1);
    } else {
        span.pb_set_length(5);
    }

    // Check if the API_TOKEN is empty
    if env.api_token.is_none() {
        if let Err(err) = env.save_generated_api_token(nanoid!(64)) {
            drop(span);
            tracing::error!(?err, "Failed to write API_TOKEN to .env file");
            std::process::exit(1);
        }

        tracing::info!("Automatically generated API_TOKEN and stored it in .env")
    }

    if let Some(token) = &env.api_token
        && token.is_empty()
    {
        drop(span);
        tracing::error!(
            "The API_TOKEN environment variable is empty, \
        set it or remove the API_TOKEN= key from .env to automatically generate a token"
        );
        std::process::exit(1);
    }
    let env = Arc::new(env);

    // Connect to Incus
    span.pb_set_message("Connecting to Incus");
    let incus = match vnode_incus::IncusClient::connect(&env.incus_socket_path).await {
        Ok(incus) => incus,
        Err(err) => {
            drop(span);
            tracing::error!(?err, "Failed to connect to Incus");
            std::process::exit(1);
        }
    };
    span.pb_inc(1);

    // On a fresh install Services::init creates the bridge and pool.
    let probe_early = env.vnode_doctor && vnode_core::doctor::probe_ready(&incus, &env).await;
    let progress = |message: &str| span.pb_set_message(message);
    if probe_early {
        vnode_core::doctor::check_network(&incus, &env, progress).await;
        span.pb_inc(1);
    }

    // Initialize DB connection
    span.pb_set_message("Connecting to the database");
    let db = Arc::new(match vnode_db::connect(env.db_driver, &env.db_dsn).await {
        Ok(db) => db,
        Err(err) => {
            drop(span);
            tracing::error!(?err, "Failed to connect to the database");
            std::process::exit(1);
        }
    });

    // Run migrations
    span.pb_set_message("Running migrations");
    if let Err(err) = db.migrations.migrate().await {
        drop(span);
        tracing::error!(?err, "Failed to run migrations");
        std::process::exit(1);
    };
    span.pb_inc(1);

    span.pb_set_message("Preparing storage and networking");
    let services = match vnode_core::Services::init(incus, db, &env).await {
        Ok(services) => services,
        Err(error) => {
            drop(span);
            tracing::error!(%error, "Failed to initialize services");
            std::process::exit(1);
        }
    };

    span.pb_inc(1);
    if env.vnode_doctor && !probe_early {
        vnode_core::doctor::check_network(&services.instances.incus, &env, progress).await;
        span.pb_inc(1);
    }

    span.pb_set_message("Starting background services");
    let state = Arc::new(vnode_core::AppState::new(env.clone(), services));

    tokio::spawn(state.services.instances.clone().track_installations());
    tokio::spawn(state.services.networking.clone().track());
    let tracker_state = state.clone();
    let _provisioning_tracker = tokio::spawn(async move {
        tracker_state.services.instances.track_provisioning().await;
    });

    span.pb_inc(1);
    drop(span);
    println!("{}", make_ascii_rand());
    println!("vNode, made with HATE 💢 and agony by Adrian - https://adr-ian.dev");
    println!("yeah i need the credit okay so what lemme have it okay 🫰");

    // Start the API
    // omg RustRover I'm aware that http is not secure there's NO NEED TO GIVE ME A WARNING TELLING ME TO REPLACE IT WITH HTTPS I DON'T NEED HTTPS HERE IT LITERALLY WOULDN'T MAKE ANY SENSE OH MY GOD AND NOW IT'S GIVING ME PUNCTUATION WARNINGS
    let protocol = "http";
    // but yeah that ^^ is a workaround bcs if u type "http://" it'll give u a warning, so I needed to split it ohmygod I do not need a comma there after "warning" okay I don't use commas
    if let Err(err) = vnode_api::serve(
        state,
        &env.api_host,
        Some(&format!(
            "vNode API listening on {}://{}",
            protocol, env.api_host
        )),
    )
    .await
    {
        tracing::error!(?err, "Failed to start the vNode API");
        std::process::exit(1);
    }
}
