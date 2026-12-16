//! A game's or package's builds on gamefetch: versions, browser upload, publish, GC.

use axum::Form;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Json, Redirect, Response};
use minijinja::context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::info;

use crate::admin::auth::Admin;
use crate::admin::gamefetch::{Collected, Job, Publish, check_version};
use crate::admin::games::check_game;
use crate::admin::packages::{is_game, uploadable};
use crate::admin::{AdminError, AdminState};

/// Checks an import folder name as the contract does: no `/`, `\` or
/// `..`, not starting with `.`.
fn check_import(name: &str) -> Result<(), AdminError> {
    let ok = !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.contains("..");
    if ok {
        Ok(())
    } else {
        Err(AdminError::BadRequest(format!(
            "invalid import name `{name}`"
        )))
    }
}

/// Checks a job id: what gamefetch hands out, nothing that reshapes a URL.
fn check_job(id: &str) -> Result<(), AdminError> {
    let ok = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(AdminError::BadRequest(format!("invalid job id `{id}`")))
    }
}

fn check_version_form(version: &str) -> Result<(), AdminError> {
    if check_version(version) {
        Ok(())
    } else {
        Err(AdminError::BadRequest(format!(
            "invalid version `{version}`: use 1 to 64 letters, digits, `.`, `_` or `-`"
        )))
    }
}

/// An import folder as listed on the page.
#[derive(Debug, Serialize)]
struct ImportRow {
    name: String,
    size: u64,
    files: u64,
    /// Named `<game>` or `<game>-...`: probably this game's.
    mine: bool,
}

/// Query of the builds page.
#[derive(Debug, Deserialize)]
pub(crate) struct BuildsQuery {
    job: Option<String>,
}

async fn render_page(
    state: &AdminState,
    admin: &Admin,
    id: &str,
    job: Option<Job>,
    gc: Option<Collected>,
) -> Result<Html<String>, AdminError> {
    let gamefetch = state.gamefetch()?;
    let games = state.remote_games().await?;
    let versions = games
        .iter()
        .find(|g| g.game == id)
        .map(|g| {
            let latest = g.latest_release().map(|r| r.manifest.clone());
            g.versions
                .iter()
                .rev()
                .map(|r| {
                    json!({
                        "version": r.version,
                        "published": r.published,
                        "size": r.size,
                        "latest": Some(&r.manifest) == latest.as_ref(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let prefix = format!("{id}-");
    let mut imports: Vec<ImportRow> = gamefetch
        .imports()
        .await?
        .into_iter()
        .map(|i| ImportRow {
            mine: i.name == id || i.name.starts_with(&prefix),
            name: i.name,
            size: i.size,
            files: i.files,
        })
        .collect();
    imports.sort_by(|a, b| b.mine.cmp(&a.mine).then_with(|| a.name.cmp(&b.name)));
    state.render(
        admin,
        "builds.html",
        context! {
            id,
            versions,
            imports,
            job,
            gc,
            uploadable => uploadable(id),
            page => if is_game(state, id) { "games" } else { "packages" },
        },
    )
}

/// `GET /admin/games/{id}/builds[?job=<id>]`.
pub(crate) async fn page(
    State(state): State<AdminState>,
    admin: Admin,
    UrlPath(id): UrlPath<String>,
    Query(query): Query<BuildsQuery>,
) -> Result<Html<String>, AdminError> {
    check_game(&id)?;
    let job = match query.job {
        Some(job) => {
            check_job(&job)?;
            Some(state.gamefetch()?.job(&job).await?)
        }
        None => None,
    };
    render_page(&state, &admin, &id, job, None).await
}

/// Form of `POST /admin/games/{id}/uploads`.
#[derive(Debug, Deserialize)]
pub(crate) struct UploadForm {
    version: String,
}

/// `POST /admin/games/{id}/uploads`: signs a ticket for `upload.js`.
/// Answers `{"ticket", "upload", "url", "expiry"}`.
pub(crate) async fn start_upload(
    State(state): State<AdminState>,
    admin: Admin,
    UrlPath(id): UrlPath<String>,
    Form(form): Form<UploadForm>,
) -> Result<Json<serde_json::Value>, AdminError> {
    check_game(&id)?;
    check_version_form(&form.version)?;
    if !uploadable(&id) {
        return Err(AdminError::BadRequest(
            "a browser upload would break a Proton: copy it with rsync, then publish it".to_owned(),
        ));
    }
    let gamefetch = state.gamefetch()?;
    let ticket = gamefetch.ticket(&id, &form.version)?;
    info!(
        admin = %admin.name(),
        action = "upload",
        target = %id,
        version = %form.version,
        upload = %ticket.upload,
        "admin started an upload"
    );
    Ok(Json(json!({
        "ticket": ticket.ticket,
        "upload": ticket.upload,
        "url": gamefetch.upload_url(&ticket.upload),
        "expiry": ticket.expiry,
    })))
}

/// Form of `POST /admin/games/{id}/publish`.
#[derive(Debug, Deserialize)]
pub(crate) struct PublishForm {
    import: String,
    version: String,
    #[serde(default)]
    delete_import: Option<String>,
}

/// `POST /admin/games/{id}/publish`: queues a publish job, then shows it.
pub(crate) async fn publish(
    State(state): State<AdminState>,
    admin: Admin,
    UrlPath(id): UrlPath<String>,
    Form(form): Form<PublishForm>,
) -> Result<Response, AdminError> {
    check_game(&id)?;
    check_import(&form.import)?;
    check_version_form(&form.version)?;
    let job = state
        .gamefetch()?
        .publish(&Publish {
            game: &id,
            version: &form.version,
            import: &form.import,
            delete_import: form.delete_import.is_some(),
        })
        .await?;
    state.forget_games();
    info!(
        admin = %admin.name(),
        action = "publish",
        target = %id,
        version = %form.version,
        import = %form.import,
        job = %job,
        "admin queued a publish"
    );
    Ok(Redirect::to(&format!("/admin/games/{id}/builds?job={job}")).into_response())
}

/// `GET /admin/jobs/{id}`: the job panel (htmx polls it every 2 s while it
/// runs); a plain request goes to the game's builds page.
pub(crate) async fn job(
    State(state): State<AdminState>,
    admin: Admin,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, AdminError> {
    check_job(&id)?;
    let job = state.gamefetch()?.job(&id).await?;
    if !job.pending() {
        state.forget_games();
    }
    if headers.contains_key("hx-request") {
        Ok(state
            .render(&admin, "job.html", context! { job })?
            .into_response())
    } else {
        check_game(&job.game)?;
        Ok(Redirect::to(&format!("/admin/games/{}/builds?job={id}", job.game)).into_response())
    }
}

/// Form of `POST /admin/gc`.
#[derive(Debug, Deserialize)]
pub(crate) struct GcForm {
    /// The page to show the result on.
    game: String,
    keep: u32,
}

/// `POST /admin/gc`: drops old versions of every game, keeping `keep`.
pub(crate) async fn gc(
    State(state): State<AdminState>,
    admin: Admin,
    Form(form): Form<GcForm>,
) -> Result<Html<String>, AdminError> {
    check_game(&form.game)?;
    if form.keep == 0 {
        return Err(AdminError::BadRequest(
            "keep at least one version".to_owned(),
        ));
    }
    let collected = state.gamefetch()?.gc(form.keep).await?;
    state.forget_games();
    info!(
        admin = %admin.name(),
        action = "gc",
        target = "*",
        keep = form.keep,
        bytes = collected.bytes,
        "admin collected old versions"
    );
    render_page(&state, &admin, &form.game, None, Some(collected)).await
}

/// Form of `POST /admin/imports/{name}/delete`.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteImportForm {
    game: String,
    #[serde(default)]
    confirm: Option<String>,
}

/// `POST /admin/imports/{name}/delete`.
pub(crate) async fn delete_import(
    State(state): State<AdminState>,
    admin: Admin,
    UrlPath(name): UrlPath<String>,
    Form(form): Form<DeleteImportForm>,
) -> Result<Response, AdminError> {
    check_import(&name)?;
    check_game(&form.game)?;
    if form.confirm.is_none() {
        return Err(AdminError::BadRequest(
            "tick the confirmation box to delete".to_owned(),
        ));
    }
    state.gamefetch()?.delete_import(&name).await?;
    info!(admin = %admin.name(), action = "delete-import", target = %name, "admin deleted an import");
    Ok(Redirect::to(&format!("/admin/games/{}/builds", form.game)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_names() {
        assert!(check_import("repo-1.0").is_ok());
        for bad in ["", ".uploads", "a/b", "a\\b", "..", "a..b"] {
            assert!(check_import(bad).is_err(), "{bad}");
        }
    }
}
