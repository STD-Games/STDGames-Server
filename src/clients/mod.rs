//! Steam and IGDB clients, the on-disk cache and the metadata they produce.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

mod ids;
mod igdb;
mod steam;

pub use crate::clients::ids::{ClientKind, GameId, InvalidLang, Lang};
use crate::clients::igdb::IgdbClient;
use crate::clients::steam::SteamClient;
use crate::locks::KeyedLocks;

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

/// One game to look up, as sent by the launcher.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ApiClient {
    /// The game id in that client (Steam app id or IGDB game id).
    pub id: u32,
    /// The client name: `steam` or `igdb` (case-insensitive).
    pub client: String,
}

impl ApiClient {
    /// Parses the client name.
    ///
    /// # Errors
    ///
    /// [`ClientError::UnknownClient`] if it's neither `steam` nor `igdb`.
    pub fn game_id(&self) -> Result<GameId, ClientError> {
        Ok(GameId {
            client: self.client.parse()?,
            id: self.id,
        })
    }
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
    /// Steam store header capsule (460x215). Absent from caches written
    /// before it existed, and left out of the JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<usize>,
    /// Long description (HTML for Steam).
    pub description: Option<String>,
    /// One-paragraph description.
    pub short_description: Option<String>,
    /// Screenshots.
    pub screenshots: Option<Vec<usize>>,
    /// Trailers.
    pub movies: Option<Vec<usize>>,
    /// Trailers streamed from their source (absolute URLs, not cached), in
    /// place of `movies`; their thumbnails are `movies_thumbnails`, in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movie_streams: Option<Vec<String>>,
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
///
/// Every method takes `&self`: share it in an `Arc`. Different games are
/// fetched in parallel; concurrent requests for the same game fetch it once.
#[derive(Debug)]
pub struct ApiClients {
    resources_path: PathBuf,
    default_lang: Lang,
    downloads: reqwest::Client,
    igdb: IgdbClient,
    steam: SteamClient,
    /// Held while a game is fetched from its API and cached.
    fetching: KeyedLocks<GameId>,
}

impl ApiClients {
    /// Builds the clients. Makes no network call: IGDB logs in on first use.
    ///
    /// `default_lang` is the language of games cached as `data.json`; English
    /// is always fetched too, as a fallback for missing Steam texts.
    pub fn new(
        resources: impl Into<PathBuf>,
        credentials: Credentials,
        default_lang: Lang,
    ) -> Result<Self, ClientError> {
        let api = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(API_TIMEOUT)
            .build()?;
        let downloads = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()?;
        Ok(Self {
            resources_path: resources.into(),
            default_lang,
            downloads,
            igdb: IgdbClient::new(api.clone(), credentials.igdb_id, credentials.igdb_secret),
            steam: SteamClient::new(api, credentials.steam_key),
            fetching: KeyedLocks::new(),
        })
    }

    /// The resources dir the games are cached into.
    pub fn resources(&self) -> &Path {
        &self.resources_path
    }

    /// The language used when a request names none.
    pub fn default_lang(&self) -> &Lang {
        &self.default_lang
    }

    /// Returns a game's metadata: from its cache file if there is one, else
    /// from the API, downloading its assets and writing the cache.
    ///
    /// The cache file is `<resources>/<client>/<id>/data.json`, or
    /// `data.<lang>.json` for a Steam game in another language than the
    /// default one. IGDB only has English texts, so `lang` doesn't apply to it.
    ///
    /// # Errors
    ///
    /// [`ClientError::NotFound`] if the API doesn't know the game; other
    /// variants for API, network and file errors.
    pub async fn fetch_game_metadata(
        &self,
        game: GameId,
        lang: &Lang,
    ) -> Result<GameMetadata, ClientError> {
        let game_dir = self
            .resources_path
            .join(game.client.as_str())
            .join(game.id.to_string());
        let data_json_path = game_dir.join(self.cache_file_name(game.client, lang));
        info!("fetching metadata for {game} in {lang}");

        if let Some(metadata) = read_cache(&data_json_path).await?
            && !stale(game, &game_dir, &metadata)
        {
            debug!("loaded metadata from cache for {game}");
            return Ok(metadata);
        }
        let _fetching = self.fetching.lock(game).await;
        // Another request may have cached it while we waited for the lock.
        if let Some(metadata) = read_cache(&data_json_path).await?
            && !stale(game, &game_dir, &metadata)
        {
            debug!("loaded metadata from cache for {game} after waiting");
            return Ok(metadata);
        }

        debug!("fetching metadata from API for {game}");
        let (metadata, assets) = match game.client {
            ClientKind::Igdb => self.igdb.fetch_metadata(&game_dir, game.id).await?,
            ClientKind::Steam => self.steam.fetch_metadata(&game_dir, game.id, lang).await?,
        };
        assets.download_all(&self.downloads).await?;
        fs::create_dir_all(&game_dir).await?;
        write_atomic(&data_json_path, &serde_json::to_vec_pretty(&metadata)?).await?;
        Ok(metadata)
    }

    fn cache_file_name(&self, client: ClientKind, lang: &Lang) -> String {
        match client {
            ClientKind::Steam if *lang != self.default_lang => format!("data.{lang}.json"),
            ClientKind::Steam | ClientKind::Igdb => "data.json".to_owned(),
        }
    }
}

/// A Steam cache from before trailers were streamed: its trailer files were
/// never downloaded (Steam serves no single files any more), so it is fetched
/// again.
fn stale(game: GameId, game_dir: &Path, metadata: &GameMetadata) -> bool {
    game.client == ClientKind::Steam
        && metadata.movies.iter().flatten().any(|&i| {
            metadata
                .assets
                .get(i)
                .and_then(|path| Path::new(path).file_name())
                .is_none_or(|file| !game_dir.join(file).is_file())
        })
}

/// Reads a cached `data.json`; `None` if there is none.
async fn read_cache(path: &Path) -> Result<Option<GameMetadata>, ClientError> {
    match fs::read(path).await {
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Writes `path` through a temp file and a rename, so readers that don't take
/// the game's lock never see a half-written file.
async fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), ClientError> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, contents).await?;
    fs::rename(&tmp, path).await?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn steam(movies: Option<Vec<usize>>, assets: &[&str]) -> GameMetadata {
        GameMetadata {
            store_pages: None,
            name: None,
            icon: None,
            logo: None,
            hero: None,
            cover: None,
            header: None,
            description: None,
            short_description: None,
            screenshots: None,
            movies,
            movie_streams: None,
            movies_thumbnails: None,
            tags: None,
            assets: assets.iter().map(|&a| a.to_owned()).collect(),
        }
    }

    #[test]
    fn a_cache_missing_its_trailer_files_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let game: GameId = GameId {
            client: ClientKind::Steam,
            id: 1,
        };
        assert!(!stale(game, dir.path(), &steam(None, &[])));
        let cached = steam(Some(vec![0]), &["old/root/movie_0.webm"]);
        assert!(stale(game, dir.path(), &cached));
        std::fs::write(dir.path().join("movie_0.webm"), b"").unwrap();
        assert!(!stale(game, dir.path(), &cached));
        let igdb = GameId {
            client: ClientKind::Igdb,
            id: 1,
        };
        assert!(!stale(
            igdb,
            dir.path(),
            &steam(Some(vec![0]), &["x/gone.mp4"])
        ));
    }
}
