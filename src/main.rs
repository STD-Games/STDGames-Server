//! `stdgames-server`: reads its settings, then serves the metadata API, the
//! CDN and (with `--config-dir`) the launcher configs.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use stdgames_server::clients::{ApiClients, Credentials, Lang};
use stdgames_server::config::{ConfigStore, RELOAD_EVERY};
use stdgames_server::{AppState, router};
use tokio::net::TcpListener;
use tracing::{error, info};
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
    lang: Lang,
    /// Launcher configs to serve under `/v1/config/` (`games/`, `clients/`, `defaults/`,
    /// `emulators/`), rescanned every 2 s. Without it, those routes answer 404.
    #[arg(long, env = "STDG_SERVER_CONFIG_DIR")]
    config_dir: Option<PathBuf>,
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
    let clients = ApiClients::new(&args.resources, credentials, args.lang)
        .context("building HTTP clients")?;
    let mut state = AppState::new(clients);
    let mut reload = None;
    if let Some(dir) = &args.config_dir {
        let store = ConfigStore::open(dir)
            .await
            .with_context(|| format!("reading config dir {}", dir.display()))?;
        info!(
            "serving configs from {} ({} files)",
            dir.display(),
            store.index().files().count()
        );
        reload = Some(tokio::spawn(store.clone().reload_loop(RELOAD_EVERY)));
        state = state.with_config(store);
    }
    let app = router(state, &args.resources);

    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    info!(
        "listening on {}, serving {}",
        args.listen,
        args.resources.display()
    );
    let served = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("serving HTTP");

    if let Some(reload) = reload {
        reload.abort();
        match reload.await {
            Err(e) if e.is_panic() => error!("config reload task panicked: {e}"),
            // Cancelled by the abort above; the loop never returns by itself.
            Ok(()) | Err(_) => {}
        }
    }
    served
}

/// Resolves on Ctrl-C or, on Unix, `SIGTERM` (what `docker stop` sends).
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!("cannot listen for Ctrl-C: {e}");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(e) => {
                error!("cannot listen for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    info!("shutting down");
}
