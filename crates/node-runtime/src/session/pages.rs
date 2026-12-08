// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local server forms built from prerendered SvelteKit templates.
//!
//! The page shells come from `web/shell/compiled/*.html` and carry
//! `__BBSBOX_<SLOT>__` markers. Every slot is filled with typed [`Markup`]
//! produced by Maud's `html!` macro, so text is escaped by construction and
//! raw HTML must be opted into explicitly with [`PreEscaped`].
use super::{
    Credentials, RequestOrigin, Sessions, change_session, check_origin, cookie_header,
    current_account, password, sign_in, token, with_cookies,
};
use axum::{
    Extension, Form, Router,
    extract::{OriginalUri, State, rejection::FormRejection},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use bbsbox_event_codec::EventId;
use bbsbox_identity::Account;
use bbsbox_identity::{
    Role,
    session::{Login, csrf_from_cookie_header},
};
use maud::{Markup, PreEscaped, html as markup};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use zeroize::Zeroizing;

const HOME: &str = include_str!("../../../../web/shell/compiled/home.html");
const SIGN_IN: &str = include_str!("../../../../web/shell/compiled/login.html");
const ACCOUNT: &str = include_str!("../../../../web/shell/compiled/account.html");
const STATUS: &str = include_str!("../../../../web/shell/compiled/status.html");
const STYLE: &str = include_str!("../../../../web/shell/static/shell.css");
const UNAVAILABLE: &str = include_str!("../../../../web/shell/compiled/unavailable.html");
const SHELL_STATE: &str = include_str!("../../../../web/shell/static/shell-state.js");
mod accounts;
mod discussions;
pub(super) mod feeds;
mod files;
mod games;
pub(super) mod gatherings;
mod groups;
mod mail;
mod profiles;
mod site;
mod theme;

pub(super) fn routes() -> Router<Sessions> {
    Router::new()
        .route("/", get(home))
        .route("/login/", get(login_page).post(login_form))
        .route("/status/", get(status))
        .route("/account/", get(account))
        .route("/account/sign-out/", post(sign_out_form))
        .route(
            "/assets/shell-state.js",
            get(|| async { crate::asset(SHELL_STATE, "text/javascript; charset=utf-8") }),
        )
        .merge(accounts::routes())
        .merge(discussions::routes())
        .merge(feeds::routes())
        .merge(files::routes())
        .merge(games::routes())
        .merge(gatherings::routes())
        .merge(groups::routes())
        .merge(mail::routes())
        .merge(profiles::routes())
        .merge(site::routes())
        .merge(theme::routes())
        .fallback(fallback)
}

/// Fills a prerendered page shell. Each slot value is typed markup, so a
/// caller cannot pass unescaped text by accident.
fn template(state: &Sessions, mut source: &str, slots: &[(&str, Markup)]) -> String {
    let menu = state
        .site
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .menu();
    let mut body = String::with_capacity(source.len());
    while let Some((before, suffix)) = source.split_once("__BBSBOX_") {
        let (slot, rest) = suffix.split_once("__").expect("verified template slot");
        body.push_str(before);
        if slot == "NAV" {
            body.push_str(&navigation(menu, state.game.is_some()).0);
        } else if slot == "SITE_NAME" {
            body.push_str(&text(&state.node_name).0);
        } else {
            body.push_str(
                &slots
                    .iter()
                    .find(|(key, _)| *key == slot)
                    .expect("known template slot")
                    .1
                    .0,
            );
        }
        source = rest;
    }
    body.push_str(source);
    body
}

fn navigation(menu: &str, games: bool) -> Markup {
    markup! {
        @for (href, label) in menu.split(',').map(menu_link) {
            a href=(href) { (label) }
        }
        a href="/discussions/" { "Discussions" }
        a href="/mail/" { "Mail" }
        a href="/directory/" { "Directory" }
        a href="/feeds/" { "Feed" }
        a href="/events/" { "Events" }
        a href="/groups/" { "Groups" }
        a href="/files/" { "Files" }
        @if games {
            a href="/games/" { "Games" }
        }
    }
}

fn menu_link(item: &str) -> (&'static str, &'static str) {
    match item {
        "home" => ("/", "Home"),
        "account" => ("/account/", "Account"),
        "status" => ("/status/", "Status"),
        _ => unreachable!("validated menu"),
    }
}

/// Escaped plain text for a slot.
fn text(value: &str) -> Markup {
    markup! { (value) }
}

/// Markup this module already trusts, such as sanitized Markdown output.
fn trusted(value: String) -> Markup {
    PreEscaped(value)
}

fn event_key(id: EventId) -> String {
    hex::encode(id.bytes())
}

fn event_id(value: &str) -> Result<EventId, StatusCode> {
    let mut bytes = [0; 32];
    if value.len() != 64
        || value
            .bytes()
            .any(|byte| !(byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        || hex::decode_to_slice(value, &mut bytes).is_err()
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(EventId::from_bytes(bytes))
}

async fn form_access(
    state: &Sessions,
    headers: &HeaderMap,
) -> Option<(Account, zeroize::Zeroizing<String>)> {
    let account = current_account(state, headers).await.ok()?;
    let cookies = cookie_header(headers).ok()?;
    let csrf = csrf_from_cookie_header(&cookies).ok()?;
    Some((account, zeroize::Zeroizing::new(csrf.to_owned())))
}

/// A POST form carrying the CSRF token and a fresh idempotency nonce,
/// framed as a titled panel.
fn form(action: &str, csrf: &str, label: &str, fields: Markup) -> Markup {
    let request = command_nonce();
    markup! {
        section.panel {
            h2 { (label) }
            form action=(action) method="post" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="request" value=(request);
                (fields)
                button type="submit" { (label) }
            }
        }
    }
}

/// A labelled form control with a short explanation under the label.
fn field(label: &str, hint: &str, control: Markup) -> Markup {
    markup! {
        label {
            (label)
            span.hint { (hint) }
            (control)
        }
    }
}

/// Turns a title into a short web address such as `garden-club`, for forms
/// where the address field was left empty. Returns an empty string when the
/// title has no usable letters or digits.
fn address_from(title: &str) -> String {
    let mut slug = String::with_capacity(32);
    for character in title.chars() {
        if slug.len() >= 32 {
            break;
        }
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').to_owned()
}

fn command_nonce() -> String {
    let mut request = [0; 16];
    OsRng.fill_bytes(&mut request);
    hex::encode(request)
}

fn html(status: StatusCode, body: String) -> Response {
    let mut response = (status, Html(body)).into_response();
    // Native POST forms include the exact same-origin Origin header under this policy.
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    response
}

async fn fallback(
    State(state): State<Sessions>,
    OriginalUri(uri): OriginalUri,
    method: Method,
) -> Response {
    let path = uri.path();
    if path.starts_with("/api/")
        || path.starts_with("/assets/")
        || !matches!(method, Method::GET | Method::HEAD)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let section = path.split('/').nth(1).unwrap_or_default();
    let (title, message) = match section {
        "people" | "discussions" | "events" | "mail" | "games" => (
            "Section unavailable",
            "This section is unavailable on this node.",
        ),
        _ => (
            "Page not found",
            "Check the address or return to the node home page.",
        ),
    };
    html(
        StatusCode::NOT_FOUND,
        template(
            &state,
            UNAVAILABLE,
            &[("PAGE_TITLE", text(title)), ("PAGE_MESSAGE", text(message))],
        ),
    )
}

async fn home(State(state): State<Sessions>) -> Response {
    let welcome = site::welcome(&state);
    html(
        StatusCode::OK,
        template(
            &state,
            HOME,
            &[("NODE_NAME", text(&state.node_name)), ("WELCOME", welcome)],
        ),
    )
}

fn render_login(state: &Sessions, status: StatusCode, message: &str) -> Response {
    let body = template(
        state,
        SIGN_IN,
        &[
            ("LOGIN_MESSAGE", text(message)),
            ("NODE_NAME", text(&state.node_name)),
        ],
    );
    html(status, body)
}

async fn login_page(State(state): State<Sessions>) -> Response {
    render_login(&state, StatusCode::OK, "")
}

async fn login_form(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    headers: HeaderMap,
    payload: Result<Form<Credentials>, FormRejection>,
) -> Result<Response, StatusCode> {
    check_origin(&headers, &origin)?;
    let Form(credentials) = match payload {
        Ok(payload) => payload,
        Err(error) => {
            return Ok(render_login(
                &state,
                error.status(),
                "Enter your username and password.",
            ));
        }
    };
    let login = match sign_in(state.clone(), origin, credentials).await {
        Ok(login) => login,
        Err(status) => {
            let message = match status {
                StatusCode::UNAUTHORIZED => "Username or password is incorrect.",
                StatusCode::TOO_MANY_REQUESTS => "Too many attempts. Try again in a minute.",
                _ => "Sign-in is unavailable. Try again shortly.",
            };
            return Ok(render_login(&state, status, message));
        }
    };
    let [session, csrf] = login.cookie_headers().map(Zeroizing::new);
    Ok(with_cookies(Redirect::to("/account/"), [&session, &csrf]))
}

async fn account(
    State(state): State<Sessions>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let account = match current_account(&state, &headers).await {
        Ok(account) => account,
        Err(StatusCode::UNAUTHORIZED) => return Ok(Redirect::to("/login/").into_response()),
        Err(status) => return Err(status),
    };
    let cookies = cookie_header(&headers)?;
    let Ok(csrf) = csrf_from_cookie_header(&cookies) else {
        return Ok(Redirect::to("/login/").into_response());
    };
    let sysop_links = markup! {
        @if account.role == Role::Sysop {
            section.panel {
                h2 { "SysOp tools" }
                ul.menu {
                    li { a href="/settings/accounts/" { "Create account" } " " span.hint { "Add a neighbor and set their first password." } }
                    li { a href="/settings/site/" { "Site settings" } " " span.hint { "Home page welcome message, text art and menu order." } }
                    li { a href="/settings/theme/" { "Theme" } " " span.hint { "The colors every page is drawn with." } }
                    li { a href="/files/new/" { "New file area" } " " span.hint { "Start a shared file library." } }
                    li { a href="/discussions/" { "Discussion boards" } " " span.hint { "Create boards from the bottom of the board list." } }
                }
            }
        }
    };
    let role = match account.role {
        Role::Sysop => {
            markup! { span.badge { "SysOp" } " " span.hint { "You run this node and can change its settings." } }
        }
        Role::Member => markup! { span.badge { "Member" } },
    };
    let body = template(
        &state,
        ACCOUNT,
        &[
            ("CSRF", text(csrf)),
            ("ROLE", role),
            ("SYSOP_LINK", sysop_links),
            ("USERNAME", text(&account.username)),
        ],
    );
    Ok(html(StatusCode::OK, body))
}

async fn status(State(state): State<Sessions>) -> Response {
    let body = template(
        &state,
        STATUS,
        &[
            ("NODE_NAME", text(&state.node_name)),
            ("NODE_ID", text(&state.signer.id().to_string())),
            ("VERSION", text(env!("CARGO_PKG_VERSION"))),
        ],
    );
    html(StatusCode::OK, body)
}

async fn sysop_csrf(
    state: &Sessions,
    headers: &HeaderMap,
) -> Result<Zeroizing<String>, StatusCode> {
    if current_account(state, headers).await?.role != Role::Sysop {
        return Err(StatusCode::FORBIDDEN);
    }
    let cookies = cookie_header(headers)?;
    let csrf = csrf_from_cookie_header(&cookies).map_err(|_| StatusCode::UNAUTHORIZED)?;
    Ok(Zeroizing::new(csrf.to_owned()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignOut {
    #[serde(deserialize_with = "password")]
    csrf: Zeroizing<String>,
}

async fn sign_out_form(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    headers: HeaderMap,
    payload: Result<Form<SignOut>, FormRejection>,
) -> Result<Response, StatusCode> {
    check_origin(&headers, &origin)?;
    let Form(form) = payload.map_err(|error| error.status())?;
    let session = match token(&headers) {
        Ok(session) => session,
        Err(StatusCode::UNAUTHORIZED) => return Ok(Redirect::to("/login/").into_response()),
        Err(status) => return Err(status),
    };
    match change_session(state, origin, session, form.csrf, true).await {
        Ok(()) => Ok(with_cookies(
            Redirect::to("/"),
            Login::clear_cookie_headers(),
        )),
        Err(StatusCode::UNAUTHORIZED) => Ok(Redirect::to("/login/").into_response()),
        Err(status) => Err(status),
    }
}
