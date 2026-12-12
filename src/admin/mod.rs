//! The web admin panel, mounted at `/admin` (feature `admin`).
//!
//! Server-rendered pages ([`minijinja`] templates, `htmx` and `CodeMirror`
//! vendored under `assets/`) to edit the launcher configs, upload and publish
//! builds to gamefetch, and manage its download tokens. See `docs/admin.md`.
//!
//! - Accounts live in `<admin dir>/users.toml` ([`auth::Users`]), managed with
//!   `stdgames-server admin` ([`cli`]). With no account, `/admin` is `404`.
//! - Sessions are in memory: a restart logs everyone out. The cookie is
//!   `Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/admin`, and expires
//!   after 8 h without a request.
//! - Every change needs a same-origin `Origin`/`Referer` ([`csrf`]);
//!   `POST /admin/login` is limited to 5 a minute per client IP.
//! - Every response carries a strict CSP and `Cache-Control: no-store`
//!   (assets aside), and no CORS header.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{FromRequestParts, Path as UrlPath, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{any, get, post};
use axum::{Extension, Form};
use axum_login::{AuthManagerLayerBuilder, AuthSession};
use minijinja::{Environment, HtmlEscape, Value, context};
use serde::Deserialize;
use thiserror::Error;
use tower_governor::GovernorLayer;
use tower_governor::governor::GovernorConfigBuilder;
use tower_governor::key_extractor::SmartIpKeyExtractor;
use tower_sessions::cookie::SameSite;
use tower_sessions::cookie::time::Duration as CookieDuration;
use tower_sessions::{Expiry, MemoryStore, SessionManagerLayer};
use tracing::{error, info, warn};

use crate::clients::{ApiClients, ErrorChain};
use crate::config::{ConfigStore, WriteError, default_history_dir};

pub mod auth;
mod builds;
pub mod cli;
mod configs;
pub mod csrf;
pub mod gamefetch;
mod games;
mod history;
mod tokens;

use crate::admin::auth::{Admin, Credentials, Users, UsersError};
use crate::admin::gamefetch::{Gamefetch, GamefetchError, RemoteGame};

/// Session cookie name.
pub const COOKIE: &str = "stdg_admin";
/// A session ends after this long without a request.
pub const SESSION_IDLE: Duration = Duration::from_secs(8 * 3600);
/// How long the gamefetch games list is reused.
const GAMES_CACHE: Duration = Duration::from_secs(10);
/// Login attempts allowed in a burst, per client IP.
const LOGIN_BURST: u32 = 5;
/// One more login attempt is allowed every this long (5 a minute).
const LOGIN_EVERY: Duration = Duration::from_secs(12);

/// Where the panel keeps its accounts and history, and how it reaches gamefetch.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AdminSettings {
    /// Holds `users.toml`.
    pub admin_dir: PathBuf,
    /// Previous versions of edited configs; `None` = `config-history` next
    /// to the config dir.
    pub history_dir: Option<PathBuf>,
    /// gamefetch's admin API; `None` hides the Builds and Tokens pages.
    pub gamefetch: Option<GamefetchSettings>,
}

impl AdminSettings {
    /// Settings with `admin_dir`, the default history dir and no gamefetch.
    pub fn new(admin_dir: impl Into<PathBuf>) -> Self {
        Self {
            admin_dir: admin_dir.into(),
            history_dir: None,
            gamefetch: None,
        }
    }

    /// Keeps the config history in `dir`.
    #[must_use]
    pub fn with_history_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.history_dir = Some(dir.into());
        self
    }

    /// Drives gamefetch's admin API.
    #[must_use]
    pub fn with_gamefetch(mut self, gamefetch: GamefetchSettings) -> Self {
        self.gamefetch = Some(gamefetch);
        self
    }
}

/// How to reach gamefetch's admin API.
#[derive(Clone)]
#[non_exhaustive]
pub struct GamefetchSettings {
    /// Base URL, e.g. `https://dl.example.org`.
    pub url: String,
    /// The shared admin key; never logged.
    pub admin_key: String,
    /// An extra PEM CA to trust (games host with `tls internal`).
    pub ca: Option<PathBuf>,
}

impl GamefetchSettings {
    /// Settings with no extra CA.
    pub fn new(url: impl Into<String>, admin_key: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            admin_key: admin_key.into(),
            ca: None,
        }
    }

    /// Also trusts the PEM CA at `path`.
    #[must_use]
    pub fn with_ca(mut self, path: impl Into<PathBuf>) -> Self {
        self.ca = Some(path.into());
        self
    }
}

impl std::fmt::Debug for GamefetchSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GamefetchSettings")
            .field("url", &self.url)
            .field("ca", &self.ca)
            .finish_non_exhaustive()
    }
}

/// An error setting up or serving the panel.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AdminError {
    /// The panel needs a config dir.
    #[error("the admin panel needs a config dir (--config-dir)")]
    NoConfigDir,
    /// The page doesn't exist (or gamefetch isn't configured).
    #[error("not found")]
    NotFound,
    /// The request is wrong.
    #[error("{0}")]
    BadRequest(String),
    /// A template failed to render.
    #[error("rendering a page failed")]
    Template(#[from] minijinja::Error),
    /// Reading or writing a config failed.
    #[error(transparent)]
    Write(#[from] WriteError),
    /// gamefetch failed or refused.
    #[error(transparent)]
    Gamefetch(#[from] GamefetchError),
    /// The accounts file failed.
    #[error(transparent)]
    Users(#[from] UsersError),
    /// The session store failed.
    #[error("session error")]
    Session(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// No randomness for a ticket.
    #[error("no randomness available")]
    Random(#[from] getrandom::Error),
}

impl AdminError {
    fn status(&self) -> StatusCode {
        match self {
            Self::NotFound | Self::Write(WriteError::NoVersion(_)) => StatusCode::NOT_FOUND,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Write(WriteError::Conflict { .. }) => StatusCode::CONFLICT,
            Self::Write(WriteError::NotEditable(_) | WriteError::Outside(_)) => {
                StatusCode::BAD_REQUEST
            }
            Self::Gamefetch(e) => match e.status() {
                Some(s) if s.is_client_error() => s,
                _ => StatusCode::BAD_GATEWAY,
            },
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status.is_server_error() {
            error!(error = %ErrorChain(&self), "admin request failed");
        }
        let message = match &self {
            Self::Write(WriteError::Conflict { .. }) => {
                "This file was edited elsewhere since you opened it. Reload it, then redo your change."
                    .to_owned()
            }
            Self::Gamefetch(e) => ErrorChain(e).to_string(),
            e if status.is_server_error() => format!("{e}; see the server log"),
            e => e.to_string(),
        };
        error_page(status, &message)
    }
}

/// A bare page for errors, built without templates so it always renders.
fn error_page(status: StatusCode, message: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>{status}</title><link rel=\"stylesheet\" href=\"/admin/assets/admin.css\"></head>\
         <body><main><h1>{status}</h1><p class=\"error\">{}</p>\
         <p><a href=\"/admin/\">Back to the panel</a></p></main></body></html>",
        HtmlEscape(message)
    );
    (status, Html(html)).into_response()
}

/// Shared state of the panel, cheap to clone.
#[derive(Debug, Clone)]
pub struct AdminState(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    config: ConfigStore,
    clients: Arc<ApiClients>,
    users: Users,
    history: PathBuf,
    gamefetch: Option<Gamefetch>,
    templates: Environment<'static>,
    sessions: MemoryStore,
    csp: HeaderValue,
    /// Changes with the embedded assets: their URLs end in `?v=<tag>`.
    asset_tag: String,
    games: Mutex<Option<(Instant, Arc<Vec<RemoteGame>>)>>,
}

impl AdminState {
    /// Builds the panel's state. Makes no network call.
    ///
    /// # Errors
    ///
    /// When the gamefetch settings are invalid (see [`Gamefetch::new`]) or
    /// a template doesn't parse.
    pub fn new(
        settings: AdminSettings,
        config: ConfigStore,
        clients: Arc<ApiClients>,
    ) -> Result<Self, AdminError> {
        let gamefetch = settings
            .gamefetch
            .map(|g| Gamefetch::new(&g.url, &g.admin_key, g.ca.as_deref()))
            .transpose()?;
        let connect = gamefetch
            .as_ref()
            .map(|g| format!(" {}", g.origin()))
            .unwrap_or_default();
        let csp = format!(
            "default-src 'self'; connect-src 'self'{connect}; img-src 'self'; \
             frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
        );
        let csp = HeaderValue::from_str(&csp)
            .map_err(|_| AdminError::BadRequest("invalid gamefetch origin".to_owned()))?;
        let history = settings
            .history_dir
            .unwrap_or_else(|| default_history_dir(config.root()));
        Ok(Self(Arc::new(Inner {
            users: Users::new(&settings.admin_dir),
            history,
            gamefetch,
            templates: templates()?,
            sessions: MemoryStore::default(),
            csp,
            asset_tag: asset_tag(),
            games: Mutex::new(None),
            config,
            clients,
        })))
    }

    /// The gamefetch client, or `404` when none is configured.
    fn gamefetch(&self) -> Result<&Gamefetch, AdminError> {
        self.0.gamefetch.as_ref().ok_or(AdminError::NotFound)
    }

    /// gamefetch's games, reused for [`GAMES_CACHE`].
    async fn remote_games(&self) -> Result<Arc<Vec<RemoteGame>>, AdminError> {
        let gamefetch = self.gamefetch()?;
        let lock = || self.0.games.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, games)) = lock().as_ref()
            && at.elapsed() < GAMES_CACHE
        {
            return Ok(Arc::clone(games));
        }
        let games = Arc::new(gamefetch.games().await?);
        *lock() = Some((Instant::now(), Arc::clone(&games)));
        Ok(games)
    }

    /// Forgets the cached games, after a change.
    fn forget_games(&self) {
        *self.0.games.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Renders a page; every page gets `admin` and `gamefetch` (whether
    /// Builds and Tokens exist).
    fn render(&self, admin: &Admin, name: &str, ctx: Value) -> Result<Html<String>, AdminError> {
        let ctx = context! {
            admin => admin.name(),
            gamefetch => self.0.gamefetch.is_some(),
            v => &self.0.asset_tag,
            ..ctx
        };
        Ok(Html(self.0.templates.get_template(name)?.render(ctx)?))
    }
}

/// Loads the embedded templates.
fn templates() -> Result<Environment<'static>, minijinja::Error> {
    let mut env = Environment::new();
    env.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
    env.add_filter("bytes", history::human_bytes);
    env.add_filter("date", history::format_millis);
    env.add_filter("date_secs", history::format_secs);
    for (name, source) in [
        ("base.html", include_str!("templates/base.html")),
        ("login.html", include_str!("templates/login.html")),
        ("games.html", include_str!("templates/games.html")),
        ("cover.html", include_str!("templates/cover.html")),
        ("editor.html", include_str!("templates/editor.html")),
        ("configs.html", include_str!("templates/configs.html")),
        ("builds.html", include_str!("templates/builds.html")),
        ("job.html", include_str!("templates/job.html")),
        ("tokens.html", include_str!("templates/tokens.html")),
    ] {
        env.add_template(name, source)?;
    }
    Ok(env)
}

impl<S: Send + Sync> FromRequestParts<S> for Admin {
    type Rejection = StatusCode;

    fn from_request_parts(
        parts: &mut Parts,
        _: &S,
    ) -> impl Future<Output = Result<Self, StatusCode>> + Send {
        std::future::ready(
            parts
                .extensions
                .get::<Admin>()
                .cloned()
                .ok_or(StatusCode::UNAUTHORIZED),
        )
    }
}

/// Clears the login rate limiter's stale entries.
#[derive(Clone)]
struct LimiterCleanup(Arc<dyn Fn() + Send + Sync>);

/// Builds the router of every `/admin` route, to merge into the app's.
///
/// # Panics
///
/// Never: the rate limit constants are non-zero.
pub fn router(state: AdminState) -> Router {
    let session = SessionManagerLayer::new(state.0.sessions.clone())
        .with_name(COOKIE)
        .with_secure(true)
        .with_http_only(true)
        .with_same_site(SameSite::Strict)
        .with_path("/admin")
        .with_expiry(Expiry::OnInactivity(CookieDuration::seconds(
            i64::try_from(SESSION_IDLE.as_secs()).unwrap_or(i64::MAX),
        )))
        // Refresh the expiry on every request, not only on changes.
        .with_always_save(true);
    let auth = AuthManagerLayerBuilder::new(state.0.users.clone(), session).build();

    let limit = GovernorConfigBuilder::default()
        .period(LOGIN_EVERY)
        .burst_size(LOGIN_BURST)
        .methods(vec![Method::POST])
        .key_extractor(SmartIpKeyExtractor)
        .finish()
        .map(Arc::new);
    let Some(limit) = limit else {
        unreachable!("the login rate limit is non-zero");
    };
    let limiter = Arc::clone(limit.limiter());
    let cleanup = LimiterCleanup(Arc::new(move || limiter.retain_recent()));

    let protected = Router::new()
        .route("/admin/", get(games::index))
        .route("/admin/games", post(games::create))
        .route("/admin/games/{id}", get(games::edit))
        .route("/admin/games/{id}/cover", get(games::cover))
        .route("/admin/games/{id}/builds", get(builds::page))
        .route("/admin/games/{id}/uploads", post(builds::start_upload))
        .route("/admin/games/{id}/publish", post(builds::publish))
        .route("/admin/jobs/{id}", get(builds::job))
        .route("/admin/gc", post(builds::gc))
        .route("/admin/imports/{name}/delete", post(builds::delete_import))
        .route("/admin/configs", get(configs::tree))
        .route("/admin/edit", get(configs::edit))
        .route("/admin/save", post(configs::save))
        .route("/admin/new", post(configs::create))
        .route("/admin/delete", post(configs::delete))
        .route("/admin/restore", post(configs::restore))
        .route("/admin/tokens", get(tokens::page).post(tokens::add))
        .route("/admin/tokens/{name}/delete", post(tokens::remove))
        .route("/admin/logout", post(logout))
        .route_layer(from_fn(require_login));
    let login = Router::new()
        .route("/admin/login", get(login_page).post(login))
        .route_layer(GovernorLayer::new(limit))
        .layer(Extension(cleanup));

    let csp = state.0.csp.clone();
    Router::new()
        .merge(protected)
        .merge(login)
        .with_state(state.clone())
        .layer(auth)
        .layer(from_fn(csrf::same_origin))
        // Added after the session layers: assets need no session.
        .route("/admin/assets/{*file}", get(asset))
        .route("/admin", get(|| async { Redirect::permanent("/admin/") }))
        // Unknown panel paths get the panel's headers too.
        .route("/admin/{*rest}", any(|| async { StatusCode::NOT_FOUND }))
        .layer(from_fn_with_state(state, enabled))
        .layer(from_fn_with_state(csp, security_headers))
}

/// `404` for the whole panel while there is no account.
async fn enabled(State(state): State<AdminState>, request: Request, next: Next) -> Response {
    match state.0.users.any().await {
        Ok(true) => next.run(request).await,
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => AdminError::from(e).into_response(),
    }
}

/// The CSP and hardening headers of every `/admin` response.
async fn security_headers(
    State(csp): State<HeaderValue>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

/// Sends anonymous requests to the login page; logged-in ones get their
/// [`Admin`] as an extension.
async fn require_login(auth: AuthSession<Users>, mut request: Request, next: Next) -> Response {
    if let Some(admin) = auth.user().await {
        request.extensions_mut().insert(admin);
        return next.run(request).await;
    }
    let target = if request.method() == Method::GET {
        let path = request
            .uri()
            .path_and_query()
            .map_or("/admin/", |p| p.as_str());
        format!("/admin/login?next={}", urlencode(path))
    } else {
        "/admin/login".to_owned()
    };
    if request.headers().contains_key("hx-request") {
        // htmx swaps fragments: make it load the login page instead.
        return (
            StatusCode::UNAUTHORIZED,
            [("hx-redirect", HeaderValue::from_static("/admin/login"))],
        )
            .into_response();
    }
    Redirect::to(&target).into_response()
}

/// Query of `GET /admin/login`.
#[derive(Debug, Deserialize)]
struct LoginQuery {
    next: Option<String>,
}

/// Form of `POST /admin/login`.
#[derive(Deserialize)]
struct LoginForm {
    name: String,
    password: String,
    #[serde(default)]
    next: String,
}

/// `next` when it is a panel page, else the games page: never an open
/// redirect.
fn safe_next(next: Option<&str>) -> &str {
    match next {
        Some(n)
            if n.starts_with("/admin/")
                && !n.contains("//")
                && !n.contains('\\')
                && !n.starts_with("/admin/login") =>
        {
            n
        }
        _ => "/admin/",
    }
}

async fn login_page(
    State(state): State<AdminState>,
    auth: AuthSession<Users>,
    axum::extract::Query(query): axum::extract::Query<LoginQuery>,
) -> Result<Response, AdminError> {
    let next = safe_next(query.next.as_deref());
    if auth.user().await.is_some() {
        return Ok(Redirect::to(next).into_response());
    }
    login_form(&state, next, None, StatusCode::OK)
}

fn login_form(
    state: &AdminState,
    next: &str,
    error: Option<&str>,
    status: StatusCode,
) -> Result<Response, AdminError> {
    let html = state
        .0
        .templates
        .get_template("login.html")?
        .render(context! { next, error, v => &state.0.asset_tag })?;
    Ok((status, Html(html)).into_response())
}

async fn login(
    State(state): State<AdminState>,
    Extension(cleanup): Extension<LimiterCleanup>,
    auth: AuthSession<Users>,
    Form(form): Form<LoginForm>,
) -> Result<Response, AdminError> {
    (cleanup.0)();
    let next = safe_next(Some(&form.next)).to_owned();
    let name = form.name.clone();
    let admin = auth
        .authenticate(Credentials {
            name: form.name,
            password: form.password,
        })
        .await
        .map_err(session_error)?;
    let Some(admin) = admin else {
        warn!(name = %name, "admin login failed");
        return login_form(
            &state,
            &next,
            Some("Wrong name or password."),
            StatusCode::UNAUTHORIZED,
        );
    };
    auth.login(&admin).await.map_err(session_error)?;
    info!(admin = %admin.name(), action = "login", target = "", "admin logged in");
    Ok(Redirect::to(&next).into_response())
}

async fn logout(admin: Admin, auth: AuthSession<Users>) -> Result<Redirect, AdminError> {
    auth.logout().await.map_err(session_error)?;
    info!(admin = %admin.name(), action = "logout", target = "", "admin logged out");
    Ok(Redirect::to("/admin/login"))
}

fn session_error(e: axum_login::Error<Users>) -> AdminError {
    match e {
        axum_login::Error::Backend(e) => AdminError::Users(e),
        axum_login::Error::Session(e) => AdminError::Session(Box::new(e)),
    }
}

/// Percent-encodes a query value.
fn urlencode(value: &str) -> String {
    crate::remote::percent_encode(value)
}

/// One embedded asset: path under `/admin/assets/`, content type, bytes.
const ASSETS: [(&str, &str, &[u8]); 7] = [
    (
        "admin.css",
        "text/css; charset=utf-8",
        include_bytes!("assets/admin.css"),
    ),
    (
        "admin.js",
        "text/javascript; charset=utf-8",
        include_bytes!("assets/admin.js"),
    ),
    (
        "upload.js",
        "text/javascript; charset=utf-8",
        include_bytes!("assets/upload.js"),
    ),
    (
        "htmx/htmx.min.js",
        "text/javascript; charset=utf-8",
        include_bytes!("assets/htmx/htmx.min.js"),
    ),
    (
        "codemirror/codemirror.js",
        "text/javascript; charset=utf-8",
        include_bytes!("assets/codemirror/codemirror.js"),
    ),
    (
        "codemirror/codemirror.css",
        "text/css; charset=utf-8",
        include_bytes!("assets/codemirror/codemirror.css"),
    ),
    (
        "codemirror/toml.js",
        "text/javascript; charset=utf-8",
        include_bytes!("assets/codemirror/toml.js"),
    ),
];

/// A short hash of every asset, so their URLs change when they do.
fn asset_tag() -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for (name, _, bytes) in ASSETS {
        hasher.update(name.as_bytes());
        hasher.update(bytes);
    }
    hex::encode(&hasher.finalize()[..6])
}

/// Serves an embedded asset. Pages link them with `?v=<asset tag>`, so
/// they can be cached for good.
async fn asset(UrlPath(file): UrlPath<String>) -> Response {
    match ASSETS.iter().find(|(name, _, _)| *name == file) {
        Some((_, content_type, bytes)) => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                ),
            ],
            *bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_stays_in_the_panel() {
        assert_eq!(safe_next(Some("/admin/configs")), "/admin/configs");
        for bad in [
            "https://evil.org",
            "//evil.org",
            "/admin//evil.org",
            "/admin/\\evil",
            "/other",
            "/admin/login",
        ] {
            assert_eq!(safe_next(Some(bad)), "/admin/", "{bad}");
        }
        assert_eq!(safe_next(None), "/admin/");
    }

    #[test]
    fn templates_parse() {
        templates().unwrap();
    }
}
