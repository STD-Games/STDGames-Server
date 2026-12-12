//! The gamefetch admin API client, and the upload tickets the panel signs.
//!
//! See `ADMIN-CONTRACT.md` in the `STDGames` repo: every call carries
//! `Authorization: Bearer <admin key>`; browsers only ever get a ticket
//! scoped to one upload.

use std::fmt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use thiserror::Error;

/// Total time allowed for one admin API call.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed to open a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a ticket stays valid.
pub const TICKET_LIFETIME: Duration = Duration::from_secs(24 * 3600);
/// Shortest admin key accepted, as the contract asks.
const MIN_KEY_LEN: usize = 32;

/// An error talking to gamefetch.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GamefetchError {
    /// The URL is not `https://` (or `http://` to a loopback host).
    #[error("gamefetch URL `{0}` must be https:// (http:// only for loopback)")]
    InsecureUrl(String),
    /// The URL doesn't parse.
    #[error("invalid gamefetch URL `{0}`")]
    BadUrl(String),
    /// The admin key is too short.
    #[error("the gamefetch admin key must be at least {MIN_KEY_LEN} characters")]
    ShortKey,
    /// The extra CA file can't be read or parsed.
    #[error("cannot load the gamefetch CA {path}")]
    Ca {
        /// The CA file.
        path: String,
        /// Why.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The request failed (network, TLS, timeout, bad JSON).
    #[error("gamefetch request failed")]
    Http(#[from] reqwest::Error),
    /// gamefetch answered with an error status.
    #[error("gamefetch answered {status}: {message}")]
    Status {
        /// The status.
        status: StatusCode,
        /// Its `{"error"}` message, or the body.
        message: String,
    },
}

impl GamefetchError {
    /// The status gamefetch answered with, if it answered.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }
}

/// The admin key, hidden from `Debug`.
#[derive(Clone)]
struct AdminKey(String);

impl fmt::Debug for AdminKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdminKey(..)")
    }
}

/// One published version, from `GET /admin/v1/games`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// Its label.
    pub version: String,
    /// Its manifest id.
    pub manifest: String,
    /// When it was published, in Unix seconds.
    pub published: u64,
    /// Size of its files in bytes.
    pub size: u64,
}

/// A game and its versions, from `GET /admin/v1/games`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteGame {
    /// The game id.
    pub game: String,
    /// The manifest launchers install.
    pub latest: String,
    /// Every kept version, newest last.
    pub versions: Vec<Release>,
}

impl RemoteGame {
    /// The version whose manifest is `latest` (else the newest one).
    pub fn latest_release(&self) -> Option<&Release> {
        self.versions
            .iter()
            .rev()
            .find(|r| r.manifest == self.latest)
            .or_else(|| self.versions.last())
    }
}

/// A folder of the import dir, from `GET /admin/v1/imports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    /// Its name.
    pub name: String,
    /// Total size in bytes.
    pub size: u64,
    /// Number of files.
    pub files: u64,
}

/// A publish job, from `GET /admin/v1/jobs/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// Its id.
    pub id: String,
    /// The game.
    pub game: String,
    /// The version label.
    pub version: String,
    /// `queued`, `running`, `done` or `failed`.
    pub state: String,
    /// The summary line or the error.
    #[serde(default)]
    pub message: Option<String>,
}

impl Job {
    /// Whether the job may still change.
    pub fn pending(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "running")
    }
}

/// What `POST /admin/v1/gc` removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collected {
    /// Versions dropped.
    pub versions: u64,
    /// Manifests deleted.
    pub manifests: u64,
    /// Chunks deleted.
    pub chunks: u64,
    /// Bytes freed.
    pub bytes: u64,
}

/// A download token's owner and games, from `GET /admin/v1/tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    /// Its name.
    pub name: String,
    /// The games it may download (`*` = all).
    pub games: Vec<String>,
}

/// What a publish asks for.
#[derive(Debug, Clone, Serialize)]
pub struct Publish<'a> {
    /// The game.
    pub game: &'a str,
    /// The version label.
    pub version: &'a str,
    /// The import folder.
    pub import: &'a str,
    /// Remove the folder once published.
    pub delete_import: bool,
}

/// A signed upload ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ticket {
    /// The whole ticket, sent as `Authorization: Ticket <ticket>`.
    pub ticket: String,
    /// The upload id it is scoped to.
    pub upload: String,
    /// Unix seconds after which it is refused.
    pub expiry: u64,
}

/// Client of gamefetch's admin API.
#[derive(Debug, Clone)]
pub struct Gamefetch {
    base: Url,
    key: AdminKey,
    http: reqwest::Client,
}

impl Gamefetch {
    /// Checks the settings and builds the HTTP client. Makes no call.
    ///
    /// `ca` is an extra PEM root to trust, for a games host with an internal CA.
    ///
    /// # Errors
    ///
    /// When the URL isn't `https://` (or loopback `http://`), the key is
    /// shorter than 32 chars, or the CA can't be loaded.
    pub fn new(url: &str, key: &str, ca: Option<&Path>) -> Result<Self, GamefetchError> {
        let trimmed = url.trim_end_matches('/');
        let base = Url::parse(trimmed).map_err(|_| GamefetchError::BadUrl(url.to_owned()))?;
        if base.cannot_be_a_base() || base.host_str().is_none() {
            return Err(GamefetchError::BadUrl(url.to_owned()));
        }
        if !is_secure(&base) {
            return Err(GamefetchError::InsecureUrl(url.to_owned()));
        }
        if key.len() < MIN_KEY_LEN {
            return Err(GamefetchError::ShortKey);
        }
        let mut builder = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT)
            // The key must never follow a redirect anywhere.
            .redirect(reqwest::redirect::Policy::none());
        if let Some(path) = ca {
            let ca_error = |source: Box<dyn std::error::Error + Send + Sync>| GamefetchError::Ca {
                path: path.display().to_string(),
                source,
            };
            let pem = std::fs::read(path).map_err(|e| ca_error(e.into()))?;
            let cert = reqwest::Certificate::from_pem(&pem).map_err(|e| ca_error(e.into()))?;
            builder = builder.add_root_certificate(cert);
        }
        Ok(Self {
            base,
            key: AdminKey(key.to_owned()),
            http: builder.build()?,
        })
    }

    /// The origin browsers upload to (`https://host[:port]`), for the CSP.
    pub fn origin(&self) -> String {
        self.base.origin().ascii_serialization()
    }

    /// The URL of an upload, which `upload.js` appends `/files/...` and
    /// `/finish` to.
    pub fn upload_url(&self, upload: &str) -> String {
        self.url(&["admin", "v1", "uploads", upload]).to_string()
    }

    /// Signs a ticket for a new upload of `game` `version`, valid
    /// [`TICKET_LIFETIME`].
    ///
    /// # Errors
    ///
    /// When the OS has no randomness to give.
    pub fn ticket(&self, game: &str, version: &str) -> Result<Ticket, getrandom::Error> {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id)?;
        let expiry = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .saturating_add(TICKET_LIFETIME.as_secs());
        Ok(sign_ticket(
            &self.key.0,
            &hex::encode(id),
            game,
            version,
            expiry,
        ))
    }

    /// `GET /admin/v1/games`.
    ///
    /// # Errors
    ///
    /// On network errors or an error status.
    pub async fn games(&self) -> Result<Vec<RemoteGame>, GamefetchError> {
        self.call(Method::GET, &["games"], None).await
    }

    /// `GET /admin/v1/imports`.
    ///
    /// # Errors
    ///
    /// On network errors or an error status.
    pub async fn imports(&self) -> Result<Vec<Import>, GamefetchError> {
        self.call(Method::GET, &["imports"], None).await
    }

    /// `DELETE /admin/v1/imports/{name}`.
    ///
    /// # Errors
    ///
    /// On network errors or an error status (`404` if missing).
    pub async fn delete_import(&self, name: &str) -> Result<(), GamefetchError> {
        self.call_empty(Method::DELETE, &["imports", name], None)
            .await
    }

    /// `POST /admin/v1/publish`; returns the job id.
    ///
    /// # Errors
    ///
    /// On network errors or an error status.
    pub async fn publish(&self, publish: &Publish<'_>) -> Result<String, GamefetchError> {
        #[derive(Deserialize)]
        struct Queued {
            job: String,
        }
        let body = serde_json::to_value(publish).map_err(|e| GamefetchError::Status {
            status: StatusCode::BAD_REQUEST,
            message: e.to_string(),
        })?;
        let queued: Queued = self.call(Method::POST, &["publish"], Some(body)).await?;
        Ok(queued.job)
    }

    /// `GET /admin/v1/jobs/{id}`.
    ///
    /// # Errors
    ///
    /// On network errors or an error status (`404` for an unknown job).
    pub async fn job(&self, id: &str) -> Result<Job, GamefetchError> {
        self.call(Method::GET, &["jobs", id], None).await
    }

    /// `POST /admin/v1/gc`.
    ///
    /// # Errors
    ///
    /// On network errors or an error status.
    pub async fn gc(&self, keep: u32) -> Result<Collected, GamefetchError> {
        self.call(Method::POST, &["gc"], Some(json!({ "keep": keep })))
            .await
    }

    /// `GET /admin/v1/tokens`.
    ///
    /// # Errors
    ///
    /// On network errors or an error status.
    pub async fn tokens(&self) -> Result<Vec<Token>, GamefetchError> {
        self.call(Method::GET, &["tokens"], None).await
    }

    /// `POST /admin/v1/tokens`; returns the new token, shown only once.
    ///
    /// # Errors
    ///
    /// On network errors or an error status (`409` if the name exists).
    pub async fn add_token(&self, name: &str, games: &[String]) -> Result<String, GamefetchError> {
        #[derive(Deserialize)]
        struct Created {
            token: String,
        }
        let created: Created = self
            .call(
                Method::POST,
                &["tokens"],
                Some(json!({ "name": name, "games": games })),
            )
            .await?;
        Ok(created.token)
    }

    /// `DELETE /admin/v1/tokens/{name}`.
    ///
    /// # Errors
    ///
    /// On network errors or an error status (`404` if unknown).
    pub async fn remove_token(&self, name: &str) -> Result<(), GamefetchError> {
        self.call_empty(Method::DELETE, &["tokens", name], None)
            .await
    }

    /// `base/segments...`, each segment percent-encoded.
    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        url
    }

    async fn send(
        &self,
        method: Method,
        route: &[&str],
        body: Option<serde_json::Value>,
    ) -> Result<reqwest::Response, GamefetchError> {
        let mut segments = vec!["admin", "v1"];
        segments.extend_from_slice(route);
        let mut request = self
            .http
            .request(method, self.url(&segments))
            .bearer_auth(&self.key.0);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error")?.as_str().map(str::to_owned))
            .unwrap_or_else(|| text.chars().take(200).collect());
        Err(GamefetchError::Status { status, message })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        route: &[&str],
        body: Option<serde_json::Value>,
    ) -> Result<T, GamefetchError> {
        Ok(self.send(method, route, body).await?.json().await?)
    }

    async fn call_empty(
        &self,
        method: Method,
        route: &[&str],
        body: Option<serde_json::Value>,
    ) -> Result<(), GamefetchError> {
        self.send(method, route, body).await.map(drop)
    }
}

/// Whether `url` is `https://`, or `http://` to a loopback host.
fn is_secure(url: &Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    }
}

/// Builds a ticket as the contract defines it:
/// `v1:{upload}:{game}:{hex(version)}:{expiry}:{hex(mac)}`, where
/// `mac = HMAC-SHA256(key, "{upload}|{game}|{version}|{expiry}")`.
///
/// # Examples
///
/// ```
/// use stdgames_server::admin::gamefetch::sign_ticket;
///
/// let t = sign_ticket("k", "00112233445566778899aabbccddeeff", "repo", "1.0", 1_700_000_000);
/// assert!(t.ticket.starts_with("v1:00112233445566778899aabbccddeeff:repo:312e30:1700000000:"));
/// ```
pub fn sign_ticket(key: &str, upload: &str, game: &str, version: &str, expiry: u64) -> Ticket {
    // HMAC takes keys of any length.
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key.as_bytes())
        .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
    mac.update(format!("{upload}|{game}|{version}|{expiry}").as_bytes());
    let tag = hex::encode(mac.finalize().into_bytes());
    Ticket {
        ticket: format!("v1:{upload}:{game}:{}:{expiry}:{tag}", hex::encode(version)),
        upload: upload.to_owned(),
        expiry,
    }
}

/// Checks a version label: 1 to 64 chars from `[A-Za-z0-9._-]`.
pub fn check_version(version: &str) -> bool {
    (1..=64).contains(&version.len())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_loopback_http() {
        let key = "k".repeat(32);
        for ok in [
            "https://dl.example.org",
            "https://dl.example.org/",
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://[::1]:1",
        ] {
            assert!(Gamefetch::new(ok, &key, None).is_ok(), "{ok}");
        }
        for bad in [
            "http://dl.example.org",
            "http://10.0.0.1",
            "ftp://x",
            "nope",
        ] {
            assert!(Gamefetch::new(bad, &key, None).is_err(), "{bad}");
        }
        assert!(matches!(
            Gamefetch::new("https://x", "short", None),
            Err(GamefetchError::ShortKey)
        ));
    }

    #[test]
    fn urls_encode_segments() {
        let g = Gamefetch::new("https://dl.example.org/fetch/", &"k".repeat(32), None).unwrap();
        assert_eq!(g.origin(), "https://dl.example.org");
        assert_eq!(
            g.url(&["admin", "v1", "tokens", "a b/c"]).as_str(),
            "https://dl.example.org/fetch/admin/v1/tokens/a%20b%2Fc"
        );
        assert_eq!(
            g.upload_url("ab"),
            "https://dl.example.org/fetch/admin/v1/uploads/ab"
        );
    }

    #[test]
    fn tickets_are_fresh_and_scoped() {
        let g = Gamefetch::new("https://x", &"k".repeat(32), None).unwrap();
        let a = g.ticket("repo", "1.0").unwrap();
        let b = g.ticket("repo", "1.0").unwrap();
        assert_ne!(a.upload, b.upload);
        assert_eq!(a.upload.len(), 32);
        assert!(
            a.ticket
                .starts_with(&format!("v1:{}:repo:312e30:", a.upload))
        );
    }

    #[test]
    fn version_labels() {
        assert!(check_version("1.0.2-beta_3"));
        assert!(!check_version(""));
        assert!(!check_version("a/b"));
        assert!(!check_version(&"a".repeat(65)));
    }
}
