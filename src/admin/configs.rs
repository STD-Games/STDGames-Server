//! The TOML editor and the tree of `defaults/`, `emulators/` and `clients/`.

use axum::Form;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use minijinja::context;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::admin::auth::Admin;
use crate::admin::{AdminError, AdminState};
use crate::config::{NotEditable, WriteError, check_editable};

/// A TOML syntax error, placed in the text.
#[derive(Debug, Serialize)]
struct SyntaxError {
    message: String,
    line: usize,
    column: usize,
}

/// Parses `text` as TOML; the error says where it fails.
fn validate(text: &str) -> Result<(), SyntaxError> {
    let Err(e) = toml::from_str::<toml::Table>(text) else {
        return Ok(());
    };
    let offset = e.span().map_or(0, |s| s.start).min(text.len());
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    Err(SyntaxError {
        message: e.message().to_owned(),
        line,
        column,
    })
}

/// The game id of `games/<id>.toml`, for links to its pages.
pub(crate) fn game_of(path: &str) -> Option<&str> {
    path.strip_prefix("games/")?
        .strip_suffix(".toml")
        .filter(|id| !id.contains('/'))
}

/// Where the editor of `path` lives.
pub(crate) fn editor_url(path: &str) -> String {
    match game_of(path) {
        Some(id) => format!("/admin/games/{id}"),
        None => format!("/admin/edit?path={}", super::urlencode(path)),
    }
}

/// What the editor page shows, beyond the file itself.
#[derive(Debug, Default)]
struct Notes {
    error: Option<SyntaxError>,
    conflict: bool,
}

/// Renders the editor of `path` with `text` (the file, or what was posted).
async fn render_editor(
    state: &AdminState,
    admin: &Admin,
    path: &str,
    text: &str,
    sha256: Option<&str>,
    notes: Notes,
    status: StatusCode,
) -> Result<Response, AdminError> {
    let history = state.0.config.history(path, &state.0.history).await?;
    let page = if game_of(path).is_some() {
        "games"
    } else {
        "configs"
    };
    let html = state.render(
        admin,
        "editor.html",
        context! {
            path,
            text,
            sha256,
            history,
            game => game_of(path),
            error => notes.error,
            conflict => notes.conflict,
            editor_url => editor_url(path),
            page,
        },
    )?;
    Ok((status, html).into_response())
}

/// The editor of `path`, as on disk now.
pub(crate) async fn editor(
    state: &AdminState,
    admin: &Admin,
    path: &str,
) -> Result<Response, AdminError> {
    let file = state.0.config.read_editable(path).await?;
    let (text, sha256) = match &file {
        Some(file) => (
            String::from_utf8(file.bytes.clone())
                .map_err(|_| AdminError::BadRequest(format!("`{path}` is not UTF-8")))?,
            Some(file.sha256.as_str()),
        ),
        // A removed file with a history can still be restored.
        None if !state
            .0
            .config
            .history(path, &state.0.history)
            .await?
            .is_empty() =>
        {
            (String::new(), None)
        }
        None => return Err(AdminError::NotFound),
    };
    render_editor(
        state,
        admin,
        path,
        &text,
        sha256,
        Notes::default(),
        StatusCode::OK,
    )
    .await
}

/// Query of `GET /admin/edit`.
#[derive(Debug, Deserialize)]
pub(crate) struct PathQuery {
    path: String,
}

/// `GET /admin/edit?path=...`.
pub(crate) async fn edit(
    State(state): State<AdminState>,
    admin: Admin,
    Query(query): Query<PathQuery>,
) -> Result<Response, AdminError> {
    check_editable(&query.path).map_err(WriteError::from)?;
    if let Some(id) = game_of(&query.path) {
        return Ok(Redirect::to(&format!("/admin/games/{id}")).into_response());
    }
    editor(&state, &admin, &query.path).await
}

/// Form of `POST /admin/save`.
#[derive(Debug, Deserialize)]
pub(crate) struct SaveForm {
    path: String,
    /// The SHA-256 the editor was opened at; empty for a removed file.
    #[serde(default)]
    sha256: String,
    text: String,
}

fn expected(sha256: &str) -> Option<&str> {
    (!sha256.is_empty()).then_some(sha256)
}

/// `POST /admin/save`: validates, then writes if nobody changed the file.
pub(crate) async fn save(
    State(state): State<AdminState>,
    admin: Admin,
    Form(form): Form<SaveForm>,
) -> Result<Response, AdminError> {
    check_editable(&form.path).map_err(WriteError::from)?;
    // Browsers send textarea lines with CRLF.
    let text = form.text.replace("\r\n", "\n");
    let sha256 = expected(&form.sha256);
    if let Err(error) = validate(&text) {
        let notes = Notes {
            error: Some(error),
            conflict: false,
        };
        return render_editor(
            &state,
            &admin,
            &form.path,
            &text,
            sha256,
            notes,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let written = state
        .0
        .config
        .write(
            &form.path,
            text.clone().into_bytes(),
            sha256,
            &state.0.history,
        )
        .await;
    match written {
        Ok(_) => {
            info!(admin = %admin.name(), action = "save", target = %form.path, "admin saved a config");
            Ok(Redirect::to(&editor_url(&form.path)).into_response())
        }
        Err(WriteError::Conflict { .. }) => {
            let notes = Notes {
                error: None,
                conflict: true,
            };
            render_editor(
                &state,
                &admin,
                &form.path,
                &text,
                sha256,
                notes,
                StatusCode::CONFLICT,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}

/// Form of `POST /admin/new`.
#[derive(Debug, Deserialize)]
pub(crate) struct NewForm {
    path: String,
}

/// `POST /admin/new`: creates an empty config file.
pub(crate) async fn create(
    State(state): State<AdminState>,
    admin: Admin,
    Form(form): Form<NewForm>,
) -> Result<Response, AdminError> {
    let path = form.path.trim();
    check_editable(path).map_err(WriteError::from)?;
    if game_of(path).is_some() {
        // Games start from their template.
        return Err(NotEditable(path.to_owned()).into());
    }
    state
        .0
        .config
        .write(
            path,
            format!("# {path}\n").into_bytes(),
            None,
            &state.0.history,
        )
        .await?;
    info!(admin = %admin.name(), action = "create", target = %path, "admin created a config");
    Ok(Redirect::to(&editor_url(path)).into_response())
}

impl From<NotEditable> for AdminError {
    fn from(e: NotEditable) -> Self {
        Self::Write(e.into())
    }
}

/// Form of `POST /admin/delete`.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteForm {
    path: String,
    sha256: String,
    /// The "yes, delete it" checkbox.
    #[serde(default)]
    confirm: Option<String>,
}

/// `POST /admin/delete`: removes the file (kept in its history).
pub(crate) async fn delete(
    State(state): State<AdminState>,
    admin: Admin,
    Form(form): Form<DeleteForm>,
) -> Result<Response, AdminError> {
    if form.confirm.is_none() {
        return Err(AdminError::BadRequest(
            "tick the confirmation box to delete".to_owned(),
        ));
    }
    state
        .0
        .config
        .delete(&form.path, &form.sha256, &state.0.history)
        .await?;
    info!(admin = %admin.name(), action = "delete", target = %form.path, "admin deleted a config");
    let back = if game_of(&form.path).is_some() {
        "/admin/"
    } else {
        "/admin/configs"
    };
    Ok(Redirect::to(back).into_response())
}

/// Form of `POST /admin/restore`.
#[derive(Debug, Deserialize)]
pub(crate) struct RestoreForm {
    path: String,
    stamp: u64,
    /// The file's SHA-256 when the page was shown; empty if removed.
    #[serde(default)]
    sha256: String,
}

/// `POST /admin/restore`: puts a saved version back (the current one goes
/// to the history).
pub(crate) async fn restore(
    State(state): State<AdminState>,
    admin: Admin,
    Form(form): Form<RestoreForm>,
) -> Result<Response, AdminError> {
    let config = &state.0.config;
    let bytes = config
        .history_version(&form.path, form.stamp, &state.0.history)
        .await?;
    config
        .write(&form.path, bytes, expected(&form.sha256), &state.0.history)
        .await?;
    info!(
        admin = %admin.name(),
        action = "restore",
        target = %form.path,
        version = form.stamp,
        "admin restored a config"
    );
    Ok(Redirect::to(&editor_url(&form.path)).into_response())
}

/// One dir of the tree.
#[derive(Debug, Serialize)]
struct Group {
    root: &'static str,
    files: Vec<String>,
}

/// `GET /admin/configs`: the editable files outside `games/`.
pub(crate) async fn tree(
    State(state): State<AdminState>,
    admin: Admin,
) -> Result<Html<String>, AdminError> {
    let index = state.0.config.index();
    let groups: Vec<Group> = ["defaults", "emulators", "clients"]
        .into_iter()
        .map(|root| Group {
            root,
            files: index
                .files()
                .map(|f| f.path)
                .filter(|p| {
                    p.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
                        && check_editable(p).is_ok()
                })
                .collect(),
        })
        .collect();
    state.render(
        &admin,
        "configs.html",
        context! { groups, page => "configs" },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_errors_have_a_place() {
        assert!(validate("a = 1\n[b]\nc = \"x\"\n").is_ok());
        let e = validate("a = 1\nb = = 2\n").unwrap_err();
        assert_eq!((e.line, e.column), (2, 5));
    }

    #[test]
    fn games_get_their_own_editor() {
        assert_eq!(editor_url("games/repo.toml"), "/admin/games/repo");
        assert_eq!(
            editor_url("defaults/runners/windows.toml"),
            "/admin/edit?path=defaults%2Frunners%2Fwindows.toml"
        );
        assert_eq!(game_of("games/settings/x.toml"), None);
    }
}
