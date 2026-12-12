//! Steam store API client.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;
use tracing::debug;

use crate::clients::{ClientError, GameAssetList, GameMetadata};

/// Steam accounts known to own many games, used to look up icon hashes: the
/// owned-games API is the only one that returns them.
const ICON_USER_IDS: [u64; 6] = [
    76_561_198_017_975_643,
    76_561_198_028_121_353,
    76_561_198_355_953_202,
    76_561_197_979_911_851,
    76_561_198_002_410_826,
    76_561_198_879_997_583,
];

/// `appdetails` response: one entry per requested app id.
type SteamApiResponse = HashMap<String, AppResponse>;

#[derive(Debug, Deserialize)]
struct AppResponse {
    success: bool,
    data: Option<AppData>,
}

#[derive(Debug, Deserialize, Clone)]
struct AppData {
    name: String,
    detailed_description: Option<String>,
    short_description: Option<String>,
    screenshots: Option<Vec<Screenshot>>,
    movies: Option<Vec<Movie>>,
    genres: Option<Vec<Genre>>,
}

#[derive(Debug, Deserialize, Clone)]
struct Genre {
    description: String,
}

#[derive(Debug, Deserialize, Clone)]
struct Screenshot {
    path_full: String,
}

#[derive(Debug, Deserialize, Clone)]
struct Movie {
    name: String,
    thumbnail: String,
    mp4: Option<HashMap<String, String>>,
    webm: Option<HashMap<String, String>>,
}

#[derive(Deserialize)]
struct OwnedGamesResponse {
    response: OwnedGames,
}

#[derive(Deserialize)]
struct OwnedGames {
    games: Option<Vec<OwnedGame>>,
}

#[derive(Deserialize)]
struct OwnedGame {
    img_icon_url: Option<String>,
}

/// Steam store API client.
#[derive(Debug)]
pub(crate) struct SteamClient {
    http: reqwest::Client,
    api_key: String,
    /// Languages fetched for each game, preferred first.
    languages: Vec<String>,
}

impl SteamClient {
    pub(crate) fn new(http: reqwest::Client, api_key: String, languages: Vec<String>) -> Self {
        Self {
            http,
            api_key,
            languages,
        }
    }

    async fn try_get_icon(&self, app_id: u32, user_id: u64) -> Result<Option<String>, ClientError> {
        let url = format!(
            "https://api.steampowered.com/IPlayerService/GetOwnedGames/v0001/?key={}&steamid={user_id}&include_appinfo=true&appids_filter[0]={app_id}",
            self.api_key
        );
        // The URL holds the API key: keep it out of errors, which get logged.
        let response = async {
            self.http
                .get(&url)
                .send()
                .await?
                .error_for_status()?
                .json::<OwnedGamesResponse>()
                .await
        }
        .await
        .map_err(reqwest::Error::without_url)?;
        Ok(response
            .response
            .games
            .and_then(|games| games.into_iter().next())
            .and_then(|game| game.img_icon_url))
    }

    async fn search_icon(&self, app_id: u32) -> Result<Option<String>, ClientError> {
        for uid in ICON_USER_IDS {
            if let Some(icon_hash) = self.try_get_icon(app_id, uid).await? {
                debug!("found icon hash for app {app_id} with user {uid}: {icon_hash}");
                return Ok(Some(icon_url(app_id, &icon_hash)));
            }
        }
        Ok(None)
    }

    async fn app_details(&self, app_id: u32, lang: &str) -> Result<AppData, ClientError> {
        let url = format!("https://store.steampowered.com/api/appdetails?appids={app_id}&l={lang}");
        let response = self
            .http
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .json::<SteamApiResponse>()
            .await?;
        parse_app_details(response, app_id)
    }

    /// Fetches a game in every configured language and maps it to metadata.
    /// Assets are listed, not downloaded.
    pub(crate) async fn fetch_metadata(
        &self,
        game_dir: &Path,
        app_id: u32,
        lang: &str,
    ) -> Result<(GameMetadata, GameAssetList), ClientError> {
        let mut by_lang = HashMap::new();
        for language in &self.languages {
            by_lang.insert(language.clone(), self.app_details(app_id, language).await?);
        }
        let icon = self.search_icon(app_id).await?;
        let preferred = self.languages.first().map_or("english", String::as_str);
        build_metadata(game_dir, app_id, &by_lang, preferred, lang, icon)
    }
}

fn icon_url(app_id: u32, icon_hash: &str) -> String {
    format!(
        "https://media.steampowered.com/steamcommunity/public/images/apps/{app_id}/{icon_hash}.jpg"
    )
}

fn cdn_url(app_id: u32, file: &str) -> String {
    format!("https://cdn.akamai.steamstatic.com/steam/apps/{app_id}/{file}")
}

/// Picks the app out of an `appdetails` response.
fn parse_app_details(mut response: SteamApiResponse, app_id: u32) -> Result<AppData, ClientError> {
    let app = response
        .remove(&app_id.to_string())
        .ok_or_else(|| ClientError::Api(format!("app {app_id} missing from appdetails")))?;
    match (app.success, app.data) {
        (true, Some(data)) => Ok(data),
        _ => Err(ClientError::NotFound(app_id)),
    }
}

/// Maps Steam app data to metadata and the assets to download into `game_dir`.
///
/// Text comes from `lang` (else any fetched language); images and movies come
/// from `preferred`, the first language fetched.
fn build_metadata(
    game_dir: &Path,
    app_id: u32,
    by_lang: &HashMap<String, AppData>,
    preferred: &str,
    lang: &str,
    icon: Option<String>,
) -> Result<(GameMetadata, GameAssetList), ClientError> {
    let media = by_lang
        .get(preferred)
        .or_else(|| by_lang.values().next())
        .ok_or(ClientError::NotFound(app_id))?;
    let text = by_lang.get(lang).unwrap_or(media);

    let mut assets = GameAssetList::default();
    let icon = icon.map(|url| assets.add_asset(url, game_dir.join("icon.jpg")));
    let logo = assets.add_asset(cdn_url(app_id, "logo.png"), game_dir.join("logo.png"));
    let hero = assets.add_asset(
        cdn_url(app_id, "library_hero.jpg"),
        game_dir.join("library_hero.jpg"),
    );
    let cover = assets.add_asset(
        cdn_url(app_id, "library_600x900.jpg"),
        game_dir.join("library_600x900.jpg"),
    );

    let screenshots: Vec<usize> = media
        .screenshots
        .iter()
        .flatten()
        .enumerate()
        .map(|(i, s)| {
            assets.add_asset(
                s.path_full.clone(),
                game_dir.join(format!("screenshot_{i}.jpg")),
            )
        })
        .collect();

    let movie_list = media.movies.as_deref().unwrap_or_default();
    let movies: Vec<usize> = movie_list
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let mp4 = m.mp4.as_ref().and_then(|urls| urls.get("max"));
            let (url, ext) = match mp4 {
                Some(url) => (url.clone(), "mp4"),
                None => (
                    m.webm
                        .as_ref()
                        .and_then(|urls| urls.get("max"))
                        .cloned()
                        .unwrap_or_default(),
                    "webm",
                ),
            };
            assets.add_asset(url, game_dir.join(format!("movie_{i}.{ext}")))
        })
        .collect();
    let movies_thumbnails: Vec<usize> = movie_list
        .iter()
        .map(|m| {
            assets.add_asset(
                m.thumbnail.clone(),
                game_dir.join(format!("movie_thumbnail_{}.jpg", m.name.replace(' ', "_"))),
            )
        })
        .collect();

    let tags: Vec<String> = text
        .genres
        .iter()
        .flatten()
        .map(|g| g.description.clone())
        .collect();

    let metadata = GameMetadata {
        store_pages: Some(vec![format!("https://store.steampowered.com/app/{app_id}")]),
        name: Some(text.name.clone()),
        icon,
        logo: Some(logo),
        hero: Some(hero),
        cover: Some(cover),
        description: text.detailed_description.clone(),
        short_description: text.short_description.clone(),
        screenshots: non_empty(screenshots),
        movies: non_empty(movies),
        movies_thumbnails: non_empty(movies_thumbnails),
        tags: non_empty(tags),
        assets: assets.asset_paths(),
    };
    Ok((metadata, assets))
}

fn non_empty<T>(v: Vec<T>) -> Option<Vec<T>> {
    if v.is_empty() { None } else { Some(v) }
}

