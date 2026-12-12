//! IGDB API client (Twitch login, multiquery).

use std::path::Path;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use tracing::{debug, info};

use crate::clients::{ClientError, GameAssetList, GameMetadata};

/// Fields asked for each game.
const GAME_FIELDS: [&str; 11] = [
    "slug",
    "name",
    "summary",
    "genres.slug",
    "genres.name",
    "cover.image_id",
    "artworks.image_id",
    "screenshots.image_id",
    "videos.video_id",
    "websites.url",
    "websites.type",
];

#[derive(Deserialize)]
struct IgdbApiAuthResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct IgdbApiMultiqueryResponse<T> {
    result: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct IgdbImage {
    image_id: String,
}

#[derive(Debug, Deserialize)]
struct IgdbGenre {
    name: String,
}

#[derive(Debug, Deserialize)]
struct IgdbVideo {
    #[cfg_attr(
        not(feature = "youtube"),
        expect(
            dead_code,
            reason = "videos are only downloaded with the youtube feature"
        )
    )]
    video_id: String,
}

#[derive(Debug, Deserialize)]
struct IgdbWebsite {
    url: String,
}

#[derive(Debug, Deserialize)]
struct IgdbGameInfos {
    name: String,
    summary: Option<String>,
    cover: Option<IgdbImage>,
    genres: Option<Vec<IgdbGenre>>,
    artworks: Option<Vec<IgdbImage>>,
    screenshots: Option<Vec<IgdbImage>>,
    #[cfg_attr(
        not(feature = "youtube"),
        expect(
            dead_code,
            reason = "videos are only downloaded with the youtube feature"
        )
    )]
    videos: Option<Vec<IgdbVideo>>,
    websites: Option<Vec<IgdbWebsite>>,
}

/// IGDB client. Logs in to Twitch on first use, not at construction, and
/// again when IGDB rejects the token.
pub(crate) struct IgdbClient {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    /// Held during a login on purpose: concurrent requests wait for that one
    /// login instead of each starting their own. Nothing else takes it.
    bearer_token: Mutex<Option<String>>,
}

impl std::fmt::Debug for IgdbClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IgdbClient")
            .field("client_id", &self.client_id)
            // `None` while a login is running.
            .field(
                "logged_in",
                &self.bearer_token.try_lock().ok().map(|t| t.is_some()),
            )
            .finish_non_exhaustive()
    }
}

impl IgdbClient {
    pub(crate) fn new(http: reqwest::Client, client_id: String, client_secret: String) -> Self {
        Self {
            http,
            client_id,
            client_secret,
            bearer_token: Mutex::new(None),
        }
    }

    /// Returns the bearer token, logging in first if needed.
    async fn token(&self) -> Result<String, ClientError> {
        let mut bearer_token = self.bearer_token.lock().await;
        if let Some(token) = &*bearer_token {
            return Ok(token.clone());
        }
        info!("logging in to IGDB");
        // The URL holds the client secret: keep it out of errors, which get logged.
        let token = async {
            self.http
                .post("https://id.twitch.tv/oauth2/token")
                .query(&[
                    ("client_id", self.client_id.as_str()),
                    ("client_secret", self.client_secret.as_str()),
                    ("grant_type", "client_credentials"),
                ])
                .send()
                .await?
                .error_for_status()?
                .json::<IgdbApiAuthResponse>()
                .await
        }
        .await
        .map_err(reqwest::Error::without_url)?
        .access_token;
        *bearer_token = Some(token.clone());
        Ok(token)
    }

    /// Forgets `rejected`, so the next [`Self::token`] logs in again. A token
    /// another request already replaced is kept.
    async fn forget_token(&self, rejected: &str) {
        let mut bearer_token = self.bearer_token.lock().await;
        if bearer_token.as_deref() == Some(rejected) {
            *bearer_token = None;
        }
    }

    async fn multiquery<T: DeserializeOwned>(
        &self,
        fields: &[&str],
        game: u32,
    ) -> Result<Vec<T>, ClientError> {
        let query = format!(
            "query games \"Get Games Infos\" {{ fields {}; where id = ({game}); limit 500; }};",
            fields.join(", "),
        );
        debug!("query: {query}");
        let mut retried = false;
        loop {
            let token = self.token().await?;
            let response = self
                .http
                .post("https://api.igdb.com/v4/multiquery")
                .header("Accept", "application/json")
                .header("Client-ID", &self.client_id)
                .bearer_auth(&token)
                .body(query.clone())
                .send()
                .await?;
            // An expired token: log in again, once.
            if response.status() == reqwest::StatusCode::UNAUTHORIZED && !retried {
                self.forget_token(&token).await;
                retried = true;
                continue;
            }
            let body = response.error_for_status()?.text().await?;
            return parse_multiquery(&body);
        }
    }

    /// Fetches a game and maps it to metadata. Assets are listed, not downloaded.
    pub(crate) async fn fetch_metadata(
        &self,
        game_dir: &Path,
        game: u32,
    ) -> Result<(GameMetadata, GameAssetList), ClientError> {
        let games: Vec<IgdbGameInfos> = self.multiquery(&GAME_FIELDS, game).await?;
        let data = games
            .into_iter()
            .next()
            .ok_or(ClientError::NotFound(game))?;
        Ok(build_metadata(game_dir, data))
    }
}

/// Returns the results of the first (only) query of a multiquery response.
fn parse_multiquery<T: DeserializeOwned>(body: &str) -> Result<Vec<T>, ClientError> {
    let responses: Vec<IgdbApiMultiqueryResponse<T>> = serde_json::from_str(body)?;
    responses
        .into_iter()
        .next()
        .map(|r| r.result)
        .ok_or_else(|| ClientError::Api("empty multiquery response".to_owned()))
}

fn image_url(size: &str, image_id: &str) -> String {
    format!("https://images.igdb.com/igdb/image/upload/t_{size}/{image_id}.jpg")
}

/// Maps an IGDB game to metadata and the assets to download into `game_dir`.
fn build_metadata(game_dir: &Path, data: IgdbGameInfos) -> (GameMetadata, GameAssetList) {
    let mut assets = GameAssetList::default();

    let cover = data.cover.map(|cover| {
        assets.add_asset(
            image_url("cover_big_2x", &cover.image_id),
            game_dir.join("cover.jpg"),
        )
    });

    let hero = data
        .artworks
        .as_ref()
        .and_then(|artworks| artworks.first())
        .map(|artwork| {
            assets.add_asset(
                image_url("1080p_2x", &artwork.image_id),
                game_dir.join("library_hero.jpg"),
            )
        });

    let screenshots = data.screenshots.map(|screenshots| {
        screenshots
            .iter()
            .map(|screenshot| {
                assets.add_asset(
                    image_url("1080p_2x", &screenshot.image_id),
                    game_dir.join(format!("{}.jpg", screenshot.image_id)),
                )
            })
            .collect()
    });

    #[cfg(feature = "youtube")]
    let movies = data.videos.map(|videos| {
        videos
            .iter()
            .map(|video| {
                assets.add_asset(
                    format!("https://www.youtube.com/watch?v={}", video.video_id),
                    game_dir.join(format!("{}.mp4", video.video_id)),
                )
            })
            .collect()
    });
    // Without the youtube feature, trailers can't be downloaded: list none.
    #[cfg(not(feature = "youtube"))]
    let movies = None;

    let metadata = GameMetadata {
        store_pages: data
            .websites
            .map(|websites| websites.into_iter().map(|w| w.url).collect()),
        name: Some(data.name),
        icon: None,
        logo: None,
        hero,
        cover,
        header: None,
        description: data.summary,
        short_description: None,
        screenshots,
        movies,
        movie_streams: None,
        movies_thumbnails: None,
        tags: data
            .genres
            .map(|genres| genres.into_iter().map(|g| g.name).collect()),
        assets: assets.asset_paths(),
    };
    (metadata, assets)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTIQUERY: &str = include_str!("../../tests/fixtures/igdb_multiquery.json");

    fn game() -> IgdbGameInfos {
        parse_multiquery::<IgdbGameInfos>(MULTIQUERY)
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
    }

    #[test]
    fn maps_game_to_metadata() {
        let (meta, assets) = build_metadata(Path::new("resources/igdb/1942"), game());

        assert_eq!(meta.name.as_deref(), Some("The Witcher 3: Wild Hunt"));
        assert_eq!(
            meta.description.as_deref(),
            Some("RPG and sequel to The Witcher 2.")
        );
        assert_eq!(
            meta.tags,
            Some(vec![
                "Role-playing (RPG)".to_owned(),
                "Adventure".to_owned()
            ])
        );
        assert_eq!(
            meta.store_pages,
            Some(vec![
                "https://thewitcher.com".to_owned(),
                "https://store.steampowered.com/app/292030".to_owned(),
            ])
        );
        assert_eq!(meta.icon, None);
        assert_eq!(meta.logo, None);
        assert_eq!(meta.cover, Some(0));
        assert_eq!(meta.hero, Some(1));
        assert_eq!(meta.screenshots, Some(vec![2, 3]));
        assert_eq!(meta.movies_thumbnails, None);
        assert_eq!(
            assets.assets[0].url,
            "https://images.igdb.com/igdb/image/upload/t_cover_big_2x/co1wyy.jpg"
        );
        assert_eq!(
            assets.assets[1].url,
            "https://images.igdb.com/igdb/image/upload/t_1080p_2x/ar5l8.jpg"
        );
        assert_eq!(
            meta.assets[2],
            "resources/igdb/1942/em1y2ugcwy2myuhvb9db.jpg"
        );
    }

    #[cfg(feature = "youtube")]
    #[test]
    fn lists_youtube_trailers() {
        let (meta, assets) = build_metadata(Path::new("r"), game());
        assert_eq!(meta.movies, Some(vec![4]));
        assert_eq!(
            assets.assets[4].url,
            "https://www.youtube.com/watch?v=c0i88t0Kacs"
        );
    }

    #[cfg(not(feature = "youtube"))]
    #[test]
    fn skips_trailers_without_youtube() {
        let (meta, assets) = build_metadata(Path::new("r"), game());
        assert_eq!(meta.movies, None);
        assert_eq!(assets.assets.len(), 4);
    }

    #[test]
    fn game_without_optional_fields() {
        let games: Vec<IgdbGameInfos> =
            parse_multiquery(r#"[{"name": "games", "result": [{"id": 1, "name": "Bare"}]}]"#)
                .unwrap();
        let (meta, assets) = build_metadata(Path::new("r"), games.into_iter().next().unwrap());
        assert_eq!(meta.name.as_deref(), Some("Bare"));
        assert_eq!(meta.description, None);
        assert_eq!(meta.assets, Vec::<String>::new());
        assert_eq!(assets.assets.len(), 0);
    }

    #[test]
    fn empty_multiquery_is_an_api_error() {
        assert!(matches!(
            parse_multiquery::<IgdbGameInfos>("[]"),
            Err(ClientError::Api(_))
        ));
    }
}
