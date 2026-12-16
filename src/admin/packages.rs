//! The packages page: what configs take from gamefetch besides games (Proton,
//! a Steam API emulator), named `${package.NAME}`.

use std::collections::{BTreeMap, BTreeSet};

use axum::extract::{Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use minijinja::context;
use serde::{Deserialize, Serialize};
use toml::{Table, Value};
use tracing::warn;

use crate::admin::auth::Admin;
use crate::admin::configs::{editor_url, game_of};
use crate::admin::games::{check_game, game_path};
use crate::admin::{AdminError, AdminState};
use crate::clients::ErrorChain;

const GLOBAL: &str = "defaults/global.toml";

/// Whether `id` can be uploaded from a browser. A Proton can't: browsers drop
/// its symlinks and executable bits.
pub(crate) fn uploadable(id: &str) -> bool {
    id != "proton" && !id.starts_with("proton-")
}

/// A `${package.NAME}` found in a config.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reference {
    /// `NAME`, which may hold `${game.id}`.
    name: String,
    place: Place,
}

/// Where in the config: a game may override it there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Place {
    mode: Option<String>,
    layer: Option<String>,
    key: Option<String>,
}

/// The package names in `text`. `$$` is a literal `$`.
fn names_in(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            rest = after;
        } else if let Some(inner) = rest.strip_prefix("{package.") {
            let mut depth = 1usize;
            let end = inner.find(|c| {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                depth == 0
            });
            let Some(end) = end else { break };
            names.push(inner[..end].to_owned());
            rest = &inner[end..];
        }
    }
    names
}

fn walk(value: &Value, place: &Place, out: &mut Vec<Reference>) {
    match value {
        Value::String(text) => out.extend(names_in(text).into_iter().map(|name| Reference {
            name,
            place: place.clone(),
        })),
        Value::Array(items) => items.iter().for_each(|item| walk(item, place, out)),
        Value::Table(table) => {
            let mut place = place.clone();
            if let Some(id) = table.get("id").and_then(Value::as_str) {
                place.layer = Some(id.to_owned());
            }
            for (key, value) in table {
                place.key = Some(key.clone());
                walk(value, &place, out);
            }
        }
        _ => {}
    }
}

/// Every package `config` names.
fn references(config: &Table) -> Vec<Reference> {
    let mut out = Vec::new();
    for (key, value) in config {
        match value {
            Value::Table(modes) if key == "modes" => {
                for (mode, value) in modes {
                    let place = Place {
                        mode: Some(mode.clone()),
                        ..Place::default()
                    };
                    walk(value, &place, &mut out);
                }
            }
            _ => walk(value, &Place::default(), &mut out),
        }
    }
    out
}

/// The id a game is published under, when its config names one.
fn install_id(game: &Table) -> Option<&str> {
    game.get("install")?.get("game")?.as_str()
}

/// The `defaults/runners/<name>.toml` a game uses.
fn runner(game: &Table) -> Option<&str> {
    match game.get("target")?.get("kind")?.as_str()? {
        "native-linux" => Some("linux"),
        "rom" => Some("emulator"),
        kind => Some(kind),
    }
}

/// Whether `game` can be launched in `mode`, as the launcher decides it.
fn has_mode(game: &Table, mode: &str) -> bool {
    game.get("modes")
        .and_then(|modes| modes.get(mode))
        .is_some_and(|m| m.get("enabled").and_then(Value::as_bool) != Some(false))
}

/// Whether `game` sets the layer param at `place` itself.
fn overrides(game: &Table, place: &Place) -> bool {
    let (Some(layer), Some(key)) = (&place.layer, &place.key) else {
        return false;
    };
    let mode = place
        .mode
        .as_ref()
        .and_then(|m| game.get("modes")?.get(m)?.get("layers"));
    [game.get("layers"), mode]
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .any(|l| {
            l.get("id").and_then(Value::as_str) == Some(layer)
                && l.get("params").and_then(|p| p.get(key)).is_some()
        })
}

/// Each package the configs name, with the files that do. A name made from
/// `${game.id}` counts once for each game that uses it.
fn used_by(configs: &BTreeMap<String, Table>) -> BTreeMap<String, BTreeSet<String>> {
    let games: Vec<(&str, &str, &Table)> = configs
        .iter()
        .filter_map(|(path, table)| Some((game_of(path)?, path.as_str(), table)))
        .collect();
    let mut used: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |name: &str, path: &str| {
        // Other variables are only known to the launcher.
        if check_game(name).is_ok() {
            used.entry(name.to_owned())
                .or_default()
                .insert(path.to_owned());
        }
    };
    for (path, config) in configs {
        let of_runner = path
            .strip_prefix("defaults/runners/")
            .and_then(|p| p.strip_suffix(".toml"));
        for Reference { name, place } in references(config) {
            if !name.contains("${game.id}") {
                add(&name, path);
                continue;
            }
            for (id, game_path, game) in &games {
                let own = path == game_path;
                let concerned = own
                    || (game_of(path).is_none()
                        && of_runner.is_none_or(|r| runner(game) == Some(r))
                        && !overrides(game, &place));
                if concerned && place.mode.as_ref().is_none_or(|m| has_mode(game, m)) {
                    add(&name.replace("${game.id}", id), game_path);
                }
            }
        }
    }
    let preload = configs
        .get(GLOBAL)
        .and_then(|c| c.get("download")?.get("preload")?.as_array());
    for name in preload.into_iter().flatten().filter_map(Value::as_str) {
        add(name, GLOBAL);
    }
    used
}

/// Reads the launcher configs; also the paths of those that failed.
async fn read_configs(state: &AdminState) -> (BTreeMap<String, Table>, Vec<String>) {
    let mut configs = BTreeMap::new();
    let mut failed = Vec::new();
    let index = state.0.config.index();
    for file in index.files() {
        let path = file.path;
        // Other files under `games/` are presets the games ship.
        let wanted = path.strip_suffix(".toml").is_some()
            && (!path.starts_with("games/") || game_of(&path).is_some());
        if !wanted {
            continue;
        }
        let bytes = match state.0.config.read(&path).await {
            Ok(Some(file)) => file.bytes,
            Ok(None) => continue,
            Err(e) => {
                warn!(path, error = %ErrorChain(&e), "cannot read config");
                failed.push(path);
                continue;
            }
        };
        match std::str::from_utf8(&bytes).map(toml::from_str::<Table>) {
            Ok(Ok(table)) => {
                configs.insert(path, table);
            }
            _ => failed.push(path),
        }
    }
    (configs, failed)
}

/// A config that uses a package.
#[derive(Debug, Serialize)]
struct User {
    path: String,
    url: String,
}

/// One line of the page.
#[derive(Debug, Serialize)]
struct Row {
    id: String,
    /// The published version; `None` = not on gamefetch.
    latest: Option<String>,
    size: Option<u64>,
    used_by: Vec<User>,
}

/// `GET /admin/packages`.
pub(crate) async fn page(
    State(state): State<AdminState>,
    admin: Admin,
) -> Result<Html<String>, AdminError> {
    let remote = state.remote_games().await?;
    let (configs, failed) = read_configs(&state).await;
    let mut used = used_by(&configs);
    let games: BTreeSet<&str> = configs
        .iter()
        .filter_map(|(path, table)| Some((game_of(path)?, table)))
        .flat_map(|(id, table)| [Some(id), install_id(table)])
        .flatten()
        .collect();
    for game in remote.iter().filter(|g| !games.contains(g.game.as_str())) {
        used.entry(game.game.clone()).or_default();
    }
    let rows: Vec<Row> = used
        .into_iter()
        .map(|(id, paths)| {
            let release = remote
                .iter()
                .find(|g| g.game == id)
                .and_then(|g| g.latest_release());
            Row {
                latest: release.map(|r| r.version.clone()),
                size: release.map(|r| r.size),
                used_by: paths
                    .into_iter()
                    .map(|path| User {
                        url: editor_url(&path),
                        path,
                    })
                    .collect(),
                id,
            }
        })
        .collect();
    let missing: Vec<&str> = rows
        .iter()
        .filter(|r| r.latest.is_none())
        .map(|r| r.id.as_str())
        .collect();
    state.render(
        &admin,
        "packages.html",
        context! { rows, missing, failed, page => "packages" },
    )
}

/// Query of `GET /admin/packages/open`.
#[derive(Debug, Deserialize)]
pub(crate) struct OpenQuery {
    id: String,
}

/// `GET /admin/packages/open?id=`: the Builds page of a package, new or not.
/// It exists once something is published there.
pub(crate) async fn open(
    State(state): State<AdminState>,
    _admin: Admin,
    Query(query): Query<OpenQuery>,
) -> Result<Response, AdminError> {
    state.gamefetch()?;
    let id = query.id.trim();
    check_game(id)?;
    if is_game(&state, id) {
        return Err(AdminError::BadRequest(format!(
            "`{id}` is a game: pick another name for the package"
        )));
    }
    Ok(Redirect::to(&format!("/admin/games/{id}/builds")).into_response())
}

/// Whether `id` has a game config.
pub(crate) fn is_game(state: &AdminState, id: &str) -> bool {
    state.0.config.index().sha256(&game_path(id)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(files: &[(&str, &str)]) -> Vec<(String, Vec<String>)> {
        let configs = files
            .iter()
            .map(|(path, text)| ((*path).to_owned(), toml::from_str(text).unwrap()))
            .collect();
        used_by(&configs)
            .into_iter()
            .map(|(name, paths)| (name, paths.into_iter().collect()))
            .collect()
    }

    fn row(name: &str, paths: &[&str]) -> (String, Vec<String>) {
        (
            name.to_owned(),
            paths.iter().map(|p| (*p).to_owned()).collect(),
        )
    }

    #[test]
    fn names_are_read_as_the_launcher_does() {
        assert_eq!(names_in("${package.a}/x:${package.b}"), ["a", "b"]);
        assert_eq!(
            names_in("${package.fix-${game.id}}/x"),
            ["fix-${game.id}"],
            "nested"
        );
        for none in ["$${package.a}", "${storage.a}", "${package.a", "$", "é$é"] {
            assert!(names_in(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn packages_come_from_layers_and_preload_but_not_comments() {
        let found = used(&[
            (
                "defaults/global.toml",
                "# ${package.old}\n[download]\npreload = [\"proton-1\"]",
            ),
            (
                "defaults/runners/windows.toml",
                "layers = [{ id = \"proton\", params = { proton_path = \"${package.proton-1}\" } }]",
            ),
            (
                "games/a.toml",
                "layers = [{ id = \"proton\", params = { proton_path = \"${package.proton-2}\" } }]",
            ),
        ]);
        assert_eq!(
            found,
            [
                row(
                    "proton-1",
                    &["defaults/global.toml", "defaults/runners/windows.toml"]
                ),
                row("proton-2", &["games/a.toml"]),
            ]
        );
    }

    #[test]
    fn a_package_per_game_counts_only_for_the_games_using_it() {
        let runner = "[modes.lan]\nlayers = [{ id = \"emu\", params = { dir = \"${package.lan-${game.id}}\" } }]";
        let game = |rest: &str| format!("target = {{ kind = \"windows\" }}\n{rest}");
        let found = used(&[
            ("defaults/runners/windows.toml", runner),
            ("games/on.toml", &game("[modes.lan]")),
            ("games/off.toml", &game("[modes.lan]\nenabled = false")),
            ("games/without.toml", &game("[modes.steam]")),
            (
                "games/linux.toml",
                "target = { kind = \"linux\" }\n[modes.lan]",
            ),
            (
                "games/own.toml",
                &game(
                    "[modes.lan]\nlayers = [{ id = \"emu\", params = { dir = \"${package.shared}\" } }]",
                ),
            ),
        ]);
        assert_eq!(
            found,
            [
                row("lan-on", &["games/on.toml"]),
                row("shared", &["games/own.toml"]),
            ]
        );
    }

    #[test]
    fn protons_are_not_uploadable() {
        assert!(!uploadable("proton-ge9.23"));
        assert!(uploadable("steamemu"));
        assert!(uploadable("protonvpn"));
    }
}
