//! The games grid: `games/*.toml` with their covers and gamefetch versions.

use std::time::Duration;

use axum::Form;
use axum::extract::{Path as UrlPath, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use minijinja::context;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::admin::auth::Admin;
use crate::admin::{AdminError, AdminState, configs};
use crate::clients::{ClientKind, ErrorChain, GameId, GameMetadata};
use crate::config::check_path;
use crate::remote::RemoteMetadata;

/// Longest wait for a cover fetched from Steam or IGDB.
const COVER_TIMEOUT: Duration = Duration::from_secs(10);

/// One card of the grid.
#[derive(Debug, Serialize)]
struct Card {
    id: String,
    name: Option<String>,
    /// Cover URL when known without a network call.
    cover: Option<String>,
    /// Whether a cover can be fetched lazily.
    lazy: bool,
    latest: Option<String>,
    size: Option<u64>,
}

/// What the grid reads from a game config.
#[derive(Debug, Default, Deserialize)]
struct GameToml {
    app_id: Option<toml::Value>,
    #[serde(default)]
    metadata: MetadataToml,
}

#[derive(Debug, Default, Deserialize)]
struct MetadataToml {
    name: Option<String>,
    cover: Option<String>,
    igdb_id: Option<u32>,
}

impl GameToml {
    /// How the metadata server knows the game: Steam `app_id`, else IGDB id.
    fn key(&self) -> Option<GameId> {
        let steam = match &self.app_id {
            Some(toml::Value::String(s)) => s.trim().parse().ok(),
            Some(toml::Value::Integer(i)) => u32::try_from(*i).ok(),
            _ => None,
        };
        steam
            .map(|id| GameId {
                client: ClientKind::Steam,
                id,
            })
            .or_else(|| {
                self.metadata.igdb_id.map(|id| GameId {
                    client: ClientKind::Igdb,
                    id,
                })
            })
    }

    /// A cover the config ships itself, served from the config routes.
    fn local_cover(&self) -> Option<String> {
        let cover = self.metadata.cover.as_deref()?;
        let path = format!("games/{cover}");
        (!cover.contains("://") && check_path(&path).is_ok())
            .then(|| format!("/v1/config/files/{path}"))
    }
}

/// Checks a game id as gamefetch does (`check_game`): lowercase letters,
/// digits, `-`, `_` and `.`, not starting with `.`; at most 64 chars here.
pub(crate) fn check_game(id: &str) -> Result<(), AdminError> {
    let ok = (1..=64).contains(&id.len())
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(AdminError::BadRequest(format!(
            "invalid game id `{id}`: use lowercase letters, digits, `-`, `_` and `.`"
        )))
    }
}

/// The config path of game `id`.
pub(crate) fn game_path(id: &str) -> String {
    format!("games/{id}.toml")
}

/// The cover cached in the resources dir, if any; no network call.
async fn cached_cover(state: &AdminState, game: GameId) -> Option<String> {
    let path = state
        .0
        .clients
        .resources()
        .join(game.client.as_str())
        .join(game.id.to_string())
        .join("data.json");
    let bytes = tokio::fs::read(path).await.ok()?;
    let metadata: GameMetadata = serde_json::from_slice(&bytes).ok()?;
    let remote = RemoteMetadata::new(game, metadata);
    remote.cover.or(remote.header)
}

async fn read_game(state: &AdminState, id: &str) -> GameToml {
    match state.0.config.read_editable(&game_path(id)).await {
        Ok(Some(file)) => std::str::from_utf8(&file.bytes)
            .ok()
            .and_then(|text| toml::from_str(text).ok())
            .unwrap_or_default(),
        Ok(None) => GameToml::default(),
        Err(e) => {
            warn!(game = id, error = %ErrorChain(&e), "cannot read game config");
            GameToml::default()
        }
    }
}

/// `GET /admin/`: the grid.
pub(crate) async fn index(
    State(state): State<AdminState>,
    admin: Admin,
) -> Result<Html<String>, AdminError> {
    let ids: Vec<String> = state
        .0
        .config
        .index()
        .files()
        .filter_map(|f| {
            let id = f.path.strip_prefix("games/")?.strip_suffix(".toml")?;
            (!id.contains('/')).then(|| id.to_owned())
        })
        .collect();

    let (remote, remote_error) = if state.0.gamefetch.is_some() {
        match state.remote_games().await {
            Ok(games) => (Some(games), None),
            Err(e) => (None, Some(ErrorChain(&e).to_string())),
        }
    } else {
        (None, None)
    };

    let mut cards = Vec::with_capacity(ids.len());
    for id in ids {
        let game = read_game(&state, &id).await;
        let key = game.key();
        let cover = match (game.local_cover(), key) {
            (Some(local), _) => Some(local),
            (None, Some(key)) => cached_cover(&state, key).await,
            (None, None) => None,
        };
        let release = remote
            .as_ref()
            .and_then(|games| games.iter().find(|g| g.game == id))
            .and_then(|g| g.latest_release());
        cards.push(Card {
            lazy: cover.is_none() && key.is_some(),
            cover,
            name: game.metadata.name,
            latest: release.map(|r| r.version.clone()),
            size: release.map(|r| r.size),
            id,
        });
    }
    state.render(
        &admin,
        "games.html",
        context! { cards, remote_error, page => "games" },
    )
}

/// `GET /admin/games/{id}/cover`: the cover `<img>` (or placeholder),
/// fetched from Steam/IGDB if needed; htmx loads it into the card.
pub(crate) async fn cover(
    State(state): State<AdminState>,
    admin: Admin,
    UrlPath(id): UrlPath<String>,
) -> Result<Html<String>, AdminError> {
    check_game(&id)?;
    let game = read_game(&state, &id).await;
    let mut cover = None;
    if let Some(key) = game.key() {
        let clients = &state.0.clients;
        let fetched = tokio::time::timeout(
            COVER_TIMEOUT,
            clients.fetch_game_metadata(key, clients.default_lang()),
        )
        .await;
        match fetched {
            Ok(Ok(metadata)) => {
                let remote = RemoteMetadata::new(key, metadata);
                cover = remote.cover.or(remote.header);
            }
            Ok(Err(e)) => warn!(game = %id, error = %ErrorChain(&e), "cover fetch failed"),
            Err(_) => warn!(game = %id, "cover fetch timed out"),
        }
    }
    state.render(&admin, "cover.html", context! { id, cover })
}

/// Form of `POST /admin/games`.
#[derive(Debug, Deserialize)]
pub(crate) struct NewGame {
    id: String,
}

/// The config a new game starts from.
fn template(id: &str) -> String {
    format!(
        r#"# {id}: see the launcher's docs/config.md for every key.

# Steam app id: the name, cover and art come from Steam.
# app_id = "413150"

target = {{ kind = "windows" }}
root = "${{storage.shared}}/games/{id}"
executable = "{id}.exe"
args = []

# [metadata]
# name = "{id}"
# igdb_id = 1234        # without a Steam app id

[modes.default]
enabled = true
"#
    )
}

/// `POST /admin/games`: creates `games/<id>.toml` from the template.
pub(crate) async fn create(
    State(state): State<AdminState>,
    admin: Admin,
    Form(form): Form<NewGame>,
) -> Result<Response, AdminError> {
    let id = form.id.trim();
    check_game(id)?;
    let path = game_path(id);
    state
        .0
        .config
        .write(&path, template(id).into_bytes(), None, &state.0.history)
        .await?;
    info!(admin = %admin.name(), action = "create", target = %path, "admin created a game");
    Ok(Redirect::to(&format!("/admin/games/{id}")).into_response())
}

/// `GET /admin/games/{id}`: the editor of `games/<id>.toml`.
pub(crate) async fn edit(
    State(state): State<AdminState>,
    admin: Admin,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, AdminError> {
    check_game(&id)?;
    configs::editor(&state, &admin, &game_path(&id)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_from_app_id_or_igdb_id() {
        let parse = |s: &str| toml::from_str::<GameToml>(s).unwrap().key();
        assert_eq!(
            parse("app_id = \"413150\""),
            Some(GameId {
                client: ClientKind::Steam,
                id: 413_150
            })
        );
        assert_eq!(
            parse("app_id = 7\n[metadata]\nigdb_id = 9"),
            Some(GameId {
                client: ClientKind::Steam,
                id: 7
            })
        );
        assert_eq!(
            parse("[metadata]\nigdb_id = 9"),
            Some(GameId {
                client: ClientKind::Igdb,
                id: 9
            })
        );
        assert_eq!(parse("app_id = \"x\""), None);
    }

    #[test]
    fn game_ids() {
        assert!(check_game("repo").is_ok());
        assert!(check_game("super-mario_3.gba").is_ok());
        for bad in ["", ".x", "Repo", "a/b", "a b", "../x"] {
            assert!(check_game(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_template_is_valid_toml() {
        toml::from_str::<toml::Table>(&template("repo")).unwrap();
    }
}
