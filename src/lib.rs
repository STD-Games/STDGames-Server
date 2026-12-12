//! Metadata and CDN server for the `STDGames` launcher.
//!
//! The launcher posts the games it shows; the server fetches their metadata
//! from Steam or IGDB, downloads the images into a resources dir, caches the
//! result as `data.json` and serves the files under `/cdn/`.
//!
//! # Example
//!
//! ```
//! use stdgames_server::clients::{ApiClients, Credentials};
//! use stdgames_server::{AppState, router};
//!
//! let credentials = Credentials::new("igdb-id", "igdb-secret", "steam-key");
//! // No network call here: IGDB logs in on the first request.
//! let clients = ApiClients::new("resources", credentials, "french")?;
//! let app = router(AppState::new(clients, "french"), "resources".as_ref());
//! # drop(app);
//! # Ok::<(), stdgames_server::clients::ClientError>(())
//! ```
//!
//! # Features
//!
//! - `youtube` (default): download IGDB trailers (hosted on `YouTube`) with
//!   `rusty_ytdl`. Without it, IGDB games list no movies.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::response::Json;
use axum::routing::{get, post};
use tokio::task::JoinSet;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;
use tracing::{info, warn};

pub mod clients;
mod locks;

use crate::clients::{ApiClient, ApiClients, ErrorChain, GameMetadata};

/// Shared state of the HTTP handlers.
#[derive(Debug, Clone)]
pub struct AppState {
    clients: Arc<ApiClients>,
    lang: Arc<str>,
}

impl AppState {
    /// Wraps the clients; `lang` is the language of the returned texts.
    pub fn new(clients: ApiClients, lang: impl Into<Arc<str>>) -> Self {
        Self {
            clients: Arc::new(clients),
            lang: lang.into(),
        }
    }
}

/// Builds the HTTP router.
///
/// - `POST /v1/data`: metadata for a set of games.
/// - `POST /api/data`: deprecated alias of `/v1/data`, kept for old clients;
///   it will be removed once the launcher uses `/v1/`.
/// - `GET /cdn/<path>`: files under `resources`.
/// - `GET /healthz`: `ok`, for container health checks.
pub fn router(state: AppState, resources: &Path) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .nest_service("/cdn/", ServeDir::new(resources))
        .route("/v1/data", post(data))
        .route("/api/data", post(data))
        .route("/healthz", get(healthz))
        .with_state(state)
        .layer(cors)
}

/// Returns the metadata of each requested game, keyed like the request.
/// Games are fetched in parallel; those that fail are logged and left out.
async fn data(
    State(state): State<AppState>,
    Json(body): Json<HashMap<String, ApiClient>>,
) -> Json<HashMap<String, GameMetadata>> {
    info!("data request for {} games", body.len());

    // Dropping the set (client gone) aborts the fetches; the cache stays
    // consistent since `data.json` is written last, in one rename.
    let mut tasks = JoinSet::new();
    for (name, client) in body {
        let state = state.clone();
        tasks.spawn(async move {
            let fetched = match client.game_id() {
                Ok(game) => state.clients.fetch_game_metadata(game, &state.lang).await,
                Err(e) => Err(e),
            };
            if let Err(e) = &fetched {
                warn!(
                    game = %name,
                    client = %client.client,
                    id = client.id,
                    error = %ErrorChain(e),
                    "metadata fetch failed"
                );
            }
            (name, fetched.ok())
        });
    }

    let mut metadata = HashMap::new();
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok((name, Some(data))) => {
                metadata.insert(name, data);
            }
            // Already logged by the task.
            Ok((_, None)) => {}
            Err(e) => warn!(error = %ErrorChain(&e), "metadata task failed"),
        }
    }
    Json(metadata)
}

/// Liveness probe: answers as long as the server serves requests.
async fn healthz() -> &'static str {
    "ok"
}
