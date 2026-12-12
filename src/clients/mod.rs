//! Steam and IGDB clients, the on-disk cache and the metadata they produce.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

mod igdb;
mod steam;

use crate::clients::igdb::IgdbClient;
use crate::clients::steam::SteamClient;

/// Total time allowed for one Steam or IGDB API call.
const API_TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed to open a connection, for API calls and asset downloads.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest pause between two reads of an asset download. Movies can be large,
/// so downloads get no total timeout, only this one.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Errors returned by the metadata clients.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    /// Required environment variables are not set.
    #[error("missing environment variables: {}", .0.join(", "))]
    MissingEnv(Vec<&'static str>),
    /// The request named a client other than `steam` or `igdb`.
    #[error("unknown metadata client `{0}`")]
    UnknownClient(String),
    /// The remote API has no data for this game.
    #[error("no data for game {0}")]
    NotFound(u32),
    /// The remote API answered, but not with what we expected.
    #[error("unexpected API response: {0}")]
    Api(String),
    /// An asset download answered with an error status.
    #[error("downloading {url} failed with HTTP {status}")]
    HttpStatus {
        /// The asset URL.
        url: String,
        /// The status the server answered with.
        status: reqwest::StatusCode,
    },
    /// An asset target path has no parent directory.
    #[error("asset path {0} has no parent directory")]
    NoParent(PathBuf),
    /// An HTTP request failed.
    #[error("HTTP request failed")]
    Http(#[from] reqwest::Error),
    /// A file could not be read or written.
    #[error("file I/O failed")]
    Io(#[from] std::io::Error),
    /// JSON could not be parsed or written.
    #[error("invalid JSON")]
    Json(#[from] serde_json::Error),
    /// A trailer could not be downloaded with `rusty_ytdl`.
    #[cfg(feature = "youtube")]
    #[error("YouTube download failed")]
    Youtube(#[from] rusty_ytdl::VideoError),
    /// A download task panicked or was cancelled.
    #[error("download task failed")]
    Join(#[from] tokio::task::JoinError),
}

/// The metadata source a game id belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientKind {
    Igdb,
    Steam,
}

impl ClientKind {
    /// Directory name under the resources dir.
    fn dir_name(self) -> &'static str {
        match self {
            Self::Igdb => "igdb",
            Self::Steam => "steam",
        }
    }
}

impl FromStr for ClientKind {
    type Err = ClientError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "igdb" => Ok(Self::Igdb),
            "steam" => Ok(Self::Steam),
            _ => Err(ClientError::UnknownClient(s.to_owned())),
        }
    }
}

/// One game to look up, as sent by the launcher.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ApiClient {
    /// The game id in that client (Steam app id or IGDB game id).
    pub id: u32,
    /// The client name: `steam` or `igdb` (case-insensitive).
    pub client: String,
}

/// A remote file to save under the resources dir.
#[derive(Debug, Clone)]
pub(crate) struct GameAsset {
    pub(crate) url: String,
    pub(crate) file_path: PathBuf,
}

impl GameAsset {
    async fn download(&self, http: &reqwest::Client) -> Result<(), ClientError> {
        debug!("downloading asset from {}", self.url);
        let parent = self
            .file_path
            .parent()
            .ok_or_else(|| ClientError::NoParent(self.file_path.clone()))?;
        fs::create_dir_all(parent).await?;

        #[cfg(feature = "youtube")]
        if self.url.contains("youtube.com") {
            let video = rusty_ytdl::Video::new(&self.url)?;
            video.download(&self.file_path).await?;
            return Ok(());
        }

        let response = http.get(&self.url).send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(ClientError::HttpStatus {
                url: self.url.clone(),
                status,
            });
        }
        let bytes = response.bytes().await?;
        fs::write(&self.file_path, bytes).await?;
        Ok(())
    }
}

/// The assets of one game; [`GameMetadata`] fields are indices into it.
#[derive(Debug, Clone, Default)]
pub(crate) struct GameAssetList {
    pub(crate) assets: Vec<GameAsset>,
}

impl GameAssetList {
    /// Adds an asset and returns its index.
    pub(crate) fn add_asset(&mut self, url: String, file_path: PathBuf) -> usize {
        self.assets.push(GameAsset { url, file_path });
        self.assets.len() - 1
    }

    /// Downloads every asset in parallel. A failed asset is logged and
    /// skipped, so one missing image doesn't lose the whole game.
    async fn download_all(&self, http: &reqwest::Client) -> Result<(), ClientError> {
        let mut tasks = JoinSet::new();
        for asset in &self.assets {
            let asset = asset.clone();
            let http = http.clone();
            tasks.spawn(async move {
                if let Err(e) = asset.download(&http).await {
                    warn!(url = %asset.url, error = %ErrorChain(&e), "asset download failed");
                }
            });
        }
        while let Some(result) = tasks.join_next().await {
            result?;
        }
        Ok(())
    }

    pub(crate) fn asset_paths(&self) -> Vec<String> {
        self.assets
            .iter()
            .map(|asset| asset.file_path.to_string_lossy().into_owned())
            .collect()
    }
}

/// Game metadata returned to the launcher and cached as `data.json`.
///
/// Image and movie fields are indices into [`GameMetadata::assets`].
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct GameMetadata {
    /// Store page URLs.
    pub store_pages: Option<Vec<String>>,
    /// Display name.
    pub name: Option<String>,
    /// Small square icon.
    pub icon: Option<usize>,
    /// Transparent logo.
    pub logo: Option<usize>,
    /// Wide hero image.
    pub hero: Option<usize>,
    /// Portrait cover (600x900).
    pub cover: Option<usize>,
    /// Long description (HTML for Steam).
    pub description: Option<String>,
    /// One-paragraph description.
    pub short_description: Option<String>,
    /// Screenshots.
    pub screenshots: Option<Vec<usize>>,
    /// Trailers.
    pub movies: Option<Vec<usize>>,
    /// Trailer thumbnails.
    pub movies_thumbnails: Option<Vec<usize>>,
    /// Genres.
    pub tags: Option<Vec<String>>,
    /// Asset file paths, relative to the server's working directory.
    pub assets: Vec<String>,
}

/// API keys, read from the environment only (never from arguments).
#[derive(Clone)]
pub struct Credentials {
    igdb_id: String,
    igdb_secret: String,
    steam_key: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("igdb_id", &self.igdb_id)
            .finish_non_exhaustive()
    }
}

impl Credentials {
    /// Builds credentials from explicit values.
    pub fn new(
        igdb_id: impl Into<String>,
        igdb_secret: impl Into<String>,
        steam_key: impl Into<String>,
    ) -> Self {
        Self {
            igdb_id: igdb_id.into(),
            igdb_secret: igdb_secret.into(),
            steam_key: steam_key.into(),
        }
    }

    /// Reads `IGDB_ID`, `IGDB_SECRET` and `STEAM_KEY`.
    ///
    /// # Errors
    ///
    /// [`ClientError::MissingEnv`] listing every variable that is unset or empty.
    pub fn from_env() -> Result<Self, ClientError> {
        let mut missing = Vec::new();
        let mut var = |name: &'static str| {
            let value = std::env::var(name).unwrap_or_default();
            if value.is_empty() {
                missing.push(name);
            }
            value
        };
        let credentials = Self::new(var("IGDB_ID"), var("IGDB_SECRET"), var("STEAM_KEY"));
        if missing.is_empty() {
            Ok(credentials)
        } else {
            Err(ClientError::MissingEnv(missing))
        }
    }
}

/// The Steam and IGDB clients plus the resources dir they cache into.
#[derive(Debug)]
pub struct ApiClients {
    resources_path: PathBuf,
    downloads: reqwest::Client,
    igdb: IgdbClient,
    steam: SteamClient,
}

impl ApiClients {
    /// Builds the clients. Makes no network call: IGDB logs in on first use.
    ///
    /// `lang` is the Steam language fetched first; English is always fetched too,
    /// as a fallback.
    pub fn new(
        resources: impl Into<PathBuf>,
        credentials: Credentials,
        lang: &str,
    ) -> Result<Self, ClientError> {
        let api = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(API_TIMEOUT)
            .build()?;
        let downloads = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()?;
        let mut languages = vec![lang.to_owned()];
        if lang != "english" {
            languages.push("english".to_owned());
        }
        Ok(Self {
            resources_path: resources.into(),
            downloads,
            igdb: IgdbClient::new(api.clone(), credentials.igdb_id, credentials.igdb_secret),
            steam: SteamClient::new(api, credentials.steam_key, languages),
        })
    }

    /// Returns a game's metadata: from `<resources>/<client>/<id>/data.json` if
    /// cached, else from the API, downloading its assets and writing the cache.
    pub async fn fetch_game_metadata(
        &mut self,
        api: &ApiClient,
        lang: &str,
    ) -> Result<GameMetadata, ClientError> {
        let kind: ClientKind = api.client.parse()?;
        let game_dir = self
            .resources_path
            .join(kind.dir_name())
            .join(api.id.to_string());
        info!("fetching metadata for {} (id {})", api.client, api.id);

        let data_json_path = game_dir.join("data.json");
        if fs::try_exists(&data_json_path).await? {
            debug!(
                "loaded metadata from cache for {} (id {})",
                api.client, api.id
            );
            let data = fs::read_to_string(&data_json_path).await?;
            return Ok(serde_json::from_str(&data)?);
        }

        debug!(
            "fetching metadata from API for {} (id {})",
            api.client, api.id
        );
        let (metadata, assets) = match kind {
            ClientKind::Igdb => self.igdb.fetch_metadata(&game_dir, api.id).await?,
            ClientKind::Steam => self.steam.fetch_metadata(&game_dir, api.id, lang).await?,
        };
        assets.download_all(&self.downloads).await?;
        fs::create_dir_all(&game_dir).await?;
        fs::write(&data_json_path, serde_json::to_string_pretty(&metadata)?).await?;
        Ok(metadata)
    }
}

/// Displays an error with its whole `source()` chain, for logs.
#[derive(Debug)]
pub struct ErrorChain<'a>(pub &'a (dyn std::error::Error + 'static));

impl std::fmt::Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)?;
        let mut source = self.0.source();
        while let Some(err) = source {
            write!(f, ": {err}")?;
            source = err.source();
        }
        Ok(())
    }
}
