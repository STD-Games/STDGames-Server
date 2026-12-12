//! gamefetch download tokens: list, add (shown once), remove.

use axum::Form;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::context;
use tracing::info;

use crate::admin::auth::Admin;
use crate::admin::{AdminError, AdminState};

/// Checks a token name: 1 to 64 printable chars.
fn check_token_name(name: &str) -> Result<(), AdminError> {
    if (1..=64).contains(&name.chars().count()) && !name.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(AdminError::BadRequest(format!(
            "invalid token name `{name}`"
        )))
    }
}

/// Renders the page, with a just-created token or an error.
async fn render(
    state: &AdminState,
    admin: &Admin,
    created: Option<(&str, &str)>,
    error: Option<&str>,
    status: StatusCode,
) -> Result<Response, AdminError> {
    let gamefetch = state.gamefetch()?;
    let mut tokens = gamefetch.tokens().await?;
    tokens.sort_by(|a, b| a.name.cmp(&b.name));
    let games: Vec<String> = state
        .remote_games()
        .await?
        .iter()
        .map(|g| g.game.clone())
        .collect();
    let html = state.render(
        admin,
        "tokens.html",
        context! {
            tokens,
            games,
            created => created.map(|(name, token)| context! { name, token }),
            error,
            page => "tokens",
        },
    )?;
    Ok((status, html).into_response())
}

/// `GET /admin/tokens`.
pub(crate) async fn page(
    State(state): State<AdminState>,
    admin: Admin,
) -> Result<Response, AdminError> {
    render(&state, &admin, None, None, StatusCode::OK).await
}

/// `POST /admin/tokens`: `name=...&games=a&games=b` (a multi-select).
/// The new token is shown on this answer only.
pub(crate) async fn add(
    State(state): State<AdminState>,
    admin: Admin,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, AdminError> {
    let mut name = String::new();
    let mut games = Vec::new();
    for (key, value) in fields {
        match key.as_str() {
            "name" => value.trim().clone_into(&mut name),
            "games" if !games.contains(&value) => games.push(value),
            _ => {}
        }
    }
    check_token_name(&name)?;
    if games.is_empty() {
        return render(
            &state,
            &admin,
            None,
            Some("Pick at least one game (or *)."),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    match state.gamefetch()?.add_token(&name, &games).await {
        Ok(token) => {
            info!(
                admin = %admin.name(),
                action = "add-token",
                target = %name,
                games = %games.join(","),
                "admin added a token"
            );
            render(&state, &admin, Some((&name, &token)), None, StatusCode::OK).await
        }
        Err(e) if e.status() == Some(StatusCode::CONFLICT) => {
            let message = format!("A token named `{name}` already exists.");
            render(&state, &admin, None, Some(&message), StatusCode::CONFLICT).await
        }
        Err(e) => Err(e.into()),
    }
}

/// `POST /admin/tokens/{name}/delete`.
pub(crate) async fn remove(
    State(state): State<AdminState>,
    admin: Admin,
    UrlPath(name): UrlPath<String>,
) -> Result<Response, AdminError> {
    check_token_name(&name)?;
    state.gamefetch()?.remove_token(&name).await?;
    info!(admin = %admin.name(), action = "remove-token", target = %name, "admin removed a token");
    Ok(Redirect::to("/admin/tokens").into_response())
}
