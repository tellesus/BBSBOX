// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local file areas and SysOp permission settings.
use super::{
    RequestOrigin, Sessions, address_from, check_origin, command_nonce, field, form_access, html,
    password, template, text, token,
};
use axum::{
    Extension, Form, Router,
    extract::{Path, Query, State, rejection::FormRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use bbsbox_files::{self as files, Access, Area, Error, Policy};
use bbsbox_identity::Role;
use bbsbox_storage::{Command, disk::Class, open_reader, writer::Priority};
use maud::{Markup, html as markup};
use serde::Deserialize;
use zeroize::Zeroizing;

mod transfers;

const TEMPLATE: &str = include_str!("../../../../../web/shell/compiled/files.html");
const MIB: i64 = 1024 * 1024;

pub(super) fn routes() -> Router<Sessions> {
    Router::new()
        .route("/files/", get(index))
        .route("/files/new/", get(new_area).post(create))
        .route("/files/areas/{slug}/", get(area))
        .route("/files/areas/{slug}/settings/", get(settings).post(change))
        .merge(transfers::routes())
}

fn page(state: &Sessions, status: StatusCode, title: &str, content: Markup) -> Response {
    html(
        status,
        template(
            state,
            TEMPLATE,
            &[("FILES_TITLE", text(title)), ("FILES_CONTENT", content)],
        ),
    )
}

fn problem(state: &Sessions, status: StatusCode) -> Response {
    let (title, detail) = match status {
        StatusCode::NOT_FOUND => (
            "File or area unavailable",
            "It may have been removed, or the link is mistyped.",
        ),
        StatusCode::FORBIDDEN => (
            "File access refused",
            "This area's settings do not allow your account to do that.",
        ),
        StatusCode::CONFLICT => (
            "Review the current area settings",
            "Someone changed this area while you were editing, or that web address is already used by another area. Open the settings again and retry.",
        ),
        StatusCode::PAYLOAD_TOO_LARGE => (
            "File exceeds the upload limit",
            "Each file can be up to 16 MiB.",
        ),
        StatusCode::INSUFFICIENT_STORAGE => (
            "Not enough space for this upload",
            "The area's space limit or the node's disk is full. A SysOp can raise the area's limit or remove old files.",
        ),
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST => (
            "Check the file or area details",
            "Area names cannot be empty. Web addresses use lowercase letters, numbers and dashes, up to 32 characters. File names cannot contain slashes.",
        ),
        StatusCode::REQUEST_TIMEOUT => (
            "The upload timed out",
            "The connection was too slow to finish within two minutes. Move closer to the node and try again.",
        ),
        _ => ("Files unavailable", "Try again in a moment."),
    };
    page(
        state,
        status,
        title,
        markup! {
            p { (detail) }
            p.back { a href="/files/" { "File areas" } }
        },
    )
}

fn login() -> Response {
    Redirect::to("/login/").into_response()
}

fn request_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Deserialize)]
struct Areas {
    after: Option<String>,
}

async fn index(
    State(state): State<Sessions>,
    headers: HeaderMap,
    Query(query): Query<Areas>,
) -> Result<Response, StatusCode> {
    let Some((account, _)) = form_access(&state, &headers).await else {
        return Ok(login());
    };
    if query
        .after
        .as_deref()
        .is_some_and(|slug| !files::valid_slug(slug))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let rows = state
        .read(move |_, path| {
            Ok(files::list_areas(
                &open_reader(path)?,
                account.id,
                query.after.as_deref(),
            ))
        })
        .await?
        .map_err(status)?;
    let content = markup! {
        p.lede { "Shared file libraries hosted on this node. Open an area to download its files, or to upload if the area allows it." }
        @if account.role == Role::Sysop {
            p { a.button href="/files/new/" { "New file area" } }
        }
        @if rows.is_empty() {
            p { "No file areas yet." }
        } @else {
            ul {
                @for row in rows.iter().take(files::PAGE_SIZE) {
                    li {
                        a href={ "/files/areas/" (row.slug) "/" } { (row.policy.title) }
                        br;
                        span.meta { (access_summary(&row.policy)) }
                    }
                }
            }
            @if let Some(last) = rows
                .get(files::PAGE_SIZE - 1)
                .filter(|_| rows.len() > files::PAGE_SIZE)
            {
                p { a href={ "?after=" (last.slug) } { "More areas" } }
            }
        }
    };
    Ok(page(&state, StatusCode::OK, "Files", content))
}

#[derive(Deserialize)]
struct Entries {
    before: Option<i64>,
}

async fn area(
    State(state): State<Sessions>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Query(query): Query<Entries>,
) -> Result<Response, StatusCode> {
    let Some((account, csrf)) = form_access(&state, &headers).await else {
        return Ok(login());
    };
    if !files::valid_slug(&slug) {
        return Ok(problem(&state, StatusCode::NOT_FOUND));
    }
    let result = state
        .read(move |_, path| {
            let reader = open_reader(path)?;
            let tx = reader.unchecked_transaction()?;
            Ok(
                files::read_area(&tx, &slug, account.id).and_then(|(area, viewer)| {
                    let rows = files::list(&tx, &slug, viewer.id, query.before)?;
                    Ok((area, viewer, rows))
                }),
            )
        })
        .await?;
    let (area, account, rows) = match result {
        Ok(value) => value,
        Err(error) => return Ok(problem(&state, status(error))),
    };
    let slug = &area.slug;
    let content = markup! {
        p.back { a href="/files/" { "File areas" } }
        (gauge(area.used, area.policy.quota))
        p.meta {
            (access_summary(&area.policy))
            @if account.role == Role::Sysop {
                " · " a href={ "/files/areas/" (slug) "/settings/" } { "Change area settings" }
            }
        }
        @if rows.is_empty() {
            p { "No files here yet." }
        } @else {
            div.table-wrap {
                table.files {
                    thead { tr { th scope="col" { "File" } th scope="col" { "Size" } th scope="col" { "Type" } th {} } }
                    tbody {
                        @for entry in rows.iter().take(files::PAGE_SIZE) {
                            @let id = entry.id;
                            tr {
                                td { a href={ "/files/download/" (id) "/" } { (entry.filename) } }
                                td.num { (size_text(entry.size)) }
                                td.meta { (entry.media_type) }
                                td {
                                    @if account.role == Role::Sysop || account.id.bytes() == &entry.owner {
                                        form action={ "/files/remove/" (id) "/" } method="post" data-confirm="Remove this file for everyone?" {
                                            input type="hidden" name="csrf" value=(csrf.as_str());
                                            input type="hidden" name="request" value=(command_nonce());
                                            button type="submit" { "Remove" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @if let Some(last) = rows
                .get(files::PAGE_SIZE - 1)
                .filter(|_| rows.len() > files::PAGE_SIZE)
            {
                p { a href={ "?before=" (last.sequence) } { "More files" } }
            }
        }
        @if area.policy.upload.allows(&account) {
            (transfers::upload_form(slug, &csrf))
        }
    };
    Ok(page(&state, StatusCode::OK, &area.policy.title, content))
}

fn editor(state: &Sessions, csrf: &str, area: Option<Area>) -> Response {
    let (path, heading, button, revision, title, download, upload, quota) = if let Some(area) = area
    {
        (
            format!("/files/areas/{}/settings/", area.slug),
            format!("Settings: {}", area.policy.title),
            "Save changes",
            Some(area.revision),
            area.policy.title,
            area.policy.download,
            area.policy.upload,
            area.policy.quota / MIB,
        )
    } else {
        (
            "/files/new/".into(),
            "New file area".into(),
            "Create area",
            None,
            String::new(),
            Access::Members,
            Access::Sysops,
            64,
        )
    };
    let choices = |name: &str, selected: Access| {
        markup! {
            select name=(name) {
                @for (access, label) in [
                    (Access::Members, "Everyone with an account on this node"),
                    (Access::Sysops, "SysOps only"),
                ] {
                    option value=(access.key()) selected[selected == access] { (label) }
                }
            }
        }
    };
    let content = markup! {
        p.back { a href="/files/" { "File areas" } }
        p.lede {
            "A file area is a shared folder on this node, like the file libraries on an old BBS. "
            "Give it a name, choose who may download and upload, and set how much disk space it may use."
        }
        section.panel {
            h2 { "Area details" }
            form action=(path) method="post" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="request" value=(command_nonce());
                fieldset {
                    legend { "Name" }
                    (field("Area name", "Shown in the list of file areas, for example \"Shared Manuals\".", markup! {
                        input name="title" maxlength="120" value=(title) required;
                    }))
                    @if let Some(revision) = revision {
                        input type="hidden" name="revision" value=(revision);
                    } @else {
                        label {
                            span { "Web address " span.optional { "(optional)" } }
                            span.hint { "The short name in this area's link. Lowercase letters, numbers and dashes. Leave it empty to make one from the name. It cannot be changed later." }
                            span.affix {
                                span aria-hidden="true" { "/files/areas/" }
                                input name="slug" pattern="[a-z0-9\\-]{1,32}" maxlength="32" autocapitalize="none" spellcheck="false" placeholder="shared-manuals";
                            }
                        }
                    }
                }
                fieldset {
                    legend { "Who can use it" }
                    (field("Who can see and download files", "SysOps can always see every area.", choices("download", download)))
                    (field("Who can upload files", "Uploaders can remove their own files. SysOps can remove any file.", choices("upload", upload)))
                }
                fieldset {
                    legend { "Storage" }
                    (field(
                        "Space limit in MiB",
                        "The most disk space all files in this area may use together, from 1 to 1024 MiB. Each single file can be up to 16 MiB. A phone photo is about 3 MiB.",
                        markup! { input type="number" name="quota" min="1" max="1024" value=(quota) inputmode="numeric" required; },
                    ))
                }
                button type="submit" { (button) }
            }
        }
    };
    page(state, StatusCode::OK, &heading, content)
}

/// "Downloads: … · Uploads: …" in plain words.
fn access_summary(policy: &Policy) -> String {
    let who = |access: Access| match access {
        Access::Members => "everyone with an account",
        Access::Sysops => "SysOps only",
    };
    format!(
        "Downloads: {} · Uploads: {}",
        who(policy.download),
        who(policy.upload)
    )
}

/// A storage meter drawn with block characters, readable without CSS.
fn gauge(used: i64, quota: i64) -> Markup {
    const CELLS: i64 = 24;
    let quota = quota.max(1);
    let used = used.clamp(0, quota);
    let mut filled = used * CELLS / quota;
    if used > 0 && filled == 0 {
        filled = 1;
    }
    let percent = used * 100 / quota;
    markup! {
        p.gauge role="img" aria-label={ "Storage: " (size_text(used)) " of " (size_text(quota)) " used" } {
            span.bar {
                "SPACE ["
                span.fill { ("█".repeat(filled as usize)) }
                span.rest { ("░".repeat((CELLS - filled) as usize)) }
                "]"
            }
            " " (percent) "% · " (size_text(used)) " of " (size_text(quota))
        }
    }
}

async fn new_area(State(state): State<Sessions>, headers: HeaderMap) -> Response {
    match form_access(&state, &headers).await {
        Some((account, csrf)) if account.role == Role::Sysop => editor(&state, &csrf, None),
        Some(_) => problem(&state, StatusCode::FORBIDDEN),
        None => login(),
    }
}

async fn settings(
    State(state): State<Sessions>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let Some((account, csrf)) = form_access(&state, &headers).await else {
        return Ok(login());
    };
    if account.role != Role::Sysop {
        return Ok(problem(&state, StatusCode::FORBIDDEN));
    }
    match state
        .read(move |_, path| Ok(files::read_area(&open_reader(path)?, &slug, account.id)))
        .await?
    {
        Ok((area, _)) => Ok(editor(&state, &csrf, Some(area))),
        Err(error) => Ok(problem(&state, status(error))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(deserialize_with = "password")]
    csrf: Zeroizing<String>,
    request: String,
    slug: Option<String>,
    revision: Option<i64>,
    title: String,
    download: String,
    upload: String,
    quota: i64,
}

async fn create(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    headers: HeaderMap,
    input: Result<Form<Change>, FormRejection>,
) -> Result<Response, StatusCode> {
    save(state, origin, headers, None, input).await
}

async fn change(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    input: Result<Form<Change>, FormRejection>,
) -> Result<Response, StatusCode> {
    save(state, origin, headers, Some(slug), input).await
}

async fn save(
    state: Sessions,
    origin: RequestOrigin,
    headers: HeaderMap,
    slug: Option<String>,
    input: Result<Form<Change>, FormRejection>,
) -> Result<Response, StatusCode> {
    check_origin(&headers, &origin)?;
    let Some((account, _)) = form_access(&state, &headers).await else {
        return Ok(login());
    };
    if account.role != Role::Sysop {
        return Ok(problem(&state, StatusCode::FORBIDDEN));
    }
    let session = token(&headers)?;
    let Form(change) = input.map_err(|error| error.status())?;
    if !request_id(&change.request) {
        return Err(StatusCode::BAD_REQUEST);
    }
    // A new area with an empty address field gets one made from its title.
    let new_slug = change.slug.map(|slug| match slug.trim() {
        "" => address_from(&change.title),
        slug => slug.to_owned(),
    });
    let slug = match (slug, new_slug, change.revision) {
        (None, Some(slug), None) | (Some(slug), None, Some(_)) if files::valid_slug(&slug) => slug,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let policy = Policy {
        title: change.title.trim().into(),
        download: Access::parse(&change.download).ok_or(StatusCode::BAD_REQUEST)?,
        upload: Access::parse(&change.upload).ok_or(StatusCode::BAD_REQUEST)?,
        quota: change
            .quota
            .checked_mul(MIB)
            .ok_or(StatusCode::BAD_REQUEST)?,
    };
    let fingerprint = serde_json::to_vec(&(
        "area",
        &slug,
        change.revision,
        &policy.title,
        policy.download.key(),
        policy.upload.key(),
        policy.quota,
    ))
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    let auth = state.auth.clone();
    let destination = format!("/files/areas/{slug}/");
    let result = state
        .writer
        .submit_service(Priority::Interactive, move |database| {
            database.transaction_service_checked(
                Command {
                    namespace: &format!("files:{}", account.id),
                    id: &change.request,
                    request: &fingerprint,
                },
                Class::Control,
                64 * 1024,
                |tx| {
                    let actor = auth
                        .authorize_mutation(tx, &session, &change.csrf, &origin.0)
                        .map_err(Error::Identity)?;
                    let current = auth.require_sysop(tx, &actor).map_err(Error::Identity)?;
                    if current.id != account.id {
                        return Err(Error::Forbidden);
                    }
                    Ok(current.id)
                },
                |tx, actor| {
                    files::configure(tx, &slug, actor, change.revision, &policy)?;
                    Ok(Vec::new())
                },
            )
        })
        .map_err(|error| status(error.into()))?
        .wait()
        .await;
    Ok(match result {
        Ok(_) => Redirect::to(&destination).into_response(),
        Err(error) => problem(&state, status(error)),
    })
}

fn status(error: Error) -> StatusCode {
    use bbsbox_storage::Error as Storage;
    match error {
        Error::InvalidInput => StatusCode::UNPROCESSABLE_ENTITY,
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Missing => StatusCode::NOT_FOUND,
        Error::Quota | Error::Storage(Storage::DiskPressure { .. }) => {
            StatusCode::INSUFFICIENT_STORAGE
        }
        Error::Storage(Storage::BlobTooLarge) => StatusCode::PAYLOAD_TOO_LARGE,
        Error::Conflict | Error::Storage(Storage::ReusedCommandId) => StatusCode::CONFLICT,
        Error::Identity(error) => super::super::failure(error),
        Error::Storage(Storage::QueueFull | Storage::WriterClosed | Storage::MaintenancePaused) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn size_text(bytes: impl TryInto<u64>) -> String {
    let bytes: u64 = bytes.try_into().unwrap_or(0);
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}
