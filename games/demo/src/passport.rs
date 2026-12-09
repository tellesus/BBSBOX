// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deepwell's Game Passport adapter, passport schema 1.
//!
//! The game issues a snapshot of a delver; the core signs it for the issuing node. A destination
//! node validates the snapshot here and, when its operator accepts it, starts a new copy branch.
//! The origin keeps its own playable delver: nothing is moved or locked.
use super::{
    deepwell::{self, Character, MAX_COUNT, MAX_GOLD, MAX_LEVEL, MAX_POTIONS},
    explained, load, random, refused, state, store, today,
};
use bbsbox_game_host::{
    protocol::{Reason, ResultBody},
    sessions::PlayerId,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

pub const SCHEMA: u32 = 1;
const GAME: &str = "deepwell";
const MAX_SNAPSHOT: usize = 4096;
const MAX_ORIGINS: usize = 8;
/// Destination policy: an arriving delver keeps gear and experience but only this much gold.
pub const GOLD_ALLOWANCE: i64 = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub passport_schema: u32,
    pub game: String,
    pub character: String,
    pub export: String,
    pub predecessor: Option<String>,
    pub name: String,
    pub level: i64,
    pub xp: i64,
    pub max_hp: i64,
    pub gold: i64,
    pub weapon: i64,
    pub armor: i64,
    pub potions: i64,
    pub deepest: i64,
    pub kills: i64,
    pub bells: i64,
    /// Where this branch has lived before, oldest first, as `node:character`.
    pub origins: Vec<String>,
}

fn hex_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn origin_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 160
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
}

/// Check a snapshot against this adapter. Errors are short plain sentences for the operator.
pub fn validate(text: &str) -> Result<Snapshot, &'static str> {
    if text.len() > MAX_SNAPSHOT {
        return Err("The passport is larger than Deepwell allows.");
    }
    let snapshot: Snapshot = serde_json::from_str(text)
        .map_err(|_| "The passport is not a Deepwell schema 1 snapshot.")?;
    if snapshot.passport_schema != SCHEMA || snapshot.game != GAME {
        return Err("The passport is for another game or an unsupported version.");
    }
    let s = &snapshot;
    let in_range = hex_id(&s.character)
        && hex_id(&s.export)
        && s.predecessor.as_deref().is_none_or(hex_id)
        && deepwell::valid_name(&s.name)
        && (1..=MAX_LEVEL).contains(&s.level)
        && (0..deepwell::xp_to_next(s.level).max(1)).contains(&s.xp)
        && s.max_hp == deepwell::max_hp_for(s.level)
        && (0..=MAX_GOLD).contains(&s.gold)
        && (0..deepwell::WEAPONS.len() as i64).contains(&s.weapon)
        && (0..deepwell::ARMOR.len() as i64).contains(&s.armor)
        && (0..=MAX_POTIONS).contains(&s.potions)
        && (0..=deepwell::MAX_DEPTH).contains(&s.deepest)
        && (0..=MAX_COUNT).contains(&s.kills)
        && (0..=MAX_COUNT).contains(&s.bells)
        && s.origins.len() <= MAX_ORIGINS
        && s.origins.iter().all(|o| origin_ok(o));
    if !in_range {
        return Err("The passport holds values Deepwell does not accept.");
    }
    Ok(snapshot)
}

fn describe(s: &Snapshot) -> String {
    format!(
        "{} · level {} · {} · {} · {} gold · depth {} · {} kills",
        s.name,
        s.level,
        deepwell::WEAPONS[s.weapon as usize].0,
        deepwell::ARMOR[s.armor as usize].0,
        s.gold,
        s.deepest,
        s.kills
    )
}

pub fn inspect(text: &str) -> ResultBody {
    match validate(text) {
        Ok(snapshot) => ResultBody::Inspected {
            passport_schema: SCHEMA,
            character: snapshot.character.clone(),
            summary: describe(&snapshot),
        },
        Err(detail) => explained(Reason::Incompatible, detail),
    }
}

pub fn export(
    tx: &Transaction<'_>,
    player: PlayerId,
    export: [u8; 16],
) -> rusqlite::Result<ResultBody> {
    if export == [0; 16] {
        return Ok(refused(Reason::InvalidMove));
    }
    let Some(mut c) = load(tx, player)? else {
        return Ok(refused(Reason::NotJoined));
    };
    let previous: Option<(Vec<u8>, String)> = tx
        .query_row(
            "SELECT player,snapshot FROM exports WHERE export=?1",
            [export.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((owner, snapshot)) = previous {
        if owner != player.bytes() {
            return Ok(refused(Reason::ChangedRetry));
        }
        let parsed = validate(&snapshot).map_err(|_| rusqlite::Error::InvalidQuery)?;
        return Ok(ResultBody::Exported {
            passport_schema: SCHEMA,
            character: parsed.character,
            predecessor: parsed.predecessor,
            snapshot,
        });
    }
    if c.place() != "town" {
        return Ok(explained(
            Reason::InvalidMove,
            "Return to town before writing a passport.",
        ));
    }
    c.dawn(today());
    let (character, last, origins): (Vec<u8>, Option<Vec<u8>>, String) = tx.query_row(
        "SELECT character,last_export,origins FROM characters WHERE player=?1",
        [player.bytes().as_slice()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let snapshot = Snapshot {
        passport_schema: SCHEMA,
        game: GAME.into(),
        character: hex::encode(character),
        export: hex::encode(export),
        predecessor: last.map(hex::encode),
        name: c.name.clone(),
        level: c.level,
        xp: c.xp,
        max_hp: c.max_hp,
        gold: c.gold,
        weapon: c.weapon,
        armor: c.armor,
        potions: c.potions,
        deepest: c.deepest,
        kills: c.kills,
        bells: c.bells,
        origins: serde_json::from_str(&origins).map_err(|_| rusqlite::Error::InvalidQuery)?,
    };
    let text = serde_json::to_string(&snapshot).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if validate(&text).is_err() {
        return Ok(refused(Reason::Unavailable));
    }
    tx.execute(
        "INSERT INTO exports VALUES(?1,?2,?3)",
        params![export.as_slice(), player.bytes().as_slice(), text],
    )?;
    tx.execute(
        "UPDATE characters SET last_export=?2 WHERE player=?1",
        params![player.bytes().as_slice(), export.as_slice()],
    )?;
    Ok(ResultBody::Exported {
        passport_schema: SCHEMA,
        character: snapshot.character,
        predecessor: snapshot.predecessor,
        snapshot: text,
    })
}

pub fn accept(
    tx: &Transaction<'_>,
    player: PlayerId,
    export: [u8; 16],
    origin: &str,
    text: &str,
) -> rusqlite::Result<ResultBody> {
    let snapshot = match validate(text) {
        Ok(snapshot) => snapshot,
        Err(detail) => return Ok(explained(Reason::Incompatible, detail)),
    };
    if !origin_ok(origin) || snapshot.export != hex::encode(export) {
        return Ok(explained(
            Reason::Incompatible,
            "The passport envelope and snapshot disagree.",
        ));
    }
    let claimed: Option<Vec<u8>> = tx
        .query_row(
            "SELECT player FROM imports WHERE export=?1",
            [export.as_slice()],
            |row| row.get(0),
        )
        .optional()?;
    match claimed {
        Some(owner) if owner == player.bytes() => return state(tx, player),
        Some(_) => {
            return Ok(explained(
                Reason::Incompatible,
                "Another account here already received this passport.",
            ));
        }
        None => (),
    }
    super::join(tx, player)?;
    let current = load(tx, player)?.ok_or(rusqlite::Error::InvalidQuery)?;
    if current.level > 1 || current.xp > 0 || current.kills > 0 || current.deepest > 0 {
        return Ok(explained(
            Reason::Incompatible,
            "This account already has a delver with progress here. Passports arrive on a fresh delver.",
        ));
    }
    let name_taken: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM characters WHERE name=?1 AND player<>?2)",
        params![snapshot.name, player.bytes().as_slice()],
        |row| row.get(0),
    )?;
    let mut arrived = Character::new(
        if name_taken {
            current.name.clone()
        } else {
            snapshot.name.clone()
        },
        today(),
    );
    arrived.level = snapshot.level;
    arrived.xp = snapshot.xp;
    arrived.max_hp = snapshot.max_hp;
    arrived.hp = snapshot.max_hp;
    arrived.gold = snapshot.gold.min(GOLD_ALLOWANCE);
    arrived.weapon = snapshot.weapon;
    arrived.armor = snapshot.armor;
    arrived.potions = snapshot.potions;
    arrived.deepest = snapshot.deepest;
    arrived.kills = snapshot.kills;
    arrived.bells = snapshot.bells;
    let mut origins = snapshot.origins.clone();
    origins.push(format!("{origin}:{}", snapshot.character));
    if origins.len() > MAX_ORIGINS {
        origins.drain(..origins.len() - MAX_ORIGINS);
    }
    let mut log = vec![format!(
        "You step off the courier's cart carrying a Game Passport. Welcome, {}.",
        arrived.name
    )];
    if snapshot.gold > GOLD_ALLOWANCE {
        log.push(format!(
            "Town customs let you keep {GOLD_ALLOWANCE} of your {} gold.",
            snapshot.gold
        ));
    }
    if name_taken {
        log.push(format!(
            "Someone here already goes by {}. Choose a new name.",
            snapshot.name
        ));
    }
    log.push("Your other self still delves back home. This is a new branch of your story.".into());
    store(tx, player, &arrived, &log)?;
    tx.execute(
        "UPDATE characters SET character=?2, origins=?3, last_export=NULL WHERE player=?1",
        params![
            player.bytes().as_slice(),
            random::<16>().as_slice(),
            serde_json::to_string(&origins).map_err(|_| rusqlite::Error::InvalidQuery)?
        ],
    )?;
    tx.execute(
        "INSERT INTO imports VALUES(?1,?2)",
        params![export.as_slice(), player.bytes().as_slice()],
    )?;
    super::announce(
        tx,
        &[format!(
            "{} arrived from another BBS with a Game Passport (level {}).",
            arrived.name, arrived.level
        )],
    )?;
    state(tx, player)
}
