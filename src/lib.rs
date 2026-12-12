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
use axum::routing::post;
use tokio::sync::Mutex;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;
use tracing::{info, warn};

pub mod clients;

use crate::clients::{ApiClient, ApiClients, ErrorChain, GameMetadata};

/// Shared state of the HTTP handlers.
#[derive(Debug, Clone)]
pub struct AppState {
    // TODO(PLAN.md phase 2): lock per (client, id), not around every request's I/O.
    clients: Arc<Mutex<ApiClients>>,
    lang: Arc<str>,
}

impl AppState {
    /// Wraps the clients; `lang` is the language of the returned texts.
    pub fn new(clients: ApiClients, lang: impl Into<Arc<str>>) -> Self {
        Self {
            clients: Arc::new(Mutex::new(clients)),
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
pub fn router(state: AppState, resources: &Path) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .nest_service("/cdn/", ServeDir::new(resources))
        .route("/v1/data", post(data))
        .route("/api/data", post(data))
        .with_state(state)
        .layer(cors)
}

/// Returns the metadata of each requested game, keyed like the request.
/// Games that fail are logged and left out.
async fn data(
    State(state): State<AppState>,
    Json(body): Json<HashMap<String, ApiClient>>,
) -> Json<HashMap<String, GameMetadata>> {
    info!("data request for {} games", body.len());

    let mut metadata = HashMap::new();
    for (name, client) in body {
        let mut clients = state.clients.lock().await;
        match clients.fetch_game_metadata(&client, &state.lang).await {
            Ok(data) => {
                metadata.insert(name, data);
            }
            Err(e) => warn!(
                game = %name,
                client = %client.client,
                id = client.id,
                error = %ErrorChain(&e),
                "metadata fetch failed"
            ),
        }
    }
    Json(metadata)
}
