//! The admin panel, end to end through the router, against a mock gamefetch
//! on a local port (no other network).

#![cfg(feature = "admin")]

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use stdgames_server::admin::auth::Users;
use stdgames_server::admin::{AdminSettings, GamefetchSettings};
use stdgames_server::clients::{ApiClients, Credentials};
use stdgames_server::config::ConfigStore;
use stdgames_server::{AppState, router};
use tower::ServiceExt;

const HOST: &str = "admin.test";
const ORIGIN: &str = "https://admin.test";
const PASSWORD: &str = "correct horse battery";
const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
const REPO: &str = "app_id = \"3241660\"\n";

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The mock gamefetch's state.
#[derive(Debug, Default)]
struct Mock {
    tokens: BTreeMap<String, Vec<String>>,
    published: Vec<Value>,
}

type MockState = Arc<Mutex<Mock>>;

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        == Some(&format!("Bearer {KEY}"))
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({"error": "bad key"})),
    )
        .into_response()
}

/// A minimal gamefetch admin API, as `ADMIN-CONTRACT.md` describes it.
async fn mock_gamefetch() -> (String, MockState) {
    let state = MockState::default();
    let app = Router::new()
        .route(
            "/admin/v1/games",
            get(|headers: HeaderMap| async move {
                if !authorized(&headers) {
                    return unauthorized();
                }
                axum::Json(json!([{
                    "game": "repo",
                    "latest": "bb",
                    "versions": [
                        {"version": "1.0", "manifest": "aa", "published": 1_700_000_000u64, "size": 1024},
                        {"version": "1.1", "manifest": "bb", "published": 1_700_000_100u64, "size": 3 * 1024 * 1024}
                    ]
                }]))
                .into_response()
            }),
        )
        .route(
            "/admin/v1/imports",
            get(|headers: HeaderMap| async move {
                if !authorized(&headers) {
                    return unauthorized();
                }
                axum::Json(json!([{"name": "repo-1.2", "size": 2048, "files": 3}])).into_response()
            }),
        )
        .route(
            "/admin/v1/publish",
            post(
                |State(s): State<MockState>, headers: HeaderMap, body: axum::Json<Value>| async move {
                    if !authorized(&headers) {
                        return unauthorized();
                    }
                    s.lock().unwrap().published.push(body.0);
                    (StatusCode::ACCEPTED, axum::Json(json!({"job": "job1"}))).into_response()
                },
            ),
        )
        .route(
            "/admin/v1/jobs/{id}",
            get(|headers: HeaderMap, UrlPath(id): UrlPath<String>| async move {
                if !authorized(&headers) {
                    return unauthorized();
                }
                axum::Json(json!({
                    "id": id, "game": "repo", "version": "1.2",
                    "state": "running", "message": null
                }))
                .into_response()
            }),
        )
        .route("/admin/v1/tokens", get(list_tokens).post(add_token))
        .route("/admin/v1/tokens/{name}", delete(remove_token))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, state)
}

async fn list_tokens(State(s): State<MockState>, headers: HeaderMap) -> Response {
    if !authorized(&headers) {
        return unauthorized();
    }
    let tokens: Vec<Value> = s
        .lock()
        .unwrap()
        .tokens
        .iter()
        .map(|(name, games)| json!({"name": name, "games": games}))
        .collect();
    axum::Json(tokens).into_response()
}

async fn add_token(
    State(s): State<MockState>,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> Response {
    if !authorized(&headers) {
        return unauthorized();
    }
    let name = body["name"].as_str().unwrap().to_owned();
    let games = serde_json::from_value(body["games"].clone()).unwrap();
    let mut s = s.lock().unwrap();
    if s.tokens.contains_key(&name) {
        return (StatusCode::CONFLICT, axum::Json(json!({"error": "exists"}))).into_response();
    }
    s.tokens.insert(name, games);
    (
        StatusCode::CREATED,
        axum::Json(json!({"token": "stdg_secret123"})),
    )
        .into_response()
}

async fn remove_token(
    State(s): State<MockState>,
    headers: HeaderMap,
    UrlPath(name): UrlPath<String>,
) -> Response {
    if !authorized(&headers) {
        return unauthorized();
    }
    if s.lock().unwrap().tokens.remove(&name).is_some() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"error": "unknown"})),
        )
            .into_response()
    }
}

/// A config dir, an admin dir with `alice`, and the panel's router.
struct Panel {
    app: Router,
    config: tempfile::TempDir,
    history: tempfile::TempDir,
    admin: tempfile::TempDir,
    _resources: tempfile::TempDir,
    gamefetch: Option<(String, MockState)>,
}

impl Panel {
    async fn new(with_gamefetch: bool, with_account: bool) -> Self {
        let config = tempfile::tempdir().unwrap();
        fs::create_dir_all(config.path().join("games")).unwrap();
        fs::create_dir_all(config.path().join("defaults")).unwrap();
        fs::write(config.path().join("games/repo.toml"), REPO).unwrap();
        fs::write(config.path().join("defaults/global.toml"), "[env]\n").unwrap();
        let history = tempfile::tempdir().unwrap();
        let admin = tempfile::tempdir().unwrap();
        if with_account {
            Users::new(admin.path())
                .add("alice", PASSWORD)
                .await
                .unwrap();
        }
        let resources = tempfile::tempdir().unwrap();
        let gamefetch = if with_gamefetch {
            Some(mock_gamefetch().await)
        } else {
            None
        };

        let mut settings = AdminSettings::new(admin.path()).with_history_dir(history.path());
        if let Some((url, _)) = &gamefetch {
            settings = settings.with_gamefetch(GamefetchSettings::new(url, KEY));
        }
        let credentials = Credentials::new("id", "secret", "key");
        let clients =
            ApiClients::new(resources.path(), credentials, "french".parse().unwrap()).unwrap();
        let store = ConfigStore::open(config.path()).await.unwrap();
        let state = AppState::new(clients)
            .with_config(store)
            .with_admin(settings)
            .unwrap();
        Self {
            app: router(state, resources.path()),
            config,
            history,
            admin,
            _resources: resources,
            gamefetch,
        }
    }

    async fn send(&self, request: Request<Body>) -> (Response<()>, String) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, usize::MAX).await.unwrap();
        (
            Response::from_parts(parts, ()),
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn get(&self, uri: &str, cookie: Option<&str>) -> (Response<()>, String) {
        let mut request = Request::get(uri)
            .header(header::HOST, HOST)
            .header("x-forwarded-for", "203.0.113.1");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    async fn post(
        &self,
        uri: &str,
        cookie: Option<&str>,
        form: &[(&str, &str)],
    ) -> (Response<()>, String) {
        self.post_from(uri, cookie, form, Some(ORIGIN)).await
    }

    async fn post_from(
        &self,
        uri: &str,
        cookie: Option<&str>,
        form: &[(&str, &str)],
        origin: Option<&str>,
    ) -> (Response<()>, String) {
        let body = form
            .iter()
            .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut request = Request::post(uri)
            .header(header::HOST, HOST)
            .header("x-forwarded-for", "203.0.113.1")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        self.send(request.body(Body::from(body)).unwrap()).await
    }

    /// Logs `alice` in; returns the `Cookie` header value.
    async fn login(&self) -> String {
        let (response, _) = self
            .post(
                "/admin/login",
                None,
                &[("name", "alice"), ("password", PASSWORD), ("next", "")],
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        cookie(&response)
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.config.path().join(rel)).unwrap()
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The `name=value` of the session cookie the response sets.
fn cookie(response: &Response<()>) -> String {
    let set = response
        .headers()
        .get(header::SET_COOKIE)
        .expect("a session cookie")
        .to_str()
        .unwrap();
    set.split(';').next().unwrap().to_owned()
}

fn location(response: &Response<()>) -> &str {
    response.headers()[header::LOCATION].to_str().unwrap()
}

#[tokio::test]
async fn the_panel_is_off_without_accounts() {
    let panel = Panel::new(false, false).await;
    for uri in ["/admin/", "/admin/login", "/admin/assets/admin.css"] {
        let (response, _) = panel.get(uri, None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
    // An account added while the server runs turns it on.
    Users::new(panel.admin.path())
        .add("bob", PASSWORD)
        .await
        .unwrap();
    let (response, _) = panel.get("/admin/login", None).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn anonymous_requests_go_to_the_login_page() {
    let panel = Panel::new(false, true).await;
    let (response, _) = panel.get("/admin/configs", None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/login?next=%2Fadmin%2Fconfigs");
    let (response, _) = panel
        .post("/admin/save", None, &[("path", "games/repo.toml")])
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/login");
    assert_eq!(panel.read("games/repo.toml"), REPO);
}

#[tokio::test]
async fn login_sets_a_strict_session_cookie() {
    let panel = Panel::new(false, true).await;
    let (response, _) = panel
        .post(
            "/admin/login",
            None,
            &[
                ("name", "alice"),
                ("password", PASSWORD),
                ("next", "/admin/configs"),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/configs");
    let set = response.headers()[header::SET_COOKIE].to_str().unwrap();
    for flag in [
        "stdg_admin=",
        "Secure",
        "HttpOnly",
        "SameSite=Strict",
        "Path=/admin",
        "Max-Age=28800",
    ] {
        assert!(set.contains(flag), "{flag} missing from {set}");
    }
    let cookie = cookie(&response);
    let (response, body) = panel.get("/admin/", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.contains("repo"), "{body}");

    // Logging out ends the session.
    let (response, _) = panel.post("/admin/logout", Some(&cookie), &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let (response, _) = panel.get("/admin/", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn wrong_passwords_and_removed_accounts_are_refused() {
    let panel = Panel::new(false, true).await;
    for (name, password) in [("alice", "wrong password!"), ("nobody", PASSWORD)] {
        let (response, body) = panel
            .post(
                "/admin/login",
                None,
                &[("name", name), ("password", password)],
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        assert!(body.contains("Wrong name or password"));
    }
    let cookie = panel.login().await;
    Users::new(panel.admin.path())
        .add("bob", PASSWORD)
        .await
        .unwrap();
    Users::new(panel.admin.path())
        .remove("alice")
        .await
        .unwrap();
    let (response, _) = panel.get("/admin/", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn the_sixth_quick_login_is_rate_limited() {
    let panel = Panel::new(false, true).await;
    for _ in 0..5 {
        let (response, _) = panel
            .post(
                "/admin/login",
                None,
                &[("name", "alice"), ("password", "wrong password!")],
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let (response, _) = panel
        .post(
            "/admin/login",
            None,
            &[("name", "alice"), ("password", PASSWORD)],
        )
        .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    // The login page itself is not limited.
    let (response, _) = panel.get("/admin/login", None).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn foreign_origins_are_forbidden() {
    let panel = Panel::new(false, true).await;
    let cookie = panel.login().await;
    let form = [
        ("path", "games/repo.toml"),
        ("sha256", &sha(REPO.as_bytes())),
        ("text", "x = 1\n"),
    ];
    for origin in [Some("https://evil.example"), Some("null"), None] {
        let (response, _) = panel
            .post_from("/admin/save", Some(&cookie), &form, origin)
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin:?}");
    }
    assert_eq!(panel.read("games/repo.toml"), REPO);
}

#[tokio::test]
async fn admin_responses_carry_the_csp_and_no_cors() {
    let panel = Panel::new(true, true).await;
    let cookie = panel.login().await;
    let request = Request::get("/admin/")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "https://evil.example")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (response, _) = panel.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    let gamefetch = &panel.gamefetch.as_ref().unwrap().0;
    let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("default-src 'self'"), "{csp}");
    assert!(
        csp.contains(&format!("connect-src 'self' {gamefetch}")),
        "{csp}"
    );
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

    // Assets are cacheable and typed.
    let (response, _) = panel.get("/admin/assets/htmx/htmx.min.js", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    assert!(
        response.headers()[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    assert!(
        response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .is_some()
    );

    // The public routes keep their open CORS.
    let request = Request::get("/healthz")
        .header(header::ORIGIN, "https://evil.example")
        .body(Body::empty())
        .unwrap();
    let (response, _) = panel.send(request).await;
    assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
}

#[tokio::test]
async fn invalid_toml_is_refused_and_the_file_is_unchanged() {
    let panel = Panel::new(false, true).await;
    let cookie = panel.login().await;
    let (response, body) = panel
        .post(
            "/admin/save",
            Some(&cookie),
            &[
                ("path", "games/repo.toml"),
                ("sha256", &sha(REPO.as_bytes())),
                ("text", "app_id = \"1\"\r\nbroken = = 2\r\n"),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("line 2, column 10"), "{body}");
    // The posted text comes back for fixing.
    assert!(body.contains("broken = = 2"));
    assert_eq!(panel.read("games/repo.toml"), REPO);
}

#[tokio::test]
async fn a_stale_edit_is_a_conflict() {
    let panel = Panel::new(false, true).await;
    let cookie = panel.login().await;
    fs::write(
        panel.config.path().join("games/repo.toml"),
        "app_id = \"2\"\n",
    )
    .unwrap();
    let (response, body) = panel
        .post(
            "/admin/save",
            Some(&cookie),
            &[
                ("path", "games/repo.toml"),
                ("sha256", &sha(REPO.as_bytes())),
                ("text", "app_id = \"3\"\n"),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(body.contains("edited elsewhere"), "{body}");
    assert_eq!(panel.read("games/repo.toml"), "app_id = \"2\"\n");
}

#[tokio::test]
async fn saves_keep_history_and_restore_brings_a_version_back() {
    let panel = Panel::new(false, true).await;
    let cookie = panel.login().await;
    let edited = "app_id = \"413150\"\n";
    let (response, _) = panel
        .post(
            "/admin/save",
            Some(&cookie),
            &[
                ("path", "games/repo.toml"),
                ("sha256", &sha(REPO.as_bytes())),
                ("text", "app_id = \"413150\"\r\n"),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/games/repo");
    // CRLF from the textarea is stored as LF.
    assert_eq!(panel.read("games/repo.toml"), edited);

    let versions: Vec<u64> = fs::read_dir(panel.history.path().join("games/repo.toml"))
        .unwrap()
        .map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".toml").unwrap().parse().unwrap()
        })
        .collect();
    assert_eq!(versions.len(), 1);
    let (response, body) = panel.get("/admin/games/repo", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        body.contains(&format!("value=\"{}\"", versions[0])),
        "{body}"
    );

    let (response, _) = panel
        .post(
            "/admin/restore",
            Some(&cookie),
            &[
                ("path", "games/repo.toml"),
                ("stamp", &versions[0].to_string()),
                ("sha256", &sha(edited.as_bytes())),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(panel.read("games/repo.toml"), REPO);
    // The replaced version is in the history too.
    assert_eq!(
        fs::read_dir(panel.history.path().join("games/repo.toml"))
            .unwrap()
            .count(),
        2
    );
}

#[tokio::test]
async fn new_games_start_from_the_template_and_can_be_deleted() {
    let panel = Panel::new(false, true).await;
    let cookie = panel.login().await;
    let (response, _) = panel
        .post("/admin/games", Some(&cookie), &[("id", "../x")])
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (response, _) = panel
        .post("/admin/games", Some(&cookie), &[("id", "celeste")])
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/games/celeste");
    let text = panel.read("games/celeste.toml");
    toml::from_str::<toml::Table>(&text).unwrap();
    // Creating it again would overwrite: refused.
    let (response, _) = panel
        .post("/admin/games", Some(&cookie), &[("id", "celeste")])
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);

    let form = [
        ("path", "games/celeste.toml"),
        ("sha256", &sha(text.as_bytes())),
    ];
    let (response, _) = panel.post("/admin/delete", Some(&cookie), &form).await;
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "no confirmation"
    );
    let mut confirmed = form.to_vec();
    confirmed.push(("confirm", "yes"));
    let (response, _) = panel.post("/admin/delete", Some(&cookie), &confirmed).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(!panel.config.path().join("games/celeste.toml").exists());
}

#[tokio::test]
async fn only_config_files_are_editable() {
    let panel = Panel::new(false, true).await;
    let cookie = panel.login().await;
    fs::write(panel.config.path().join("secret.toml"), "x = 1\n").unwrap();
    for path in [
        "secret.toml",
        "games/../secret.toml",
        "/etc/passwd",
        "games/art/x.jpg",
    ] {
        let (response, _) = panel
            .get(
                &format!("/admin/edit?path={}", urlencode(path)),
                Some(&cookie),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        let (response, _) = panel
            .post(
                "/admin/save",
                Some(&cookie),
                &[("path", path), ("sha256", ""), ("text", "y = 2\n")],
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }
    assert_eq!(
        fs::read_to_string(panel.config.path().join("secret.toml")).unwrap(),
        "x = 1\n"
    );
    let (response, body) = panel.get("/admin/configs", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.contains("global.toml"), "{body}");
}

#[tokio::test]
async fn builds_and_tokens_are_hidden_without_gamefetch() {
    let panel = Panel::new(false, true).await;
    let cookie = panel.login().await;
    for uri in ["/admin/tokens", "/admin/games/repo/builds"] {
        let (response, _) = panel.get(uri, Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
    let (_, body) = panel.get("/admin/", Some(&cookie)).await;
    assert!(!body.contains("/admin/tokens"));
}

#[tokio::test]
async fn upload_tickets_follow_the_contract() {
    let panel = Panel::new(true, true).await;
    let cookie = panel.login().await;
    let (response, _) = panel
        .post(
            "/admin/games/repo/uploads",
            Some(&cookie),
            &[("version", "a/b")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (response, body) = panel
        .post(
            "/admin/games/repo/uploads",
            Some(&cookie),
            &[("version", "1.2-beta")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let answer: Value = serde_json::from_str(&body).unwrap();
    let ticket = answer["ticket"].as_str().unwrap();
    let upload = answer["upload"].as_str().unwrap();
    let url = answer["url"].as_str().unwrap();
    assert_eq!(
        url,
        format!(
            "{}/admin/v1/uploads/{upload}",
            panel.gamefetch.as_ref().unwrap().0
        )
    );

    // v1:upload:game:hex(version):expiry:hex(mac)
    let parts: Vec<&str> = ticket.split(':').collect();
    assert_eq!(parts.len(), 6, "{ticket}");
    assert_eq!(parts[0], "v1");
    assert_eq!(parts[1], upload);
    assert_eq!(upload.len(), 32);
    assert!(
        upload
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(parts[2], "repo");
    let version = String::from_utf8(hex::decode(parts[3]).unwrap()).unwrap();
    assert_eq!(version, "1.2-beta");
    let expiry: u64 = parts[4].parse().unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!((now + 24 * 3600 - 60..=now + 24 * 3600 + 60).contains(&expiry));
    assert_eq!(answer["expiry"], expiry);

    // gamefetch's check: HMAC-SHA256(key, "upload|game|version|expiry").
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY.as_bytes()).unwrap();
    mac.update(format!("{upload}|repo|{version}|{expiry}").as_bytes());
    mac.verify_slice(&hex::decode(parts[5]).unwrap()).unwrap();
    // A tampered field fails it.
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY.as_bytes()).unwrap();
    mac.update(format!("{upload}|other|{version}|{expiry}").as_bytes());
    assert!(mac.verify_slice(&hex::decode(parts[5]).unwrap()).is_err());
}

#[tokio::test]
async fn builds_page_lists_versions_and_publishes() {
    let panel = Panel::new(true, true).await;
    let cookie = panel.login().await;
    let (response, body) = panel.get("/admin/", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.contains("1.1 · 3.0 MiB"), "{body}");

    let (response, body) = panel.get("/admin/games/repo/builds", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.contains("repo-1.2"), "{body}");
    assert!(body.contains("2023-11-14"), "{body}");

    let (response, _) = panel
        .post(
            "/admin/games/repo/publish",
            Some(&cookie),
            &[("import", "repo-1.2"), ("version", "1.2")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/admin/games/repo/builds?job=job1");
    let mock = &panel.gamefetch.as_ref().unwrap().1;
    assert_eq!(
        mock.lock().unwrap().published,
        [json!({"game": "repo", "version": "1.2", "import": "repo-1.2", "delete_import": false})]
    );

    // htmx polls the job panel while it runs.
    let request = Request::get("/admin/jobs/job1")
        .header(header::HOST, HOST)
        .header(header::COOKIE, &cookie)
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap();
    let (response, body) = panel.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.contains("hx-trigger=\"every 2s\""), "{body}");
    assert!(!body.contains("<html"));
}

#[tokio::test]
async fn tokens_are_shown_once_and_removed() {
    let panel = Panel::new(true, true).await;
    let cookie = panel.login().await;
    let (response, body) = panel
        .post(
            "/admin/tokens",
            Some(&cookie),
            &[("name", "alice-pc"), ("games", "repo"), ("games", "*")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.contains("stdg_secret123"));
    let mock = &panel.gamefetch.as_ref().unwrap().1;
    assert_eq!(
        mock.lock().unwrap().tokens["alice-pc"],
        ["repo".to_owned(), "*".to_owned()]
    );
    let (_, body) = panel.get("/admin/tokens", Some(&cookie)).await;
    assert!(body.contains("alice-pc"));
    assert!(!body.contains("stdg_secret123"));

    let (response, body) = panel
        .post(
            "/admin/tokens",
            Some(&cookie),
            &[("name", "alice-pc"), ("games", "*")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(body.contains("already exists"));

    let (response, _) = panel
        .post("/admin/tokens/alice-pc/delete", Some(&cookie), &[])
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(mock.lock().unwrap().tokens.is_empty());
}
