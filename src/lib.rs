//! Metadata and CDN server for the `STDGames` launcher.
//!
//! The launcher asks for the games it shows (`GET /v1/metadata/<client>/<id>`);
//! the server fetches their metadata from Steam or IGDB, downloads the images
//! into a resources dir, caches the result as `data.json` and serves the files
//! under `/cdn/`.
//!
//! # Example
//!
//! ```
//! use stdgames_server::clients::{ApiClients, Credentials};
//! use stdgames_server::{AppState, router};
//!
//! let credentials = Credentials::new("igdb-id", "igdb-secret", "steam-key");
//! // No network call here: IGDB logs in on the first request.
//! let clients = ApiClients::new("resources", credentials, "french".parse()?)?;
//! let app = router(AppState::new(clients), "resources".as_ref());
//! # drop(app);
//! # Ok::<(), Box<dyn std::error::Error>>(())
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
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::json;
use tokio::task::JoinSet;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;
use tracing::{info, warn};

pub mod clients;
mod locks;
pub mod remote;

use crate::clients::{
    ApiClient, ApiClients, ClientError, ErrorChain, GameId, GameMetadata, InvalidLang, Lang,
};
use crate::remote::RemoteMetadata;

/// Shared state of the HTTP handlers.
#[derive(Debug, Clone)]
pub struct AppState {
    clients: Arc<ApiClients>,
}

impl AppState {
    /// Wraps the clients.
    pub fn new(clients: ApiClients) -> Self {
        Self {
            clients: Arc::new(clients),
        }
    }
}

/// Builds the HTTP router.
///
/// - `GET /v1/metadata/<client>/<id>?lang=<lang>`: one game's
///   [`RemoteMetadata`], images as `/cdn/` URLs.
/// - `POST /v1/data`: legacy, metadata for a set of games with images as
///   indices into a list of file paths.
/// - `POST /api/data`: deprecated alias of `/v1/data`, kept for old clients;
///   it will be removed once the launcher uses `/v1/metadata`.
/// - `GET /cdn/<path>`: files under `resources`.
/// - `GET /healthz`: `ok`, for container health checks.
pub fn router(state: AppState, resources: &Path) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .nest_service("/cdn/", ServeDir::new(resources))
        .route("/v1/metadata/{client}/{id}", get(metadata))
        .route("/v1/data", post(data))
        .route("/api/data", post(data))
        .route("/healthz", get(healthz))
        .with_state(state)
        .layer(cors)
}

/// Query of `GET /v1/metadata/...`.
#[derive(Debug, Deserialize)]
struct MetadataQuery {
    /// Steam language; the server's default when absent.
    lang: Option<String>,
}

/// Returns one game's metadata with `/cdn/` URLs.
async fn metadata(
    State(state): State<AppState>,
    UrlPath((client, id)): UrlPath<(String, String)>,
    Query(query): Query<MetadataQuery>,
) -> Result<Json<RemoteMetadata>, ApiError> {
    let game = GameId {
        client: client.parse()?,
        id: id
            .parse()
            .map_err(|_| ApiError::BadRequest(format!("invalid game id `{id}`")))?,
    };
    let lang = query.lang.as_deref().map(str::parse::<Lang>).transpose()?;
    let lang = lang
        .as_ref()
        .unwrap_or_else(|| state.clients.default_lang());
    let metadata = state.clients.fetch_game_metadata(game, lang).await?;
    Ok(Json(RemoteMetadata::new(game, metadata)))
}

/// An error answered as `{"error": "<message>"}` with a matching status.
#[derive(Debug)]
enum ApiError {
    /// The request itself is wrong.
    BadRequest(String),
    /// Fetching the game failed.
    Client(ClientError),
}

impl From<ClientError> for ApiError {
    fn from(e: ClientError) -> Self {
        Self::Client(e)
    }
}

impl From<InvalidLang> for ApiError {
    fn from(e: InvalidLang) -> Self {
        Self::BadRequest(e.to_string())
    }
}

impl ApiError {
    fn status(&self) -> StatusCode {
        let Self::Client(e) = self else {
            return StatusCode::BAD_REQUEST;
        };
        match e {
            ClientError::UnknownClient(_) => StatusCode::BAD_REQUEST,
            ClientError::NotFound(_) => StatusCode::NOT_FOUND,
            ClientError::Api(_) | ClientError::HttpStatus { .. } | ClientError::Http(_) => {
                StatusCode::BAD_GATEWAY
            }
            #[cfg(feature = "youtube")]
            ClientError::Youtube(_) => StatusCode::BAD_GATEWAY,
            ClientError::MissingEnv(_)
            | ClientError::NoParent(_)
            | ClientError::Io(_)
            | ClientError::Json(_)
            | ClientError::Join(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        // Only the top-level message goes out; the whole chain is logged.
        let message = match &self {
            Self::BadRequest(message) => message.clone(),
            Self::Client(e) => {
                if status.is_server_error() {
                    warn!(error = %ErrorChain(e), "metadata fetch failed");
                }
                e.to_string()
            }
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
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
                Ok(game) => {
                    let lang = state.clients.default_lang();
                    state.clients.fetch_game_metadata(game, lang).await
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_statuses() {
        let status = |e: ClientError| ApiError::from(e).status();
        assert_eq!(status(ClientError::NotFound(1)), StatusCode::NOT_FOUND);
        assert_eq!(
            status(ClientError::UnknownClient("epic".to_owned())),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(ClientError::Api("odd".to_owned())),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            status(ClientError::Io(std::io::ErrorKind::Other.into())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
