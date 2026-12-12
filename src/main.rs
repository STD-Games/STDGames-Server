//! `stdgames-server`: reads its settings, then serves the metadata API and CDN.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use stdgames_server::clients::{ApiClients, Credentials};
use stdgames_server::{AppState, router};
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

/// Serves game metadata and images to the launcher.
///
/// API keys are read from the environment only: `IGDB_ID`, `IGDB_SECRET`, `STEAM_KEY`.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Args {
    /// Address to listen on.
    #[arg(long, env = "STDG_SERVER_LISTEN", default_value = "0.0.0.0:3000")]
    listen: SocketAddr,
    /// Directory where images and `data.json` files are cached, served at `/cdn/`.
    #[arg(long, env = "STDG_SERVER_RESOURCES", default_value = "resources")]
    resources: PathBuf,
    /// Steam language of the returned texts (English is the fallback).
    #[arg(long, env = "STDG_SERVER_LANG", default_value = "french")]
    lang: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();

    let credentials = Credentials::from_env().context("reading API keys")?;
    let clients = ApiClients::new(&args.resources, credentials, &args.lang)
        .context("building HTTP clients")?;
    let app = router(AppState::new(clients, args.lang), &args.resources);

    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    info!(
        "listening on {}, serving {}",
        args.listen,
        args.resources.display()
    );
    axum::serve(listener, app).await.context("serving HTTP")
}
