//! Config routes and rescans against temp config dirs (no network, no sleep).

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use stdgames_server::clients::{ApiClients, Credentials};
use stdgames_server::config::{ConfigError, ConfigStore, WriteError};
use stdgames_server::{AppState, router};
use tower::ServiceExt;

fn sha(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
}

fn write(root: &Path, rel: &str, contents: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A config dir with files to list and files to leave out.
fn config_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Listed.
    write(root, "games/repo.toml", b"app_id = \"3241660\"\n");
    write(root, "games/art/repo-cover.jpg", b"jpeg bytes");
    write(root, "games/settings/repo/rx6500/SettingsData.es3", b"{}");
    write(root, "defaults/global.toml", b"[env]\n");
    write(root, "defaults/runners/native-linux.toml", b"# linux\n");
    write(root, "emulators/mgba.toml", b"id = \"mgba\"\n");
    write(root, "clients/steam.toml", b"id = \"steam\"\n");
    // Left out: outside the roots, not TOML where only TOML counts, hidden, temp.
    write(root, "secret.toml", b"nope");
    write(root, "defaults/README.md", b"nope");
    write(root, "emulators/mgba.png", b"nope");
    write(root, "games/.repo.toml", b"nope");
    write(root, "games/.git/config", b"nope");
    write(root, "games/repo.toml~", b"nope");
    write(root, "games/#repo.toml#", b"nope");
    write(root, "games/repo.toml.swp", b"nope");
    write(root, "games/big.part", b"nope");
    dir
}

fn app(store: Option<ConfigStore>) -> axum::Router {
    let resources = tempfile::tempdir().unwrap();
    // Dummy keys: no metadata route is called.
    let credentials = Credentials::new("id", "secret", "key");
    let clients =
        ApiClients::new(resources.path(), credentials, "french".parse().unwrap()).unwrap();
    let mut state = AppState::new(clients);
    if let Some(store) = store {
        state = state.with_config(store);
    }
    router(state, resources.path())
}

async fn send(app: axum::Router, request: Request<Body>) -> (Response<()>, Vec<u8>) {
    let response = app.oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.unwrap();
    (Response::from_parts(parts, ()), bytes.to_vec())
}

async fn get(app: axum::Router, uri: &str) -> (Response<()>, Vec<u8>) {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn index_json(store: &ConfigStore) -> Value {
    let (response, bytes) = get(app(Some(store.clone())), "/v1/config/index").await;
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&bytes).unwrap()
}

fn paths(index: &Value) -> Vec<&str> {
    index["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn index_lists_config_files_sorted_with_hashes() {
    let dir = config_dir();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    let index = index_json(&store).await;
    let entry = |path: &str, contents: &[u8]| json!({ "path": path, "sha256": sha(contents), "size": contents.len() });
    assert_eq!(
        index,
        json!({
            "files": [
                entry("clients/steam.toml", b"id = \"steam\"\n"),
                entry("defaults/global.toml", b"[env]\n"),
                entry("defaults/runners/native-linux.toml", b"# linux\n"),
                entry("emulators/mgba.toml", b"id = \"mgba\"\n"),
                entry("games/art/repo-cover.jpg", b"jpeg bytes"),
                entry("games/repo.toml", b"app_id = \"3241660\"\n"),
                entry("games/settings/repo/rx6500/SettingsData.es3", b"{}"),
            ],
            "generation": 1,
        })
    );
}

#[tokio::test]
async fn example_config_tree_is_served() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config");
    let store = ConfigStore::open(&root).await.unwrap();
    let index = index_json(&store).await;
    assert_eq!(
        paths(&index),
        [
            "clients/eden.toml",
            "clients/legendary.toml",
            "clients/mgba.toml",
            "clients/retroarch.toml",
            "clients/steam.toml",
            "defaults/global.toml",
            "defaults/runners/native-linux.toml",
            "defaults/runners/windows.toml",
            "emulators/mgba.toml",
            "games/repo.toml",
            "games/settings/repo/rx6500/SettingsData.es3",
            "games/supermariobros3.toml",
        ]
    );
}

#[tokio::test]
async fn files_are_served_with_etag_and_content_type() {
    let dir = config_dir();
    let store = ConfigStore::open(dir.path()).await.unwrap();

    let (response, bytes) = get(app(Some(store.clone())), "/v1/config/files/games/repo.toml").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(bytes, b"app_id = \"3241660\"\n");
    let etag = format!("\"{}\"", sha(&bytes));
    assert_eq!(response.headers()[header::ETAG], etag.as_str());
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/toml");

    let (response, bytes) = get(
        app(Some(store.clone())),
        "/v1/config/files/games/art/repo-cover.jpg",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(bytes, b"jpeg bytes");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
}

#[tokio::test]
async fn if_none_match_answers_not_modified() {
    let dir = config_dir();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    let tag = format!("\"{}\"", sha(b"[env]\n"));
    let conditional = |value: &str| {
        Request::get("/v1/config/files/defaults/global.toml")
            .header(header::IF_NONE_MATCH, value)
            .body(Body::empty())
            .unwrap()
    };

    for value in [
        tag.clone(),
        format!("W/{tag}"),
        format!("\"other\", {tag}"),
        "*".to_owned(),
    ] {
        let (response, bytes) = send(app(Some(store.clone())), conditional(&value)).await;
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{value}");
        assert_eq!(bytes, b"");
        assert_eq!(response.headers()[header::ETAG], tag.as_str());
    }

    let (response, bytes) = send(app(Some(store)), conditional("\"stale\"")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(bytes, b"[env]\n");
}

#[tokio::test]
async fn odd_paths_are_bad_requests() {
    let dir = config_dir();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    for uri in [
        "/v1/config/files/games/../secret.toml",
        "/v1/config/files/games/%2e%2e/secret.toml",
        "/v1/config/files/..%2Fsecret.toml",
        "/v1/config/files/%2Fetc%2Fpasswd",
        "/v1/config/files/games%5Crepo.toml",
        "/v1/config/files/games//repo.toml",
        "/v1/config/files/games/./repo.toml",
    ] {
        let (response, bytes) = get(app(Some(store.clone())), uri).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body["error"].is_string(), "{uri}");
    }
}

#[tokio::test]
async fn unlisted_files_are_not_found() {
    let dir = config_dir();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    for path in [
        "secret.toml",
        "defaults/README.md",
        "games/.repo.toml",
        "games/.git/config",
        "games/repo.toml~",
        "games/missing.toml",
    ] {
        let uri = format!("/v1/config/files/{path}");
        let (response, bytes) = get(app(Some(store.clone())), &uri).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body["error"].is_string(), "{path}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_leaving_the_dir_are_skipped() {
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "passwd.toml", b"root");
    write(outside.path(), "dir/x.toml", b"x");
    let dir = config_dir();
    let root = dir.path();
    symlink(
        outside.path().join("passwd.toml"),
        root.join("games/escape.toml"),
    )
    .unwrap();
    symlink(outside.path().join("dir"), root.join("games/escape-dir")).unwrap();
    // Inside the dir: followed.
    symlink(root.join("games/repo.toml"), root.join("games/alias.toml")).unwrap();
    // A loop: walked once.
    symlink(root.join("games"), root.join("games/art/loop")).unwrap();
    // Dangling: skipped.
    symlink(
        root.join("games/gone.toml"),
        root.join("games/dangling.toml"),
    )
    .unwrap();

    let store = ConfigStore::open(root).await.unwrap();
    let index = index_json(&store).await;
    let listed = paths(&index);
    assert!(listed.contains(&"games/alias.toml"));
    for path in [
        "games/escape.toml",
        "games/escape-dir/x.toml",
        "games/dangling.toml",
    ] {
        assert!(!listed.contains(&path), "{path}");
        let uri = format!("/v1/config/files/{path}");
        let (response, _) = get(app(Some(store.clone())), &uri).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    assert!(!listed.iter().any(|p| p.contains("/loop/")), "{listed:?}");

    // A listed file swapped for an escaping symlink before the next rescan
    // is not served either.
    fs::remove_file(root.join("games/repo.toml")).unwrap();
    symlink(
        outside.path().join("passwd.toml"),
        root.join("games/repo.toml"),
    )
    .unwrap();
    let (response, _) = get(app(Some(store)), "/v1/config/files/games/repo.toml").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn config_routes_without_config_dir_are_not_found() {
    for uri in ["/v1/config/index", "/v1/config/files/games/repo.toml"] {
        let (response, bytes) = get(app(None), uri).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({ "error": "no config dir" }));
    }
}

#[tokio::test]
async fn missing_config_dir_fails_to_open() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(matches!(
        ConfigStore::open(&missing).await,
        Err(ConfigError::Io { .. })
    ));
    let file = dir.path().join("file");
    fs::write(&file, b"").unwrap();
    assert!(matches!(
        ConfigStore::open(&file).await,
        Err(ConfigError::NotADir(_))
    ));
}

#[tokio::test]
async fn empty_config_dir_has_an_empty_index() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    assert_eq!(
        index_json(&store).await,
        json!({ "files": [], "generation": 1 })
    );
}

/// Sets a file's mtime, so a same-size change is seen whatever the
/// filesystem's timestamp resolution.
fn set_mtime(path: &Path, offset: Duration) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000) + offset)
        .unwrap();
}

#[tokio::test]
async fn rescan_picks_up_added_changed_and_removed_files() {
    let dir = config_dir();
    let root = dir.path();
    set_mtime(&root.join("games/repo.toml"), Duration::ZERO);
    let store = ConfigStore::open(root).await.unwrap();
    assert_eq!(store.index().generation(), 1);

    // Nothing changed: same generation.
    assert!(!store.rescan().await.unwrap());
    assert_eq!(store.index().generation(), 1);

    // Added.
    write(root, "games/new.toml", b"new");
    assert!(store.rescan().await.unwrap());
    let index = store.index();
    assert_eq!(index.generation(), 2);
    assert_eq!(index.sha256("games/new.toml"), Some(sha(b"new").as_str()));

    // Changed, same size: seen through the mtime.
    fs::write(root.join("games/repo.toml"), b"app_id = \"0000000\"\n").unwrap();
    set_mtime(&root.join("games/repo.toml"), Duration::from_secs(1));
    assert!(store.rescan().await.unwrap());
    let index = store.index();
    assert_eq!(index.generation(), 3);
    assert_eq!(
        index.sha256("games/repo.toml"),
        Some(sha(b"app_id = \"0000000\"\n").as_str())
    );
    let (response, bytes) = get(app(Some(store.clone())), "/v1/config/files/games/repo.toml").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(bytes, b"app_id = \"0000000\"\n");

    // Touched only: not a change.
    set_mtime(&root.join("games/repo.toml"), Duration::from_secs(2));
    assert!(!store.rescan().await.unwrap());
    assert_eq!(store.index().generation(), 3);

    // Removed.
    fs::remove_file(root.join("games/new.toml")).unwrap();
    assert!(store.rescan().await.unwrap());
    let index = store.index();
    assert_eq!(index.generation(), 4);
    assert_eq!(index.sha256("games/new.toml"), None);
    let (response, _) = get(app(Some(store)), "/v1/config/files/games/new.toml").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn failed_rescan_keeps_the_previous_index() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("config");
    write(&root, "games/repo.toml", b"repo");
    let store = ConfigStore::open(&root).await.unwrap();

    fs::rename(&root, parent.path().join("moved")).unwrap();
    assert!(store.rescan().await.is_err());
    let index = store.index();
    assert_eq!(index.generation(), 1);
    assert_eq!(index.sha256("games/repo.toml"), Some(sha(b"repo").as_str()));
}

#[tokio::test]
async fn write_replaces_the_file_keeps_history_and_rescans() {
    let dir = config_dir();
    let history = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    let old = b"app_id = \"3241660\"\n";
    let new = b"app_id = \"1\"\n";

    let sha = store
        .write(
            "games/repo.toml",
            new.to_vec(),
            Some(&sha(old)),
            history.path(),
        )
        .await
        .unwrap();
    assert_eq!(sha, self::sha(new));
    assert_eq!(fs::read(dir.path().join("games/repo.toml")).unwrap(), new);
    assert_eq!(store.index().sha256("games/repo.toml"), Some(sha.as_str()));
    // No temp file left behind.
    assert!(
        fs::read_dir(dir.path().join("games"))
            .unwrap()
            .all(|e| { !e.unwrap().file_name().to_string_lossy().ends_with(".tmp") })
    );

    let versions = store
        .history("games/repo.toml", history.path())
        .await
        .unwrap();
    assert_eq!(versions.len(), 1);
    let saved = store
        .history_version("games/repo.toml", versions[0].stamp, history.path())
        .await
        .unwrap();
    assert_eq!(saved, old);
}

#[tokio::test]
async fn stale_writes_are_conflicts_and_change_nothing() {
    let dir = config_dir();
    let history = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).await.unwrap();

    let stale = store
        .write(
            "games/repo.toml",
            b"x = 1\n".to_vec(),
            Some(&sha(b"other")),
            history.path(),
        )
        .await;
    assert!(matches!(
        stale,
        Err(WriteError::Conflict { current: Some(_) })
    ));
    // Creating a file that exists is a conflict too.
    let exists = store
        .write("games/repo.toml", b"x = 1\n".to_vec(), None, history.path())
        .await;
    assert!(matches!(exists, Err(WriteError::Conflict { .. })));
    assert_eq!(
        fs::read(dir.path().join("games/repo.toml")).unwrap(),
        b"app_id = \"3241660\"\n"
    );
    assert_eq!(
        store
            .history("games/repo.toml", history.path())
            .await
            .unwrap(),
        []
    );
}

#[tokio::test]
async fn delete_keeps_the_file_in_history() {
    let dir = config_dir();
    let history = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    store
        .delete(
            "emulators/mgba.toml",
            &sha(b"id = \"mgba\"\n"),
            history.path(),
        )
        .await
        .unwrap();
    assert!(!dir.path().join("emulators/mgba.toml").exists());
    assert_eq!(store.index().sha256("emulators/mgba.toml"), None);
    assert_eq!(
        store
            .history("emulators/mgba.toml", history.path())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn history_keeps_the_last_twenty_versions() {
    let dir = config_dir();
    let history = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    let mut current = sha(b"[env]\n");
    for n in 0..25 {
        current = store
            .write(
                "defaults/global.toml",
                format!("n = {n}\n").into_bytes(),
                Some(&current),
                history.path(),
            )
            .await
            .unwrap();
    }
    let versions = store
        .history("defaults/global.toml", history.path())
        .await
        .unwrap();
    assert_eq!(versions.len(), 20);
    // Newest first: the version replaced by the last write is `n = 23`.
    let newest = store
        .history_version("defaults/global.toml", versions[0].stamp, history.path())
        .await
        .unwrap();
    assert_eq!(newest, b"n = 23\n");
}

#[tokio::test]
async fn only_editable_paths_are_written() {
    let dir = config_dir();
    let history = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    for path in [
        "secret.toml",
        "games/art/repo-cover.jpg",
        "games/../secret.toml",
        "games/.hidden.toml",
        "defaults/README.md",
    ] {
        let written = store
            .write(path, b"x = 1\n".to_vec(), None, history.path())
            .await;
        assert!(matches!(written, Err(WriteError::NotEditable(_))), "{path}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn writes_never_follow_symlinks() {
    let dir = config_dir();
    let outside = tempfile::tempdir().unwrap();
    let history = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("x.toml"), b"x = 1\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("games/linked")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("x.toml"),
        dir.path().join("games/x.toml"),
    )
    .unwrap();
    let store = ConfigStore::open(dir.path()).await.unwrap();
    for path in [
        "games/linked/x.toml",
        "games/linked/new.toml",
        "games/x.toml",
    ] {
        let written = store
            .write(
                path,
                b"y = 2\n".to_vec(),
                Some(&sha(b"x = 1\n")),
                history.path(),
            )
            .await;
        assert!(matches!(written, Err(WriteError::Outside(_))), "{path}");
    }
    assert_eq!(fs::read(outside.path().join("x.toml")).unwrap(), b"x = 1\n");
}
