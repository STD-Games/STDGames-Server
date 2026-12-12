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

/// The same game cached in English, with a trailer. Its asset paths start
/// with another resources dir than the test's, as after a `--resources` change.
fn cached_metadata_english() -> Value {
    json!({
        "store_pages": ["https://store.steampowered.com/app/413150"],
        "name": "Stardew Valley (en)",
        "icon": null,
        "logo": 0,
        "hero": null,
        "cover": null,
        "header": 3,
        "description": "A farm.",
        "short_description": "Farming.",
        "screenshots": [4],
        "movies": [1],
        "movies_thumbnails": [2],
        "tags": ["RPG"],
        "assets": [
            "/old/resources/steam/413150/logo.png",
            "/old/resources/steam/413150/movie_0.mp4",
            "/old/resources/steam/413150/movie_thumbnail_Launch Trailer.jpg",
            "/old/resources/steam/413150/header.jpg",
            "/old/resources/steam/413150/screenshot_0.jpg"
        ]
    })
}

/// A cached IGDB game.
fn cached_igdb() -> Value {
    json!({
        "store_pages": null,
        "name": "The Witcher 3",
        "icon": null,
        "logo": null,
        "hero": null,
        "cover": 0,
        "description": null,
        "short_description": null,
        "screenshots": null,
        "movies": null,
        "movies_thumbnails": null,
        "tags": null,
        "assets": ["resources/igdb/1942/cover.jpg"]
    })
}

/// A resources dir holding a cached Steam game (French and English) with
/// some of its files, and a cached IGDB game.
fn resources() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("steam/413150");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("data.json"), cached_metadata().to_string()).unwrap();
    std::fs::write(
        game.join("data.english.json"),
        cached_metadata_english().to_string(),
    )
    .unwrap();
    std::fs::write(game.join("logo.png"), b"png bytes").unwrap();
    std::fs::write(game.join("movie_thumbnail_Launch Trailer.jpg"), b"thumb").unwrap();
    std::fs::write(game.join("movie_0.mp4"), b"movie").unwrap();
    let igdb = dir.path().join("igdb/1942");
    std::fs::create_dir_all(&igdb).unwrap();
    std::fs::write(igdb.join("data.json"), cached_igdb().to_string()).unwrap();
    dir
}

fn app(resources: &Path) -> axum::Router {
    // Dummy keys: the cache answers, so no API is called.
    let credentials = Credentials::new("id", "secret", "key");
    let clients = ApiClients::new(resources, credentials, "french".parse().unwrap()).unwrap();
    router(AppState::new(clients), resources)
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

async fn get(app: axum::Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, bytes.to_vec())
}

async fn get_json(app: axum::Router, uri: &str) -> (StatusCode, Value) {
    let (status, bytes) = get(app, uri).await;
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn metadata_route_returns_cdn_urls() {
    let dir = resources();
    let (status, json) = get_json(app(dir.path()), "/v1/metadata/steam/413150").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json,
        json!({
            "name": "Stardew Valley",
            "short_description": null,
            "description": "Une ferme.",
            "tags": ["RPG"],
            "store_pages": ["https://store.steampowered.com/app/413150"],
            "icon": null,
            "logo": "/cdn/steam/413150/logo.png",
            "hero": null,
            "cover": null,
            "header": null,
            "screenshots": [],
            "movies": []
        })
    );
}

#[tokio::test]
async fn metadata_route_reads_the_requested_language() {
    let dir = resources();
    let (status, json) = get_json(app(dir.path()), "/v1/metadata/Steam/413150?lang=English").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json,
        json!({
            "name": "Stardew Valley (en)",
            "short_description": "Farming.",
            "description": "A farm.",
            "tags": ["RPG"],
            "store_pages": ["https://store.steampowered.com/app/413150"],
            "icon": null,
            "logo": "/cdn/steam/413150/logo.png",
            "hero": null,
            "cover": null,
            "header": "/cdn/steam/413150/header.jpg",
            "screenshots": ["/cdn/steam/413150/screenshot_0.jpg"],
            "movies": [{
                "url": "/cdn/steam/413150/movie_0.mp4",
                "thumbnail": "/cdn/steam/413150/movie_thumbnail_Launch%20Trailer.jpg"
            }]
        })
    );
}

#[tokio::test]
async fn metadata_route_default_lang_is_the_servers() {
    let dir = resources();
    let (status, json) = get_json(app(dir.path()), "/v1/metadata/steam/413150?lang=french").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["name"], "Stardew Valley");
}

#[tokio::test]
async fn metadata_route_ignores_lang_for_igdb() {
    let dir = resources();
    let (status, json) = get_json(app(dir.path()), "/v1/metadata/igdb/1942?lang=german").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["name"], "The Witcher 3");
    assert_eq!(json["cover"], "/cdn/igdb/1942/cover.jpg");
}

#[tokio::test]
async fn metadata_urls_are_served_by_the_cdn() {
    let dir = resources();
    let (_, json) = get_json(app(dir.path()), "/v1/metadata/steam/413150?lang=english").await;
    let logo = json["logo"].as_str().unwrap();
    assert_eq!(
        get(app(dir.path()), logo).await,
        (StatusCode::OK, b"png bytes".to_vec())
    );
    let thumbnail = json["movies"][0]["thumbnail"].as_str().unwrap();
    assert_eq!(
        get(app(dir.path()), thumbnail).await,
        (StatusCode::OK, b"thumb".to_vec())
    );
}

#[tokio::test]
async fn metadata_route_rejects_bad_requests() {
    let dir = resources();
    for uri in [
        "/v1/metadata/epic/1",
        "/v1/metadata/steam/abc",
        "/v1/metadata/steam/-1",
        "/v1/metadata/steam/413150?lang=..%2Fx",
        "/v1/metadata/steam/413150?lang=fr.json",
    ] {
        let (status, json) = get_json(app(dir.path()), uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert!(json["error"].is_string(), "{uri}: {json}");
    }
}

#[tokio::test]
async fn v1_data_returns_every_game() {
    let dir = resources();
    let body = json!({
        "stardew": { "id": 413_150, "client": "steam" },
        "witcher3": { "id": 1942, "client": "igdb" }
    });
    let (status, json) = post_json(app(dir.path()), "/v1/data", &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json,
        json!({ "stardew": cached_metadata(), "witcher3": cached_igdb() })
    );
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
    assert_eq!(
        get(app(dir.path()), "/healthz").await,
        (StatusCode::OK, b"ok".to_vec())
    );
}
