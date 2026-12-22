// SPDX-License-Identifier: AGPL-3.0-or-later
//! Versioned request and response types between the core and a first-party game worker.
//!
//! The core does not know any game's rules. It relays a bounded verb and optional argument,
//! and returns the game's own JSON state to the game's sandboxed page.
use super::{Manifest, sessions::PlayerId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const VERSION: u32 = 2;
/// Largest verb a game command may carry, such as `explore` or `buy`.
pub const MAX_VERB: usize = 24;
/// Largest free-form argument, such as a character name or an item key.
pub const MAX_ARGUMENT: usize = 64;
/// Largest text a game may offer for a profile summary or a refusal detail.
pub const MAX_TEXT: usize = 120;

/// Game-owned state. The core passes it through and reads only a bounded `summary` string.
pub type State = serde_json::Map<String, serde_json::Value>;

/// A game command: a lowercase verb and an optional short argument.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub verb: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arg: Option<String>,
}

impl Action {
    pub fn new(verb: &str, arg: Option<&str>) -> Self {
        Self {
            verb: verb.into(),
            arg: arg.map(Into::into),
        }
    }

    /// Verbs are `[a-z-]{1,24}`. Arguments are at most 64 bytes of printable text.
    pub fn valid(&self) -> bool {
        (1..=MAX_VERB).contains(&self.verb.len())
            && self
                .verb
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-')
            && self.arg.as_ref().is_none_or(|arg| {
                !arg.is_empty() && arg.len() <= MAX_ARGUMENT && !arg.chars().any(char::is_control)
            })
    }

    /// A stable key for idempotent retry comparison.
    pub fn key(&self) -> String {
        match &self.arg {
            Some(arg) => format!("{}:{arg}", self.verb),
            None => self.verb.clone(),
        }
    }
}

/// A short game summary for the player's profile, if the game offers one.
pub fn summary(state: &State) -> Option<&str> {
    state
        .get("summary")
        .and_then(|value| value.as_str())
        .filter(|text| !text.is_empty() && text.len() <= MAX_TEXT)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Operation {
    Describe,
    Join {
        player: PlayerId,
    },
    Read {
        player: PlayerId,
    },
    Act {
        player: PlayerId,
        command: [u8; 16],
        action: Action,
    },
    /// Game Passport: the game issues a portable snapshot of the player's character.
    ExportCharacter {
        player: PlayerId,
        export: [u8; 16],
    },
    /// Game Passport: validate a snapshot against the game's adapter schema without changing state.
    InspectImport {
        snapshot: String,
    },
    /// Game Passport: accept a snapshot as a new copy branch for the player. Idempotent by `export`.
    AcceptImport {
        player: PlayerId,
        export: [u8; 16],
        origin: String,
        snapshot: String,
    },
    Pause {
        fence: [u8; 16],
    },
    Checkpoint {
        fence: [u8; 16],
    },
    Resume {
        fence: [u8; 16],
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub id: [u8; 16],
    pub operation: Operation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    Unsupported,
    Full,
    NotJoined,
    Waiting,
    OutOfTurn,
    InvalidMove,
    Finished,
    ChangedRetry,
    Unavailable,
    Paused,
    /// The game declined a Passport snapshot: wrong schema, out of range, or already in use.
    Incompatible,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ResultBody {
    Hello {
        manifest: Manifest,
    },
    State {
        state: State,
    },
    Refused {
        reason: Reason,
        /// Optional game-written explanation, at most `MAX_TEXT` bytes, shown as plain text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// A game-issued Passport snapshot as exact JSON text, with its schema and character.
    Exported {
        passport_schema: u32,
        character: String,
        predecessor: Option<String>,
        snapshot: String,
    },
    /// What an import would create, without changing state.
    Inspected {
        passport_schema: u32,
        character: String,
        summary: String,
    },
    Paused {
        fence: [u8; 16],
    },
    Checkpoint {
        fence: [u8; 16],
        checkpoint_id: String,
        state_schema: u32,
        worker_version: String,
        directory: PathBuf,
    },
    Resumed {
        fence: [u8; 16],
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub version: u32,
    pub id: [u8; 16],
    pub result: ResultBody,
}
