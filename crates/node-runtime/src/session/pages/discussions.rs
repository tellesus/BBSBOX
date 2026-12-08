// SPDX-License-Identifier: AGPL-3.0-or-later
//! Browser entry for local signed discussion boards.
use super::{
    RequestOrigin, Sessions, address_from, check_origin, current_account, event_id, event_key,
    field, form, form_access, html, template, text, token, trusted,
};
use axum::{
    Extension, Form, Router,
    extract::{DefaultBodyLimit, Path, Query, State, rejection::FormRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use bbsbox_discussions::{self as boards, Change};
use bbsbox_event_codec::EventId;
use bbsbox_identity::Role;
use bbsbox_storage::{Command, disk::Class, writer::Priority};
use maud::{Markup, html as markup};
use serde::Deserialize;

const TEMPLATE: &str = include_str!("../../../../../web/shell/compiled/discussions.html");
const PAGE_SIZE: usize = 100;

pub(super) fn routes() -> Router<Sessions> {
    Router::new()
        .route("/discussions/", get(list).post(create_board))
        .route("/discussions/{board}/", get(board))
        .route("/discussions/{board}/{thread}/", get(thread))
        .route(
            "/discussions/{board}/new/",
            post(create_thread).layer(DefaultBodyLimit::max(160 * 1024)),
        )
        .route(
            "/discussions/{board}/{thread}/reply/",
            post(reply).layer(DefaultBodyLimit::max(160 * 1024)),
        )
        .route(
            "/discussions/{board}/{thread}/{post}/edit/",
            get(editor)
                .post(edit)
                .layer(DefaultBodyLimit::max(160 * 1024)),
        )
        .route(
            "/discussions/{board}/{thread}/{post}/withdraw/",
            post(withdraw).layer(DefaultBodyLimit::max(160 * 1024)),
        )
}

fn render(state: &Sessions, status: StatusCode, title: &str, content: Markup) -> Response {
    html(
        status,
        template(
            state,
            TEMPLATE,
            &[
                ("DISCUSSIONS_TITLE", text(title)),
                ("DISCUSSIONS_CONTENT", content),
            ],
        ),
    )
}

fn problem(state: &Sessions, status: StatusCode) -> Response {
    if status == StatusCode::UNAUTHORIZED {
        return Redirect::to("/login/").into_response();
    }
    let (title, message) = match status {
        StatusCode::NOT_FOUND => (
            "Discussion unavailable",
            "The board, thread, or reply is unavailable.",
        ),
        StatusCode::CONFLICT => (
            "Changes conflict",
            "This board already exists or the form has already been used. Open a fresh form and try again.",
        ),
        StatusCode::FORBIDDEN => (
            "Access refused",
            "Check that you are signed in with the required access.",
        ),
        StatusCode::BAD_REQUEST
        | StatusCode::UNPROCESSABLE_ENTITY
        | StatusCode::PAYLOAD_TOO_LARGE => (
            "Post not accepted",
            "Check the fields and keep the post within the length limit.",
        ),
        _ => ("Discussions unavailable", "Try again shortly."),
    };
    let body = markup! {
        p { (message) }
        p.back { a href="/discussions/" { "Discussions" } }
    };
    render(state, status, title, body)
}

async fn read<T: Send + 'static>(
    state: &Sessions,
    operation: impl FnOnce(std::path::PathBuf) -> Result<T, boards::Error> + Send + 'static,
) -> Result<T, StatusCode> {
    let permit = state
        .workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let path = state.database.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation(path)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(board_status)
}

#[derive(Deserialize, Default)]
struct Page {
    after: Option<String>,
    time: Option<i64>,
    id: Option<String>,
    focus: Option<String>,
}

impl Page {
    fn cursor(&self) -> Result<Option<(i64, EventId)>, StatusCode> {
        match (self.time, self.id.as_deref()) {
            (None, None) => Ok(None),
            (Some(time), Some(id)) => Ok(Some((time, event_id(id)?))),
            _ => Err(StatusCode::BAD_REQUEST),
        }
    }
}

async fn list(
    State(state): State<Sessions>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Response {
    let result = read(&state, move |path| {
        boards::boards(&bbsbox_storage::open_reader(path)?, page.after.as_deref())
    })
    .await;
    let rows = match result {
        Ok(rows) => rows,
        Err(status) => return problem(&state, status),
    };
    let create = match form_access(&state, &headers).await {
        Some((account, csrf)) if account.role == Role::Sysop => Some(form(
            "/discussions/",
            &csrf,
            "Create board",
            markup! {
                (field("Board title", "The name people see in the board list.", markup! {
                    input name="title" maxlength="120" required;
                }))
                label {
                    span { "Web address " span.optional { "(optional)" } }
                    span.hint { "The short name in this board's link. Lowercase letters, numbers and dashes. Leave it empty to make one from the title, so \"Garden Club\" becomes garden-club. It cannot be changed later." }
                    span.affix {
                        span aria-hidden="true" { "/discussions/" }
                        input name="board" pattern="[a-z0-9\\-]+" maxlength="32" autocapitalize="none" spellcheck="false" placeholder="garden-club";
                    }
                }
            },
        )),
        _ => None,
    };
    let content = markup! {
        p.lede { "Message boards hosted on this node. Pick a board to read its threads. Everything posted here stays on this box." }
        @if rows.is_empty() {
            p { "No boards yet." }
        } @else {
            ul {
                @for row in &rows {
                    li { a href={ "/discussions/" (row.slug) "/" } { (row.title) } }
                }
            }
            @if rows.len() == PAGE_SIZE {
                p { a href={ "?after=" (rows.last().expect("full page").slug) } { "More boards" } }
            }
        }
        @if let Some(create) = create { (create) }
    };
    render(&state, StatusCode::OK, "Discussions", content)
}

async fn board(
    State(state): State<Sessions>,
    Path(board): Path<String>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Response {
    let cursor = match page.cursor() {
        Ok(cursor) => cursor,
        Err(status) => return problem(&state, status),
    };
    let lookup = board.clone();
    let result = read(&state, move |path| {
        let connection = bbsbox_storage::open_reader(path)?;
        Ok((
            boards::board_title(&connection, &lookup)?,
            boards::threads(&connection, &lookup, cursor)?,
        ))
    })
    .await;
    let (title, rows) = match result {
        Ok(result) => result,
        Err(status) => return problem(&state, status),
    };
    let start = form_access(&state, &headers).await.map(|(_, csrf)| {
        form(
            &format!("/discussions/{board}/new/"),
            &csrf,
            "Start thread",
            markup! {
                label { "Thread title " input name="title" maxlength="120" required; }
                (field("First post", "Plain text. Markdown such as **bold** and lists works too.", markup! {
                    textarea name="text" rows="6" required {}
                }))
            },
        )
    });
    let content = markup! {
        p.back { a href="/discussions/" { "All boards" } }
        @if rows.is_empty() {
            p { "No threads yet. Start the first one below." }
        } @else {
            ul {
                @for row in &rows {
                    li {
                        a href={ "/discussions/" (board) "/" (event_key(row.id)) "/" } { (row.title) }
                        " " span.meta { "by " (row.username) }
                    }
                }
            }
            @if rows.len() == PAGE_SIZE {
                @let last = rows.last().expect("full page");
                p { a href={ "?time=" (last.created_at) "&id=" (event_key(last.id)) } { "Older threads" } }
            }
        }
        @if let Some(start) = start {
            (start)
        } @else {
            p { a href="/login/" { "Sign in" } " to start a thread." }
        }
    };
    render(&state, StatusCode::OK, &title, content)
}

async fn thread(
    State(state): State<Sessions>,
    Path((board, key)): Path<(String, String)>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Response {
    let (id, cursor) = match (event_id(&key), page.cursor()) {
        (Ok(id), Ok(cursor)) => (id, cursor),
        (Err(status), _) | (_, Err(status)) => return problem(&state, status),
    };
    let focus = match page.focus.as_deref().map(event_id).transpose() {
        Ok(focus) if focus.is_none() || cursor.is_none() => focus,
        Ok(_) => return problem(&state, StatusCode::BAD_REQUEST),
        Err(status) => return problem(&state, status),
    };
    let lookup = board.clone();
    let result = read(&state, move |path| {
        let connection = bbsbox_storage::open_reader(path)?;
        let title = boards::thread_title(&connection, &lookup, id)?;
        let cursor = match focus {
            Some(focus) => boards::before_post(&connection, id, focus)?,
            None => cursor,
        };
        let posts = boards::posts(&connection, &lookup, id, cursor)?
            .into_iter()
            .map(|post| {
                let rendered = if post.withdrawn {
                    markup! { p { "Post withdrawn." } }
                } else {
                    trusted(boards::render_markdown(&post.text))
                };
                (post, rendered)
            })
            .collect::<Vec<_>>();
        Ok((title, posts))
    })
    .await;
    let (title, rows) = match result {
        Ok(result) => result,
        Err(status) => return problem(&state, status),
    };
    let access = form_access(&state, &headers).await;
    let reply = access.as_ref().map(|(_, csrf)| {
        let fields = markup! {
            label {
                "Reply to "
                select name="parent" {
                    option value=(key) { "The first post" }
                    @for (row, _) in &rows {
                        @if row.parent.is_some() {
                            @let post = event_key(row.id);
                            option value=(post) { (row.username) " · " (&post[..8]) }
                        }
                    }
                }
            }
            label { "Your reply " textarea name="text" rows="6" required {} }
        };
        form(
            &format!("/discussions/{board}/{key}/reply/"),
            csrf,
            "Post reply",
            fields,
        )
    });
    let content = markup! {
        p.back { a href={ "/discussions/" (board) "/" } { "Back to board" } }
        @if focus.is_some() || cursor.is_some() {
            p { a href={ "/discussions/" (board) "/" (key) "/" } { "Start of thread" } }
        }
        @for (row, rendered) in &rows {
            @let post = event_key(row.id);
            article id={ "post-" (post) } {
                header {
                    h2 { a href={ "/directory/" (row.username) "/" } { (row.username) } }
                    @if let Some(parent) = row.parent {
                        @let parent_key = event_key(parent);
                        span.meta { "↳ replying to " a href={ "?focus=" (parent_key) "#post-" (parent_key) } { "an earlier post" } }
                    }
                }
                (rendered)
                @if !row.withdrawn
                    && access
                        .as_ref()
                        .is_some_and(|(account, _)| account.username == row.username)
                {
                    p.meta { a href={ "/discussions/" (board) "/" (key) "/" (post) "/edit/" } { "Edit or withdraw" } }
                }
            }
        }
        @if rows.len() == boards::POST_PAGE_SIZE {
            @let last = &rows.last().expect("full page").0;
            p { a href={ "?time=" (last.created_at) "&id=" (event_key(last.id)) } { "More replies" } }
        }
        @if let Some(reply) = reply {
            (reply)
        } @else {
            p { a href="/login/" { "Sign in" } " to reply." }
        }
    };
    render(&state, StatusCode::OK, &title, content)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    #[serde(deserialize_with = "super::password")]
    csrf: zeroize::Zeroizing<String>,
    request: String,
    board: Option<String>,
    title: Option<String>,
    text: Option<String>,
    parent: Option<String>,
    previous: Option<String>,
}

#[derive(Clone, Copy)]
enum Kind {
    Board,
    Thread,
    Reply(EventId),
    Edit(EventId, EventId),
    Withdraw(EventId, EventId),
}

async fn editor(
    State(state): State<Sessions>,
    Path((board, thread, post)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some((account, csrf)) = form_access(&state, &headers).await else {
        return problem(&state, StatusCode::UNAUTHORIZED);
    };
    let (Ok(thread_id), Ok(post_id)) = (event_id(&thread), event_id(&post)) else {
        return problem(&state, StatusCode::NOT_FOUND);
    };
    let lookup = board.clone();
    let result = read(&state, move |path| {
        boards::current_post(
            &bbsbox_storage::open_reader(path)?,
            &lookup,
            thread_id,
            post_id,
        )
    })
    .await;
    let current = match result {
        Ok(post) => post,
        Err(status) => return problem(&state, status),
    };
    if current.username != account.username {
        return problem(&state, StatusCode::FORBIDDEN);
    }
    if current.withdrawn {
        return problem(&state, StatusCode::CONFLICT);
    }
    let target = format!("/discussions/{board}/{thread}/{post}");
    let revision = markup! {
        input type="hidden" name="previous" value=(event_key(current.revision));
    };
    let content = markup! {
        p.back { a href={ "/discussions/" (board) "/" (thread) "/?focus=" (post) "#post-" (post) } { "Return to post" } }
        (form(
            &format!("{target}/edit/"),
            &csrf,
            "Save edit",
            markup! {
                (revision)
                label { "Post " textarea name="text" rows="8" required { "\n" (current.text) } }
            },
        ))
        (form(&format!("{target}/withdraw/"), &csrf, "Withdraw post", markup! {
            p.hint { "Withdrawing replaces the text with \"Post withdrawn.\" for everyone. Replies stay in place." }
            (revision)
        }))
    };
    render(&state, StatusCode::OK, "Edit post", content)
}

async fn edit(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    Path((board, thread, post)): Path<(String, String, String)>,
    headers: HeaderMap,
    form: Result<Form<Submission>, FormRejection>,
) -> Response {
    match (event_id(&thread), event_id(&post)) {
        (Ok(thread), Ok(post)) => {
            write_form(
                state,
                origin,
                headers,
                board,
                Kind::Edit(thread, post),
                form,
            )
            .await
        }
        _ => problem(&state, StatusCode::NOT_FOUND),
    }
}

async fn withdraw(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    Path((board, thread, post)): Path<(String, String, String)>,
    headers: HeaderMap,
    form: Result<Form<Submission>, FormRejection>,
) -> Response {
    match (event_id(&thread), event_id(&post)) {
        (Ok(thread), Ok(post)) => {
            write_form(
                state,
                origin,
                headers,
                board,
                Kind::Withdraw(thread, post),
                form,
            )
            .await
        }
        _ => problem(&state, StatusCode::NOT_FOUND),
    }
}

async fn create_board(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    headers: HeaderMap,
    form: Result<Form<Submission>, FormRejection>,
) -> Response {
    // An empty address field means "make one from the title".
    let board = form
        .as_ref()
        .ok()
        .map(|form| match form.board.as_deref().map(str::trim) {
            Some(board) if !board.is_empty() => board.to_owned(),
            _ => address_from(form.title.as_deref().unwrap_or_default()),
        })
        .unwrap_or_default();
    write_form(state, origin, headers, board, Kind::Board, form).await
}

async fn create_thread(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    Path(board): Path<String>,
    headers: HeaderMap,
    form: Result<Form<Submission>, FormRejection>,
) -> Response {
    write_form(state, origin, headers, board, Kind::Thread, form).await
}

async fn reply(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    Path((board, thread)): Path<(String, String)>,
    headers: HeaderMap,
    form: Result<Form<Submission>, FormRejection>,
) -> Response {
    match event_id(&thread) {
        Ok(thread) => write_form(state, origin, headers, board, Kind::Reply(thread), form).await,
        Err(status) => problem(&state, status),
    }
}

async fn write_form(
    state: Sessions,
    origin: RequestOrigin,
    headers: HeaderMap,
    board: String,
    kind: Kind,
    form: Result<Form<Submission>, FormRejection>,
) -> Response {
    match write_checked(&state, origin, headers, &board, kind, form).await {
        Ok(id) => {
            let target = match kind {
                Kind::Board => format!("/discussions/{board}/"),
                Kind::Thread => format!("/discussions/{board}/{}/", event_key(id)),
                Kind::Reply(thread) => {
                    let reply = event_key(id);
                    format!(
                        "/discussions/{board}/{}/?focus={reply}#post-{reply}",
                        event_key(thread)
                    )
                }
                Kind::Edit(thread, post) | Kind::Withdraw(thread, post) => {
                    let post = event_key(post);
                    format!(
                        "/discussions/{board}/{}/?focus={post}#post-{post}",
                        event_key(thread)
                    )
                }
            };
            Redirect::to(&target).into_response()
        }
        Err(status) => problem(&state, status),
    }
}

async fn write_checked(
    state: &Sessions,
    origin: RequestOrigin,
    headers: HeaderMap,
    board: &str,
    kind: Kind,
    form: Result<Form<Submission>, FormRejection>,
) -> Result<EventId, StatusCode> {
    check_origin(&headers, &origin)?;
    let account = current_account(state, &headers).await?;
    let session = token(&headers)?;
    let Form(input) = form.map_err(|error| error.status())?;
    if input.request.len() != 32 || !input.request.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let title = input.title.unwrap_or_default();
    let text = input.text.unwrap_or_default().replace("\r\n", "\n");
    let parent = input.parent.as_deref().map(event_id).transpose()?;
    let previous = input.previous.as_deref().map(event_id).transpose()?;
    let operation = match kind {
        Kind::Board => "board",
        Kind::Thread => "thread",
        Kind::Reply(_) => "reply",
        Kind::Edit(_, _) => "edit",
        Kind::Withdraw(_, _) => "withdraw",
    };
    let route_thread = match kind {
        Kind::Reply(id) => Some(event_key(id)),
        _ => None,
    };
    let fingerprint = match kind {
        Kind::Edit(thread, post) | Kind::Withdraw(thread, post) => serde_json::to_vec(&(
            operation,
            board,
            event_key(thread),
            event_key(post),
            previous.map(event_key),
            &text,
        )),
        _ => serde_json::to_vec(&(
            operation,
            board,
            &title,
            &text,
            route_thread,
            parent.map(event_key),
        )),
    }
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    let auth = state.auth.clone();
    let signer = state.signer.clone();
    let service = state.boards.clone();
    let board = board.to_owned();
    let receipt = state
        .writer
        .submit_service(Priority::Interactive, move |database| {
            let now = bbsbox_storage::clock::Clock::wall_millis(
                &bbsbox_storage::clock::SystemClock::default(),
            );
            database.transaction_service_checked(
                Command {
                    namespace: &format!("discussions:{}", account.id),
                    id: &input.request,
                    request: &fingerprint,
                },
                Class::Content,
                256 * 1024,
                |tx| {
                    let actor = auth
                        .authorize_mutation(tx, &session, &input.csrf, &origin.0)
                        .map_err(boards::Error::Identity)?;
                    let current = auth
                        .mutation_account(tx, &actor)
                        .map_err(boards::Error::Identity)?;
                    if current.id != account.id
                        || (matches!(kind, Kind::Board) && current.role != Role::Sysop)
                    {
                        return Err(boards::Error::Forbidden);
                    }
                    Ok(current)
                },
                |tx, account| {
                    let change = match kind {
                        Kind::Board => Change::Board { title: &title },
                        Kind::Thread => Change::Thread {
                            title: &title,
                            text: &text,
                        },
                        Kind::Reply(thread) => {
                            let parent = parent.ok_or(boards::Error::MissingParent)?;
                            if boards::reply_thread(tx, &board, parent)? != thread {
                                return Err(boards::Error::MissingParent);
                            }
                            Change::Reply {
                                parent,
                                text: &text,
                            }
                        }
                        Kind::Edit(thread, post) | Kind::Withdraw(thread, post) => {
                            if boards::reply_thread(tx, &board, post)? != thread {
                                return Err(boards::Error::MissingParent);
                            }
                            let previous = previous.ok_or(boards::Error::RevisionChanged)?;
                            if matches!(kind, Kind::Edit(_, _)) {
                                Change::Edit {
                                    post,
                                    previous,
                                    text: &text,
                                }
                            } else {
                                Change::Withdraw { post, previous }
                            }
                        }
                    };
                    service
                        .record(tx, &signer, &account, &board, change, now)
                        .map(|id| id.bytes().to_vec())
                },
            )
        })
        .map_err(|error| board_status(error.into()))?
        .wait()
        .await
        .map_err(board_status)?;
    Ok(EventId::from_bytes(
        receipt
            .bytes
            .try_into()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    ))
}

fn board_status(error: boards::Error) -> StatusCode {
    use bbsbox_storage::Error as Storage;
    match error {
        boards::Error::Identity(error) => super::super::failure(error),
        boards::Error::InvalidInput => StatusCode::UNPROCESSABLE_ENTITY,
        boards::Error::Forbidden => StatusCode::FORBIDDEN,
        boards::Error::MissingBoard | boards::Error::MissingParent => StatusCode::NOT_FOUND,
        boards::Error::BoardExists
        | boards::Error::RevisionChanged
        | boards::Error::NoChange
        | boards::Error::Storage(Storage::ReusedCommandId) => StatusCode::CONFLICT,
        boards::Error::Storage(
            Storage::QueueFull
            | Storage::WriterClosed
            | Storage::MaintenancePaused
            | Storage::DiskPressure { .. },
        ) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
