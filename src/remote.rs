//! [`RemoteMetadata`]: game metadata with images as `/cdn/` URLs.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::clients::{GameId, GameMetadata};

/// Game metadata as `GET /v1/metadata/<client>/<id>` returns it.
///
/// Same content as [`GameMetadata`], but images and movies are URL paths
/// relative to the server root (`/cdn/steam/413150/logo.png`) instead of
/// indices into a list of file paths. Absent lists are empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RemoteMetadata {
    /// Display name.
    pub name: Option<String>,
    /// One-paragraph description.
    pub short_description: Option<String>,
    /// Long description (HTML for Steam).
    pub description: Option<String>,
    /// Genres.
    pub tags: Vec<String>,
    /// Store page URLs.
    pub store_pages: Vec<String>,
    /// Small square icon.
    pub icon: Option<String>,
    /// Transparent logo.
    pub logo: Option<String>,
    /// Wide hero image.
    pub hero: Option<String>,
    /// Portrait cover (600x900).
    pub cover: Option<String>,
    /// Steam store header capsule (460x215).
    pub header: Option<String>,
    /// Screenshots.
    pub screenshots: Vec<String>,
    /// Trailers.
    pub movies: Vec<RemoteMovie>,
}

/// One trailer of a [`RemoteMetadata`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RemoteMovie {
    /// The video: a `/cdn/` file (`.mp4` or `.webm`), or the absolute URL of
    /// a stream (Steam's HLS `.m3u8`).
    pub url: String,
    /// Its thumbnail, if the source has one (Steam does, IGDB doesn't).
    pub thumbnail: Option<String>,
}

impl RemoteMetadata {
    /// Maps the asset indices of `metadata`, a cached game, to `/cdn/` URLs.
    ///
    /// An index with no usable asset is logged and dropped.
    pub fn new(game: GameId, metadata: GameMetadata) -> Self {
        let url = |index: usize| asset_url(game, &metadata.assets, index);
        let urls = |indices: Option<&Vec<usize>>| -> Vec<String> {
            indices
                .into_iter()
                .flatten()
                .filter_map(|&i| url(i))
                .collect()
        };
        let thumbnails = metadata.movies_thumbnails.as_deref().unwrap_or_default();
        let thumbnail = |n: usize| thumbnails.get(n).and_then(|&t| url(t));
        let movies = match &metadata.movie_streams {
            Some(streams) => streams
                .iter()
                .enumerate()
                .map(|(n, stream)| RemoteMovie {
                    url: stream.clone(),
                    thumbnail: thumbnail(n),
                })
                .collect(),
            None => metadata
                .movies
                .iter()
                .flatten()
                .enumerate()
                .filter_map(|(n, &i)| {
                    Some(RemoteMovie {
                        url: url(i)?,
                        thumbnail: thumbnail(n),
                    })
                })
                .collect(),
        };

        Self {
            icon: metadata.icon.and_then(url),
            logo: metadata.logo.and_then(url),
            hero: metadata.hero.and_then(url),
            cover: metadata.cover.and_then(url),
            header: metadata.header.and_then(url),
            screenshots: urls(metadata.screenshots.as_ref()),
            movies,
            name: metadata.name,
            short_description: metadata.short_description,
            description: metadata.description,
            tags: metadata.tags.unwrap_or_default(),
            store_pages: metadata.store_pages.unwrap_or_default(),
        }
    }
}

/// The `/cdn/` URL of asset `index`, or `None` if there is no such asset.
///
/// Cached asset paths start with whatever `--resources` was when the game was
/// fetched (`resources/`, `./res/`, `/data/resources/`…), and that can change
/// since. Every asset sits directly in its game's dir, so only the file name
/// is kept: the URL is rebuilt from `game`, never from the stored path.
fn asset_url(game: GameId, assets: &[String], index: usize) -> Option<String> {
    let Some(path) = assets.get(index) else {
        warn!("{game}: asset index {index} out of range");
        return None;
    };
    // `file_name` is `None` for paths ending in `..`, so no URL climbs up.
    let Some(file) = Path::new(path).file_name().and_then(|name| name.to_str()) else {
        warn!("{game}: asset {path:?} has no file name");
        return None;
    };
    Some(format!(
        "/cdn/{}/{}/{}",
        game.client.as_str(),
        game.id,
        percent_encode(file)
    ))
}

/// Percent-encodes every byte but RFC 3986 unreserved ones. Steam trailer
/// thumbnails are named after the trailer, so they can hold any character.
pub(crate) fn percent_encode(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clients::ClientKind;

    const STARDEW: GameId = GameId {
        client: ClientKind::Steam,
        id: 413_150,
    };

    fn assets(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|&p| p.to_owned()).collect()
    }

    #[test]
    fn maps_asset_path_to_cdn_url_whatever_the_resources_dir() {
        let assets = assets(&[
            "resources/steam/413150/logo.png",
            "./res/steam/413150/logo.png",
            "/data/resources/steam/413150/logo.png",
            "logo.png",
        ]);
        for i in 0..assets.len() {
            assert_eq!(
                asset_url(STARDEW, &assets, i).as_deref(),
                Some("/cdn/steam/413150/logo.png"),
                "asset {i}"
            );
        }
    }

    #[test]
    fn missing_asset_has_no_url() {
        let assets = assets(&["r/steam/1/..", ""]);
        for i in 0..=assets.len() {
            assert_eq!(asset_url(STARDEW, &assets, i), None, "asset {i}");
        }
    }

    #[test]
    fn encodes_file_names() {
        let assets = assets(&["r/steam/1/movie_thumbnail_Été:_Trailer #1?.jpg"]);
        assert_eq!(
            asset_url(STARDEW, &assets, 0).as_deref(),
            Some("/cdn/steam/413150/movie_thumbnail_%C3%89t%C3%A9%3A_Trailer%20%231%3F.jpg")
        );
    }

    #[test]
    fn maps_every_field() {
        let metadata = GameMetadata {
            store_pages: Some(vec!["https://store".to_owned()]),
            name: Some("Stardew Valley".to_owned()),
            icon: None,
            logo: Some(0),
            hero: Some(1),
            cover: Some(2),
            header: Some(3),
            description: Some("long".to_owned()),
            short_description: Some("short".to_owned()),
            screenshots: Some(vec![4, 9]),
            movies: Some(vec![5, 6]),
            movie_streams: None,
            movies_thumbnails: Some(vec![7]),
            tags: None,
            assets: assets(&[
                "r/steam/413150/logo.png",
                "r/steam/413150/library_hero.jpg",
                "r/steam/413150/library_600x900.jpg",
                "r/steam/413150/header.jpg",
                "r/steam/413150/screenshot_0.jpg",
                "r/steam/413150/movie_0.mp4",
                "r/steam/413150/movie_1.webm",
                "r/steam/413150/movie_thumbnail_Trailer.jpg",
            ]),
        };
        let remote = RemoteMetadata::new(STARDEW, metadata);
        let cdn = |file: &str| format!("/cdn/steam/413150/{file}");

        assert_eq!(remote.name.as_deref(), Some("Stardew Valley"));
        assert_eq!(remote.store_pages, vec!["https://store".to_owned()]);
        assert_eq!(remote.tags, Vec::<String>::new());
        assert_eq!(remote.icon, None);
        assert_eq!(remote.logo, Some(cdn("logo.png")));
        assert_eq!(remote.hero, Some(cdn("library_hero.jpg")));
        assert_eq!(remote.cover, Some(cdn("library_600x900.jpg")));
        assert_eq!(remote.header, Some(cdn("header.jpg")));
        // Index 9 is out of range: dropped.
        assert_eq!(remote.screenshots, vec![cdn("screenshot_0.jpg")]);
        assert_eq!(
            remote.movies,
            vec![
                RemoteMovie {
                    url: cdn("movie_0.mp4"),
                    thumbnail: Some(cdn("movie_thumbnail_Trailer.jpg")),
                },
                RemoteMovie {
                    url: cdn("movie_1.webm"),
                    thumbnail: None,
                },
            ]
        );
    }

    #[test]
    fn streams_pass_through() {
        let metadata = GameMetadata {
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
            movies: None,
            movie_streams: Some(vec![
                "https://v/a.m3u8".to_owned(),
                "https://v/b.m3u8".to_owned(),
            ]),
            movies_thumbnails: Some(vec![0]),
            tags: None,
            assets: assets(&["r/steam/413150/movie_thumbnail_A.jpg"]),
        };
        assert_eq!(
            RemoteMetadata::new(STARDEW, metadata).movies,
            vec![
                RemoteMovie {
                    url: "https://v/a.m3u8".to_owned(),
                    thumbnail: Some("/cdn/steam/413150/movie_thumbnail_A.jpg".to_owned()),
                },
                RemoteMovie {
                    url: "https://v/b.m3u8".to_owned(),
                    thumbnail: None,
                },
            ]
        );
    }
}
