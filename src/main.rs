//! `stdgames-server`: reads its settings, then serves the metadata API, the
//! CDN, (with `--config-dir`) the launcher configs and (with an admin
//! account) the admin panel. `stdgames-server admin ...` manages the accounts.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use clap::{Parser, Subcommand};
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
    #[command(subcommand)]
    command: Option<Command>,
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
    #[cfg(feature = "admin")]
    #[command(flatten)]
    admin: AdminArgs,
}

/// Settings of the admin panel.
#[cfg(feature = "admin")]
#[derive(Debug, clap::Args)]
struct AdminArgs {
    /// Holds the admin accounts (`users.toml`). The panel is off (404) while it
    /// has none; add one with `stdgames-server admin add --name <name>`.
    #[arg(long, env = "STDG_ADMIN_DIR", default_value = "admin", global = true)]
    admin_dir: PathBuf,
    /// Where edited configs keep their previous versions (last 20 each).
    /// Default: `config-history` next to the config dir.
    #[arg(long, env = "STDG_HISTORY_DIR")]
    history_dir: Option<PathBuf>,
    /// gamefetch's base URL (`https://dl.example.org`), for the Builds and
    /// Tokens pages. Without it (and the key), those pages are hidden.
    #[arg(long, env = "STDG_GAMEFETCH_URL")]
    gamefetch_url: Option<String>,
    /// gamefetch's admin key (`GAMEFETCH_ADMIN_KEY` there). Prefer the env var.
    #[arg(long, env = "STDG_GAMEFETCH_ADMIN_KEY", hide_env_values = true)]
    gamefetch_admin_key: Option<String>,
    /// An extra PEM CA to trust for gamefetch (a games host with `tls internal`).
    #[arg(long, env = "STDG_GAMEFETCH_CA")]
    gamefetch_ca: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Manages the admin panel's accounts (in `--admin-dir`).
    #[cfg(feature = "admin")]
    #[command(subcommand)]
    Admin(stdgames_server::admin::cli::AdminCommand),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let mut args = Args::parse();
    if let Some(command) = args.command.take() {
        return run_command(command, &args).await;
    }

    let credentials = Credentials::from_env().context("reading API keys")?;
    let clients = ApiClients::new(&args.resources, credentials, args.lang.clone())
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
    #[cfg(feature = "admin")]
    {
        state = with_admin(state, &args).await?;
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
    // The peer address is the login rate limit's key when no proxy sets
    // `X-Forwarded-For`.
    let served = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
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

/// Runs a subcommand instead of the server.
#[cfg(feature = "admin")]
async fn run_command(command: Command, args: &Args) -> anyhow::Result<()> {
    match command {
        Command::Admin(command) => {
            stdgames_server::admin::cli::run(command, &args.admin.admin_dir, &mut std::io::stdout())
                .await
                .context("admin command failed")
        }
    }
}

/// There is no subcommand without the `admin` feature.
#[cfg(not(feature = "admin"))]
#[expect(
    clippy::unused_async,
    reason = "same signature as with the admin feature"
)]
async fn run_command(command: Command, _: &Args) -> anyhow::Result<()> {
    match command {}
}

/// Adds the admin panel to `state` when there is a config dir, warning
/// about half-set gamefetch settings.
#[cfg(feature = "admin")]
async fn with_admin(state: AppState, args: &Args) -> anyhow::Result<AppState> {
    use stdgames_server::admin::auth::Users;
    use stdgames_server::admin::{AdminSettings, GamefetchSettings};
    use tracing::warn;

    let admin = &args.admin;
    if args.config_dir.is_none() {
        info!("admin panel off: it needs --config-dir");
        return Ok(state);
    }
    let mut settings = AdminSettings::new(&admin.admin_dir);
    if let Some(dir) = &admin.history_dir {
        settings = settings.with_history_dir(dir);
    }
    match (&admin.gamefetch_url, &admin.gamefetch_admin_key) {
        (Some(url), Some(key)) => {
            let mut gamefetch = GamefetchSettings::new(url, key);
            if let Some(ca) = &admin.gamefetch_ca {
                gamefetch = gamefetch.with_ca(ca);
            }
            settings = settings.with_gamefetch(gamefetch);
        }
        (None, None) => info!("no gamefetch URL and admin key: Builds and Tokens pages hidden"),
        _ => warn!(
            "set both STDG_GAMEFETCH_URL and STDG_GAMEFETCH_ADMIN_KEY: Builds and Tokens pages hidden"
        ),
    }
    let accounts = Users::new(&admin.admin_dir)
        .names()
        .await
        .with_context(|| format!("reading admin accounts in {}", admin.admin_dir.display()))?;
    if accounts.is_empty() {
        info!("admin panel off until an account exists: stdgames-server admin add --name <name>");
    } else {
        info!(accounts = accounts.len(), "admin panel at /admin/");
    }
    state
        .with_admin(settings)
        .context("setting up the admin panel")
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
