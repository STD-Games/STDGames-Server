//! Router tests against a temp resources dir with cached metadata (no network).

use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use stdgames_server::clients::{ApiClients, Credentials};
use stdgames_server::{AppState, router};
use tower::ServiceExt;

fn cached_metadata() -> Value {
    json!({
        "store_pages": ["https://store.steampowered.com/app/413150"],
        "name": "Stardew Valley",
        "icon": null,
        "logo": 0,
        "hero": null,
        "cover": null,
        "description": "Une ferme.",
        "short_description": null,
        "screenshots": null,
        "movies": null,
        "movies_thumbnails": null,
        "tags": ["RPG"],
        "assets": ["resources/steam/413150/logo.png"]
    })
}

/// A resources dir holding a cached Steam game and its logo.
fn resources() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("steam/413150");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("data.json"), cached_metadata().to_string()).unwrap();
    std::fs::write(game.join("logo.png"), b"png bytes").unwrap();
    dir
}

fn app(resources: &Path) -> axum::Router {
    // Dummy keys: the cache answers, so no API is called.
    let credentials = Credentials::new("id", "secret", "key");
    let clients = ApiClients::new(resources, credentials, "french").unwrap();
    router(AppState::new(clients, "french"), resources)
}

async fn post_json(app: axum::Router, uri: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn v1_data_returns_cached_metadata() {
    let dir = resources();
    let body = json!({ "stardew": { "id": 413_150, "client": "steam" } });
    let (status, json) = post_json(app(dir.path()), "/v1/data", &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json, json!({ "stardew": cached_metadata() }));
}

#[tokio::test]
async fn legacy_api_data_alias_still_works() {
    let dir = resources();
    let body = json!({ "stardew": { "id": 413_150, "client": "Steam" } });
    let (status, json) = post_json(app(dir.path()), "/api/data", &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json, json!({ "stardew": cached_metadata() }));
}

#[tokio::test]
async fn unknown_client_is_left_out() {
    let dir = resources();
    let body = json!({ "x": { "id": 1, "client": "../steam" } });
    let (status, json) = post_json(app(dir.path()), "/v1/data", &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json, json!({}));
}

#[tokio::test]
async fn malformed_body_is_rejected() {
    let dir = resources();
    let body = json!({ "x": { "id": "not a number", "client": "steam" } });
    let (status, _) = post_json(app(dir.path()), "/v1/data", &body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn cdn_serves_resource_files() {
    let dir = resources();
    let request = Request::get("/cdn/steam/413150/logo.png")
        .body(Body::empty())
        .unwrap();
    let response = app(dir.path()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&bytes[..], b"png bytes");
}

#[tokio::test]
async fn cdn_missing_file_is_404() {
    let dir = resources();
    let request = Request::get("/cdn/steam/1/nope.png")
        .body(Body::empty())
        .unwrap();
    let response = app(dir.path()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn healthz_answers_ok() {
    let dir = resources();
    let request = Request::get("/healthz").body(Body::empty()).unwrap();
    let response = app(dir.path()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&bytes[..], b"ok");
}
