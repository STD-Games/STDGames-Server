//! Steam store API client.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;
use tracing::debug;

use crate::clients::ids::ENGLISH;
use crate::clients::{ClientError, GameAssetList, GameMetadata, Lang};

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
    /// HLS stream: what Steam serves trailers as now.
    hls_h264: Option<String>,
    /// DASH stream.
    dash_h264: Option<String>,
    /// Single files, from before Steam moved to streams.
    mp4: Option<HashMap<String, String>>,
    webm: Option<HashMap<String, String>>,
}

impl Movie {
    /// The trailer's best URL: the HLS stream, else DASH, else a single file.
    fn stream(&self) -> Option<String> {
        let file = |urls: &Option<HashMap<String, String>>| {
            urls.as_ref().and_then(|urls| urls.get("max")).cloned()
        };
        self.hls_h264
            .clone()
            .or_else(|| self.dash_h264.clone())
            .or_else(|| file(&self.mp4))
            .or_else(|| file(&self.webm))
    }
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
}

impl SteamClient {
    pub(crate) fn new(http: reqwest::Client, api_key: String) -> Self {
        Self { http, api_key }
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

    /// Fetches a game in `lang` and in English (the fallback for missing
    /// texts) and maps it to metadata. Assets are listed, not downloaded.
    pub(crate) async fn fetch_metadata(
        &self,
        game_dir: &Path,
        app_id: u32,
        lang: &Lang,
    ) -> Result<(GameMetadata, GameAssetList), ClientError> {
        let lang = lang.as_str();
        let mut by_lang = HashMap::new();
        for language in [lang, ENGLISH] {
            if !by_lang.contains_key(language) {
                by_lang.insert(
                    language.to_owned(),
                    self.app_details(app_id, language).await?,
                );
            }
        }
        let icon = self.search_icon(app_id).await?;
        build_metadata(game_dir, app_id, &by_lang, lang, lang, icon)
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
    let header = assets.add_asset(cdn_url(app_id, "header.jpg"), game_dir.join("header.jpg"));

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

    // Trailers are streamed from Steam, not cached: Steam only serves them
    // as HLS/DASH streams now, which are many files each.
    let movie_list: Vec<(&Movie, String)> = media
        .movies
        .iter()
        .flatten()
        .filter_map(|m| Some((m, m.stream()?)))
        .collect();
    let movie_streams: Vec<String> = movie_list.iter().map(|(_, url)| url.clone()).collect();
    let movies_thumbnails: Vec<usize> = movie_list
        .iter()
        .map(|(m, _)| {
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
        header: Some(header),
        description: text.detailed_description.clone(),
        short_description: text.short_description.clone(),
        screenshots: non_empty(screenshots),
        movies: None,
        movie_streams: non_empty(movie_streams),
        movies_thumbnails: non_empty(movies_thumbnails),
        tags: non_empty(tags),
        assets: assets.asset_paths(),
    };
    Ok((metadata, assets))
}

fn non_empty<T>(v: Vec<T>) -> Option<Vec<T>> {
    if v.is_empty() { None } else { Some(v) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPDETAILS_FR: &str = include_str!("../../tests/fixtures/steam_appdetails_french.json");
    const APPDETAILS_EN: &str = include_str!("../../tests/fixtures/steam_appdetails_english.json");
    const APP_ID: u32 = 413_150;

    fn fixture(json: &str) -> AppData {
        let response: SteamApiResponse = serde_json::from_str(json).unwrap();
        parse_app_details(response, APP_ID).unwrap()
    }

    fn both_langs() -> HashMap<String, AppData> {
        HashMap::from([
            ("french".to_owned(), fixture(APPDETAILS_FR)),
            ("english".to_owned(), fixture(APPDETAILS_EN)),
        ])
    }

    #[test]
    fn maps_app_details_to_metadata() {
        let dir = Path::new("resources/steam/413150");
        let icon = Some(icon_url(APP_ID, "abc123"));
        let (meta, assets) =
            build_metadata(dir, APP_ID, &both_langs(), "french", "french", icon).unwrap();

        assert_eq!(meta.name.as_deref(), Some("Stardew Valley"));
        assert_eq!(
            meta.short_description.as_deref(),
            Some("Vous avez hérité de l'ancienne ferme de votre grand-père.")
        );
        assert_eq!(
            meta.store_pages,
            Some(vec!["https://store.steampowered.com/app/413150".to_owned()])
        );
        assert_eq!(
            meta.tags,
            Some(vec!["Indépendant".to_owned(), "RPG".to_owned()])
        );
        assert_eq!(meta.icon, Some(0));
        assert_eq!(meta.logo, Some(1));
        assert_eq!(meta.hero, Some(2));
        assert_eq!(meta.cover, Some(3));
        assert_eq!(meta.header, Some(4));
        assert_eq!(meta.screenshots, Some(vec![5, 6]));
        // Trailers are streamed, never downloaded.
        assert_eq!(meta.movies, None);
        assert_eq!(
            meta.movie_streams,
            Some(vec![
                "http://video.akamai.steamstatic.com/store_trailers/256660296/movie_max.mp4"
                    .to_owned()
            ])
        );
        assert_eq!(meta.movies_thumbnails, Some(vec![7]));
        assert_eq!(
            meta.assets,
            vec![
                "resources/steam/413150/icon.jpg",
                "resources/steam/413150/logo.png",
                "resources/steam/413150/library_hero.jpg",
                "resources/steam/413150/library_600x900.jpg",
                "resources/steam/413150/header.jpg",
                "resources/steam/413150/screenshot_0.jpg",
                "resources/steam/413150/screenshot_1.jpg",
                "resources/steam/413150/movie_thumbnail_Stardew_Valley_Trailer.jpg",
            ]
        );
        assert_eq!(
            assets.assets[0].url,
            "https://media.steampowered.com/steamcommunity/public/images/apps/413150/abc123.jpg"
        );
        assert_eq!(
            assets.assets[4].url,
            "https://cdn.akamai.steamstatic.com/steam/apps/413150/header.jpg"
        );
    }

    #[test]
    fn prefers_the_hls_stream() {
        let movie: Movie = serde_json::from_str(
            r#"{"name": "T", "thumbnail": "t.jpg",
                "dash_h264": "https://v/dash.mpd", "hls_h264": "https://v/hls.m3u8",
                "mp4": {"max": "https://v/m.mp4"}}"#,
        )
        .unwrap();
        assert_eq!(movie.stream().as_deref(), Some("https://v/hls.m3u8"));
        let movie: Movie = serde_json::from_str(r#"{"name": "T", "thumbnail": "t.jpg"}"#).unwrap();
        assert_eq!(movie.stream(), None);
    }

    #[test]
    fn falls_back_to_preferred_language_text() {
        let dir = Path::new("r");
        let (meta, _) =
            build_metadata(dir, APP_ID, &both_langs(), "french", "german", None).unwrap();
        assert_eq!(
            meta.tags,
            Some(vec!["Indépendant".to_owned(), "RPG".to_owned()])
        );
        assert_eq!(meta.icon, None);
        assert_eq!(meta.logo, Some(0));
    }

    #[test]
    fn uses_requested_language_text() {
        let dir = Path::new("r");
        let (meta, _) =
            build_metadata(dir, APP_ID, &both_langs(), "french", "english", None).unwrap();
        assert_eq!(meta.tags, Some(vec!["Indie".to_owned(), "RPG".to_owned()]));
    }

    #[test]
    fn unsuccessful_app_is_not_found() {
        let response: SteamApiResponse =
            serde_json::from_str(r#"{"413150": {"success": false}}"#).unwrap();
        assert!(matches!(
            parse_app_details(response, APP_ID),
            Err(ClientError::NotFound(APP_ID))
        ));
    }

    #[test]
    fn missing_app_is_an_api_error() {
        let response: SteamApiResponse = serde_json::from_str("{}").unwrap();
        assert!(matches!(
            parse_app_details(response, APP_ID),
            Err(ClientError::Api(_))
        ));
    }
}
