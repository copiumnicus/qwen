//! Command-line entry point for the Responses shim.

use std::{net::SocketAddr, time::Duration};

use clap::Parser;
use qwen_responses_shim::{AppState, app};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

/// Command-line configuration.
#[derive(Debug, Parser)]
#[command(name = "qwen-responses-shim", version, about)]
struct Args {
    /// Address the shim listens on.
    #[arg(long, env = "SHIM_LISTEN", default_value = "0.0.0.0:8787")]
    listen: SocketAddr,

    /// Chat-completions base URL, including the `/v1` suffix.
    #[arg(long, env = "SHIM_BACKEND_URL", default_value = "http://127.0.0.1:8001/v1")]
    backend_url: String,

    /// Bearer token sent to the backend, when it requires one.
    #[arg(long, env = "SHIM_BACKEND_API_KEY")]
    backend_api_key: Option<String>,

    /// Replaces the model identifier from the request.
    #[arg(long, env = "SHIM_MODEL")]
    model: Option<String>,

    /// Seconds to wait for the backend to send its first byte.
    #[arg(long, env = "SHIM_CONNECT_TIMEOUT_SECS", default_value_t = 30)]
    connect_timeout_secs: u64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("qwen_responses_shim=info")),
        )
        .init();

    let args = Args::parse();
    let state = AppState::new(
        &args.backend_url,
        args.backend_api_key,
        args.model,
        Duration::from_secs(args.connect_timeout_secs),
    )?;

    let listener = TcpListener::bind(args.listen).await?;
    tracing::info!(
        listen = %args.listen,
        backend = %state.backend_url,
        model = state.model.as_deref().unwrap_or("<from request>"),
        "serving the Responses API"
    );
    axum::serve(listener, app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::warn!(%error, "could not install the shutdown handler");
    }
}
