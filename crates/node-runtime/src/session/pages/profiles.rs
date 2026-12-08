// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local account directory, published profile and owner editor.
use super::{
    RequestOrigin, Sessions, check_origin, form_access, html, password, template, text, token,
};
use axum::{
    Extension, Form, Router,
    extract::{DefaultBodyLimit, Path, Query, State, rejection::FormRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use bbsbox_profiles::{
    self as profiles, Error, Field, Preferences,
    components::{Link, Selection},
};
use bbsbox_storage::{disk::Class, open_reader};
use maud::{Markup, html as markup};
use serde::Deserialize;
use zeroize::Zeroizing;

const TEMPLATE: &str = include_str!("../../../../../web/shell/compiled/directory.html");

pub(super) fn routes() -> Router<Sessions> {
    Router::new()
        .route("/directory/", get(directory))
        .route("/directory/{username}/", get(profile))
        .route(
            "/account/profile/",
            get(editor)
                .post(save)
                .layer(DefaultBodyLimit::max(48 * 1024)),
        )
}

fn page(state: &Sessions, status: StatusCode, title: &str, content: Markup) -> Response {
    html(
        status,
        template(
            state,
            TEMPLATE,
            &[
                ("DIRECTORY_TITLE", text(title)),
                ("DIRECTORY_CONTENT", content),
            ],
        ),
    )
}

fn unavailable(state: &Sessions) -> Response {
    page(
        state,
        StatusCode::NOT_FOUND,
        "Account unavailable",
        markup! { p { a href="/directory/" { "Directory" } } },
    )
}

#[derive(Deserialize)]
struct Browse {
    after: Option<String>,
    username: Option<String>,
}

async fn directory(
    State(state): State<Sessions>,
    headers: HeaderMap,
    Query(query): Query<Browse>,
) -> Result<Response, StatusCode> {
    if form_access(&state, &headers).await.is_none() {
        return Ok(Redirect::to("/login/").into_response());
    }
    if let Some(username) = query.username.filter(|name| !name.trim().is_empty()) {
        return Ok(match bbsbox_identity::normalize_username(username.trim()) {
            Ok(username) => Redirect::to(&format!("/directory/{username}/")).into_response(),
            Err(_) => unavailable(&state),
        });
    }
    let after = query
        .after
        .map(|after| bbsbox_identity::normalize_username(&after))
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let rows = state
        .read(move |_, path| {
            bbsbox_identity::directory_usernames(&open_reader(path)?, after.as_deref())
        })
        .await?;
    let content = markup! {
        p.lede { "Everyone with an account on this node. Open a name to see their profile." }
        p.toolbar { a href="/account/profile/" { "Edit your profile" } }
        section.panel {
            h2 { "Look someone up" }
            form action="/directory/" method="get" {
                label { "Username " input name="username" maxlength="32" autocapitalize="none" spellcheck="false" required; }
                button type="submit" { "Find account" }
            }
        }
        h2 { "Accounts" }
        ul {
            @for username in &rows {
                li { a href={ "/directory/" (username) "/" } { (username) } }
            }
        }
        @if let Some(last) = rows.last().filter(|_| rows.len() == 50) {
            p { a href={ "?after=" (last) } { "Next accounts" } }
        }
    };
    Ok(page(&state, StatusCode::OK, "Directory", content))
}

async fn profile(
    State(state): State<Sessions>,
    Path(username): Path<String>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let Some((account, _)) = form_access(&state, &headers).await else {
        return Ok(Redirect::to("/login/").into_response());
    };
    let providers = state.profile_providers.clone();
    let result = state
        .read(move |_, path| {
            let reader = open_reader(path)?;
            let tx = reader.unchecked_transaction()?;
            Ok(profiles::profile(&tx, &username, account.id, &providers))
        })
        .await?;
    let profile = match result {
        Ok(profile) => profile,
        Err(Error::Identity(
            bbsbox_identity::Error::AccountMissing | bbsbox_identity::Error::InvalidUsername,
        )) => return Ok(unavailable(&state)),
        Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let fields = profile.fields;
    let components = profile.components;
    let content = markup! {
        p.back { a href="/directory/" { "Directory" } }
        @if account.username == profile.username {
            p { a href="/account/profile/" { "Edit your profile" } }
        }
        @for (label, value) in [
            ("Bio", fields.bio),
            ("Message", fields.message),
            ("Email", fields.email),
            ("Phone", fields.phone),
            ("Contact details", fields.contact),
        ] {
            @if let Some(value) = value {
                section { h2 { (label) } p class="welcome" { (value) } }
            }
        }
        @if let Some(feed) = &components.feed {
            (links("Feed", std::slice::from_ref(feed)))
        }
        (links("Hosted events", &components.events))
        (links("Games and characters", &components.games))
        @if let Some(count) = components.drops {
            section { h2 { "Lump Drops" } p { (count) } }
        }
    };
    Ok(page(&state, StatusCode::OK, &profile.username, content))
}

fn links(title: &str, items: &[Link]) -> Markup {
    markup! {
        @if !items.is_empty() {
            section {
                h2 { (title) }
                ul {
                    @for link in items {
                        li { a href=(link.path()) { (link.label()) } }
                    }
                }
            }
        }
    }
}

async fn editor(State(state): State<Sessions>, headers: HeaderMap) -> Result<Response, StatusCode> {
    let Some((account, csrf)) = form_access(&state, &headers).await else {
        return Ok(Redirect::to("/login/").into_response());
    };
    let editor = state
        .read(move |_, path| Ok(profiles::editor(&open_reader(path)?, account.id)))
        .await?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let csrf = csrf.as_str();
    let fields = editor.preferences;
    let installed = state.profile_providers.installed();
    let chosen = fields.components;
    let content = markup! {
        p { a href={ "/directory/" (account.username) "/" } { "View profile" } }
        form action="/account/profile/" method="post" {
            input type="hidden" name="csrf" value=(csrf);
            input type="hidden" name="revision" value=(editor.revision);
            (checkbox("public", "Public profile", fields.public))
            p { "Choose which fields to show on your public profile." }
            @for (key, label, field, limit, multiline) in [
                ("bio", "Bio", &fields.bio, 4096, true),
                ("message", "Short message", &fields.message, 280, false),
                ("email", "Email", &fields.email, 254, false),
                ("phone", "Phone", &fields.phone, 64, false),
                ("contact", "Contact details", &fields.contact, 512, true),
            ] {
                label {
                    (label) " "
                    @if multiline {
                        textarea name=(key) maxlength=(limit) rows="4" { "\n" (field.text) }
                    } @else {
                        input name=(key) maxlength=(limit) value=(field.text);
                    }
                }
                (checkbox(
                    &format!("show_{key}"),
                    &format!("Show {}", label.to_lowercase()),
                    field.publish,
                ))
            }
            @for (enabled, key, label, value) in [
                (installed.feed, "show_feed", "Show feed link", chosen.feed),
                (installed.events, "show_events", "Show hosted events", chosen.events),
                (installed.games, "show_games", "Show games and characters", chosen.games),
                (installed.drops, "show_drops", "Show Lump Drop count", chosen.drops),
            ] {
                @if enabled {
                    (checkbox(key, label, value))
                }
            }
            button type="submit" { "Save profile" }
        }
    };
    Ok(page(&state, StatusCode::OK, "Edit your profile", content))
}

fn checkbox(key: &str, label: &str, value: bool) -> Markup {
    markup! {
        label class="choice" {
            input type="checkbox" name=(key) value="on" checked[value];
            " " (label)
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(deserialize_with = "password")]
    csrf: Zeroizing<String>,
    revision: i64,
    public: Option<String>,
    bio: String,
    message: String,
    email: String,
    phone: String,
    contact: String,
    show_bio: Option<String>,
    show_message: Option<String>,
    show_email: Option<String>,
    show_phone: Option<String>,
    show_contact: Option<String>,
    show_feed: Option<String>,
    show_events: Option<String>,
    show_games: Option<String>,
    show_drops: Option<String>,
}

fn field(text: String, choice: Option<String>) -> Field {
    Field {
        text: text.replace("\r\n", "\n"),
        publish: choice.as_deref() == Some("on"),
    }
}

async fn save(
    State(state): State<Sessions>,
    Extension(origin): Extension<RequestOrigin>,
    headers: HeaderMap,
    payload: Result<Form<Change>, FormRejection>,
) -> Result<Response, StatusCode> {
    check_origin(&headers, &origin)?;
    let session = token(&headers)?;
    let Form(change) = payload.map_err(|error| error.status())?;
    let mut value = Preferences {
        public: change.public.as_deref() == Some("on"),
        bio: field(change.bio, change.show_bio),
        message: field(change.message, change.show_message),
        email: field(change.email, change.show_email),
        phone: field(change.phone, change.show_phone),
        contact: field(change.contact, change.show_contact),
        components: Selection {
            feed: change.show_feed.as_deref() == Some("on"),
            events: change.show_events.as_deref() == Some("on"),
            games: change.show_games.as_deref() == Some("on"),
            drops: change.show_drops.as_deref() == Some("on"),
        },
    };
    let installed = state.profile_providers.installed();
    let status = state
        .write(move |auth, database| {
            database.write(Class::Control, 64 * 1024, |tx| {
                let actor = auth.authorize_mutation(tx, &session, &change.csrf, &origin.0)?;
                let account = auth.mutation_account(tx, &actor)?;
                let current = profiles::editor(tx, account.id)
                    .map_err(|_| bbsbox_identity::Error::InvalidConfiguration)?
                    .preferences
                    .components;
                if !installed.feed {
                    value.components.feed = current.feed;
                }
                if !installed.events {
                    value.components.events = current.events;
                }
                if !installed.games {
                    value.components.games = current.games;
                }
                if !installed.drops {
                    value.components.drops = current.drops;
                }
                Ok(
                    match profiles::save(tx, account.id, change.revision, &value) {
                        Ok(()) => Ok(account.username),
                        Err(Error::Conflict) => Err(StatusCode::CONFLICT),
                        Err(Error::InvalidField) => Err(StatusCode::UNPROCESSABLE_ENTITY),
                        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
                    },
                )
            })
        })
        .await?;
    Ok(match status {
        Ok(username) => Redirect::to(&format!("/directory/{username}/")).into_response(),
        Err(StatusCode::CONFLICT) => page(
            &state,
            StatusCode::CONFLICT,
            "Profile changed",
            markup! { p { a href="/account/profile/" { "Review the current profile" } } },
        ),
        Err(StatusCode::UNPROCESSABLE_ENTITY) => page(
            &state,
            StatusCode::UNPROCESSABLE_ENTITY,
            "Check the field lengths",
            markup! { p { "Go back to revise your entries." } },
        ),
        Err(status) => status.into_response(),
    })
}
