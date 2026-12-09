// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deepwell, the bundled first-party door game. This file owns storage, commands and Passports;
//! `deepwell.rs` owns the rules.
use bbsbox_game_host::{
    Manifest, ipc,
    protocol::{Action, Operation, Reason, Reply, Request, ResultBody, State, VERSION},
    sessions::PlayerId,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use std::{
    error::Error,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

mod checkpoint;
mod deepwell;
mod passport;

use deepwell::{Character, Rng, World};

/// Schema 1 was the three-chamber demo. Opening it for play replaces it with schema 2.
const SCHEMA: i64 = 2;
const DEMO_SCHEMA: i64 = 1;
const APPLICATION: i64 = 0x4242474d;
const MANIFEST: &[u8] = include_bytes!("../manifest.json");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Development,
    Gameplay,
    Checkpoint,
}

fn main() {
    if run().is_err() {
        eprintln!("The local demo worker could not continue.");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let mode = arguments.next().ok_or("missing worker mode")?;
    let state = PathBuf::from(arguments.next().ok_or("missing worker state path")?);
    if !state.is_absolute() || arguments.next().is_some() {
        return Err("invalid worker state path".into());
    }
    if mode == "--verify-state" {
        return verify_state(&state);
    }
    let access = match mode.to_str() {
        Some("--state") => Access::Development,
        Some("--checkpoint-state") => Access::Checkpoint,
        #[cfg(target_os = "linux")]
        Some("--socket-state") => {
            let peer = rustix::net::sockopt::socket_peercred(io::stdin())?;
            if peer.uid.is_root() {
                Access::Checkpoint
            } else {
                Access::Gameplay
            }
        }
        _ => return Err("expected a worker state path".into()),
    };
    let mut lock_name = state.as_os_str().to_owned();
    lock_name.push(".lock");
    let worker_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_name)?;
    worker_lock.try_lock()?;
    let manifest = Manifest::parse(MANIFEST).map_err(|_| "invalid embedded manifest")?;
    let mut db = open(&state, access == Access::Checkpoint)?;
    let mut checkpoint =
        checkpoint::Manager::new(state.parent().ok_or("missing game state directory")?);
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    while let Some(request) = ipc::receive::<Request>(&mut input)? {
        let result = if request.version != VERSION || request.id == [0; 16] {
            refused(Reason::Unsupported)
        } else {
            match request.operation {
                Operation::Pause { .. }
                | Operation::Checkpoint { .. }
                | Operation::Resume { .. }
                    if access == Access::Gameplay =>
                {
                    refused(Reason::Unsupported)
                }
                Operation::Pause { fence } => checkpoint.pause(fence),
                Operation::Checkpoint { fence } => checkpoint.capture(&db, &manifest, fence),
                Operation::Resume { fence } => checkpoint.resume(fence),
                Operation::Join { .. }
                | Operation::Act { .. }
                | Operation::ExportCharacter { .. }
                | Operation::AcceptImport { .. }
                    if access == Access::Checkpoint || checkpoint.paused() =>
                {
                    refused(Reason::Paused)
                }
                operation => dispatch(&mut db, &manifest, operation)
                    .unwrap_or_else(|_| refused(Reason::Unavailable)),
            }
        };
        ipc::send(
            &mut output,
            &Reply {
                version: VERSION,
                id: request.id,
                result,
            },
        )?;
    }
    Ok(())
}

fn verify_state(path: &Path) -> Result<(), Box<dyn Error>> {
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Err("game restore requires a regular checkpoint database".into());
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.pragma_update(None, "trusted_schema", "OFF")?;
    let app: i64 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let schema: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let journal: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    let health: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if app != APPLICATION || schema != SCHEMA || journal != "delete" || health != "ok" {
        return Err("game checkpoint failed state validation".into());
    }
    let valid: bool = db.query_row(
        "SELECT (SELECT count(*) FROM world)=1
            AND NOT EXISTS(SELECT 1 FROM pragma_foreign_key_check)
            AND NOT EXISTS(SELECT 1 FROM world WHERE season<1 OR bell_hp NOT BETWEEN 0 AND bell_max OR record NOT BETWEEN 0 AND 10)
            AND NOT EXISTS(SELECT 1 FROM characters WHERE level NOT BETWEEN 1 AND 12 OR hp NOT BETWEEN 0 AND max_hp
                OR weapon NOT BETWEEN 0 AND 5 OR armor NOT BETWEEN 0 AND 5 OR potions NOT BETWEEN 0 AND 5
                OR depth NOT BETWEEN 0 AND 10 OR deepest NOT BETWEEN 0 AND 10 OR oil NOT BETWEEN 0 AND ?1
                OR gold NOT BETWEEN 0 AND ?2)",
        params![deepwell::OIL_PER_DAY, deepwell::MAX_GOLD],
        |row| row.get(0),
    )?;
    if !valid {
        return Err("game checkpoint failed state validation".into());
    }
    Ok(())
}

fn create(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE world(id INTEGER PRIMARY KEY CHECK(id=1), salt BLOB NOT NULL CHECK(length(salt)=32),
            deeds INTEGER NOT NULL, season INTEGER NOT NULL, bell_hp INTEGER NOT NULL, bell_max INTEGER NOT NULL,
            record INTEGER NOT NULL) STRICT;
         CREATE TABLE characters(player BLOB PRIMARY KEY CHECK(length(player)=16),
            character BLOB NOT NULL UNIQUE CHECK(length(character)=16), name TEXT NOT NULL UNIQUE COLLATE NOCASE,
            level INTEGER NOT NULL, xp INTEGER NOT NULL, hp INTEGER NOT NULL, max_hp INTEGER NOT NULL,
            gold INTEGER NOT NULL, weapon INTEGER NOT NULL, armor INTEGER NOT NULL, potions INTEGER NOT NULL,
            oil INTEGER NOT NULL, day INTEGER NOT NULL, depth INTEGER NOT NULL, deepest INTEGER NOT NULL,
            kills INTEGER NOT NULL, bells INTEGER NOT NULL, foe INTEGER, foe_hp INTEGER, log TEXT NOT NULL,
            origins TEXT NOT NULL, last_export BLOB) STRICT;
         CREATE TABLE news(seq INTEGER PRIMARY KEY, day INTEGER NOT NULL, text TEXT NOT NULL) STRICT;
         CREATE TABLE bell_damage(season INTEGER NOT NULL, player BLOB NOT NULL REFERENCES characters(player),
            damage INTEGER NOT NULL, PRIMARY KEY(season, player)) STRICT;
         CREATE TABLE receipts(player BLOB NOT NULL REFERENCES characters(player), id BLOB NOT NULL CHECK(length(id)=16),
            action TEXT NOT NULL, result TEXT NOT NULL, PRIMARY KEY(player,id)) STRICT;
         CREATE TABLE exports(export BLOB PRIMARY KEY CHECK(length(export)=16),
            player BLOB NOT NULL REFERENCES characters(player), snapshot TEXT NOT NULL) STRICT;
         CREATE TABLE imports(export BLOB PRIMARY KEY CHECK(length(export)=16),
            player BLOB NOT NULL REFERENCES characters(player)) STRICT;",
    )?;
    tx.execute(
        "INSERT INTO world VALUES(1,?1,0,1,?2,?2,0)",
        params![random::<32>().as_slice(), deepwell::bell_max_for(1)],
    )?;
    tx.pragma_update(None, "application_id", APPLICATION)?;
    tx.pragma_update(None, "user_version", SCHEMA)
}

fn random<const N: usize>() -> [u8; N] {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn open(path: &Path, checkpoint_only: bool) -> rusqlite::Result<Connection> {
    let mut db = if checkpoint_only {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?
    } else {
        Connection::open(path)?
    };
    db.busy_timeout(Duration::from_secs(2))?;
    let app: i64 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let schema: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !checkpoint_only && app == 0 && schema == 0 {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
            row.get::<_, bool>(0)
        })? {
            return Err(rusqlite::Error::InvalidQuery);
        }
        create(&tx)?;
        tx.commit()?;
    } else if !checkpoint_only && app == APPLICATION && schema == DEMO_SCHEMA {
        // The three-chamber demo kept no characters worth carrying forward.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch("DROP TABLE receipts; DROP TABLE players; DROP TABLE dungeon;")?;
        create(&tx)?;
        tx.commit()?;
    } else if app != APPLICATION || schema != SCHEMA {
        return Err(rusqlite::Error::InvalidQuery);
    }
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "FULL")?;
    db.pragma_update(None, "foreign_keys", "ON")?;
    Ok(db)
}

fn refused(reason: Reason) -> ResultBody {
    ResultBody::Refused {
        reason,
        detail: None,
    }
}

fn explained(reason: Reason, detail: impl Into<String>) -> ResultBody {
    let mut detail: String = detail.into();
    if detail.len() > bbsbox_game_host::protocol::MAX_TEXT {
        let mut end = bbsbox_game_host::protocol::MAX_TEXT;
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        detail.truncate(end);
    }
    ResultBody::Refused {
        reason,
        detail: Some(detail),
    }
}

fn today() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64 / 86_400)
        .unwrap_or(0)
}

const CHARACTER: &str = "name,level,xp,hp,max_hp,gold,weapon,armor,potions,oil,day,depth,deepest,kills,bells,foe,foe_hp";

fn load(db: &Connection, player: PlayerId) -> rusqlite::Result<Option<Character>> {
    db.query_row(
        &format!("SELECT {CHARACTER} FROM characters WHERE player=?1"),
        [player.bytes().as_slice()],
        |row| {
            let foe: Option<i64> = row.get(15)?;
            let foe_hp: Option<i64> = row.get(16)?;
            Ok(Character {
                name: row.get(0)?,
                level: row.get(1)?,
                xp: row.get(2)?,
                hp: row.get(3)?,
                max_hp: row.get(4)?,
                gold: row.get(5)?,
                weapon: row.get(6)?,
                armor: row.get(7)?,
                potions: row.get(8)?,
                oil: row.get(9)?,
                day: row.get(10)?,
                depth: row.get(11)?,
                deepest: row.get(12)?,
                kills: row.get(13)?,
                bells: row.get(14)?,
                foe: foe.zip(foe_hp),
            })
        },
    )
    .optional()
}

fn store(
    tx: &Transaction<'_>,
    player: PlayerId,
    c: &Character,
    log: &[String],
) -> rusqlite::Result<()> {
    let log = serde_json::to_string(log).map_err(|_| rusqlite::Error::InvalidQuery)?;
    tx.execute(
        "UPDATE characters SET name=?2,level=?3,xp=?4,hp=?5,max_hp=?6,gold=?7,weapon=?8,armor=?9,potions=?10,
            oil=?11,day=?12,depth=?13,deepest=?14,kills=?15,bells=?16,foe=?17,foe_hp=?18,log=?19 WHERE player=?1",
        params![
            player.bytes().as_slice(),
            c.name,
            c.level,
            c.xp,
            c.hp,
            c.max_hp,
            c.gold,
            c.weapon,
            c.armor,
            c.potions,
            c.oil,
            c.day,
            c.depth,
            c.deepest,
            c.kills,
            c.bells,
            c.foe.map(|f| f.0),
            c.foe.map(|f| f.1),
            log
        ],
    )?;
    Ok(())
}

fn load_world(db: &Connection) -> rusqlite::Result<(World, Vec<u8>, i64)> {
    db.query_row(
        "SELECT season,bell_hp,bell_max,record,salt,deeds FROM world",
        [],
        |row| {
            Ok((
                World {
                    season: row.get(0)?,
                    bell_hp: row.get(1)?,
                    bell_max: row.get(2)?,
                    record: row.get(3)?,
                },
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )
}

fn store_world(tx: &Transaction<'_>, world: &World, deeds: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE world SET season=?1,bell_hp=?2,bell_max=?3,record=?4,deeds=?5",
        params![
            world.season,
            world.bell_hp,
            world.bell_max,
            world.record,
            deeds
        ],
    )?;
    Ok(())
}

fn announce(tx: &Transaction<'_>, news: &[String]) -> rusqlite::Result<()> {
    for line in news {
        tx.execute(
            "INSERT INTO news(day,text) VALUES(?1,?2)",
            params![today(), line],
        )?;
    }
    tx.execute(
        "DELETE FROM news WHERE seq <= (SELECT max(seq) FROM news) - 60",
        [],
    )?;
    Ok(())
}

/// Build the page state for one player. The lantern shows today's oil even before the first move.
fn view(db: &Connection, player: PlayerId) -> rusqlite::Result<Option<State>> {
    let Some(mut c) = load(db, player)? else {
        return Ok(None);
    };
    c.dawn(today());
    let (world, _, _) = load_world(db)?;
    let (log, origins): (String, String) = db.query_row(
        "SELECT log,origins FROM characters WHERE player=?1",
        [player.bytes().as_slice()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let log: serde_json::Value = serde_json::from_str(&log).unwrap_or_default();
    let origins: serde_json::Value = serde_json::from_str(&origins).unwrap_or_default();
    let foe = c.foe.map(|(foe, hp)| {
        if foe == deepwell::BELL {
            serde_json::json!({"name": deepwell::foe_name(foe, c.depth), "hp": world.bell_hp, "max_hp": world.bell_max, "bell": true})
        } else {
            serde_json::json!({"name": deepwell::foe_name(foe, c.depth), "hp": hp, "max_hp": deepwell::foe_max_hp(foe, c.depth), "bell": false})
        }
    });
    let news: Vec<serde_json::Value> = db
        .prepare("SELECT day,text FROM news ORDER BY seq DESC LIMIT 8")?
        .query_map([], |row| {
            Ok(serde_json::json!({"day": row.get::<_, i64>(0)?, "text": row.get::<_, String>(1)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let board: Vec<serde_json::Value> = db
        .prepare(
            "SELECT name,level,deepest,bells,kills,player=?1 FROM characters
             ORDER BY level DESC, xp DESC, deepest DESC, name LIMIT 10",
        )?
        .query_map([player.bytes().as_slice()], |row| {
            Ok(serde_json::json!({
                "name": row.get::<_, String>(0)?, "level": row.get::<_, i64>(1)?,
                "deepest": row.get::<_, i64>(2)?, "bells": row.get::<_, i64>(3)?,
                "kills": row.get::<_, i64>(4)?, "you": row.get::<_, bool>(5)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let next = |table: &[(&str, i64)], tier: i64| {
        table
            .get(tier as usize + 1)
            .map(|(name, price)| serde_json::json!({"name": name, "price": price}))
    };
    let delvers: i64 = db.query_row("SELECT count(*) FROM characters", [], |row| row.get(0))?;
    let state = serde_json::json!({
        "summary": c.summary(),
        "you": {
            "name": c.name, "level": c.level, "xp": c.xp,
            "xp_next": if c.level >= deepwell::MAX_LEVEL { serde_json::Value::Null } else { deepwell::xp_to_next(c.level).into() },
            "hp": c.hp, "max_hp": c.max_hp, "gold": c.gold,
            "weapon": deepwell::WEAPONS[c.weapon as usize].0, "armor": deepwell::ARMOR[c.armor as usize].0,
            "potions": c.potions, "oil": c.oil, "depth": c.depth, "deepest": c.deepest,
            "kills": c.kills, "bells": c.bells, "place": c.place(), "foe": foe, "origins": origins,
        },
        "log": log,
        "news": news,
        "board": board,
        "delvers": delvers,
        "bell": {"season": world.season, "hp": world.bell_hp, "max_hp": world.bell_max},
        "shop": {
            "weapon": next(&deepwell::WEAPONS, c.weapon), "armor": next(&deepwell::ARMOR, c.armor),
            "potion": deepwell::POTION_PRICE, "inn": deepwell::inn_price(c.level),
        },
        "limits": {"oil": deepwell::OIL_PER_DAY, "depth": deepwell::MAX_DEPTH, "potions": deepwell::MAX_POTIONS},
        "resets_at": (today() + 1) * 86_400,
    });
    match state {
        serde_json::Value::Object(map) => Ok(Some(map)),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn state(db: &Connection, player: PlayerId) -> rusqlite::Result<ResultBody> {
    Ok(match view(db, player)? {
        Some(state) => ResultBody::State { state },
        None => refused(Reason::NotJoined),
    })
}

fn join(tx: &Transaction<'_>, player: PlayerId) -> rusqlite::Result<()> {
    if load(tx, player)?.is_some() {
        return Ok(());
    }
    let tag = hex::encode(player.bytes());
    for width in [4, 6, 8, 10] {
        let name = format!("Delver {}", &tag[..width]);
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM characters WHERE name=?1)",
            [&name],
            |row| row.get(0),
        )?;
        if taken {
            continue;
        }
        let character = Character::new(name.clone(), today());
        tx.execute(
            "INSERT INTO characters(player,character,name,level,xp,hp,max_hp,gold,weapon,armor,potions,oil,day,
                depth,deepest,kills,bells,log,origins) VALUES(?1,?2,?3,1,0,0,0,0,0,0,0,0,0,0,0,0,0,'[]','[]')",
            params![player.bytes().as_slice(), random::<16>().as_slice(), name],
        )?;
        let welcome = vec![
            "You arrive in the lamplit town around the Deepwell.".to_owned(),
            "Pick a name, visit the shop, then descend. Your lantern holds a day's oil.".to_owned(),
        ];
        store(tx, player, &character, &welcome)?;
        return announce(tx, &[format!("A new delver arrived in town: {name}.")]);
    }
    Err(rusqlite::Error::InvalidQuery)
}

fn dispatch(
    db: &mut Connection,
    manifest: &Manifest,
    operation: Operation,
) -> rusqlite::Result<ResultBody> {
    match operation {
        Operation::Describe => Ok(ResultBody::Hello {
            manifest: manifest.clone(),
        }),
        Operation::Read { player } => state(db, player),
        Operation::Join { player } => {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            join(&tx, player)?;
            let result = state(&tx, player)?;
            tx.commit()?;
            Ok(result)
        }
        Operation::Act {
            player,
            command,
            action,
        } => {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let result = act(&tx, player, command, action)?;
            tx.commit()?;
            Ok(result)
        }
        Operation::ExportCharacter { player, export } => {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let result = passport::export(&tx, player, export)?;
            tx.commit()?;
            Ok(result)
        }
        Operation::InspectImport { snapshot } => Ok(passport::inspect(&snapshot)),
        Operation::AcceptImport {
            player,
            export,
            origin,
            snapshot,
        } => {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let result = passport::accept(&tx, player, export, &origin, &snapshot)?;
            tx.commit()?;
            Ok(result)
        }
        Operation::Pause { .. } | Operation::Checkpoint { .. } | Operation::Resume { .. } => {
            Ok(refused(Reason::Unsupported))
        }
    }
}

fn act(
    tx: &Transaction<'_>,
    player: PlayerId,
    command: [u8; 16],
    action: Action,
) -> rusqlite::Result<ResultBody> {
    if command == [0; 16] || !action.valid() {
        return Ok(refused(Reason::InvalidMove));
    }
    let Some(mut character) = load(tx, player)? else {
        return Ok(refused(Reason::NotJoined));
    };
    let receipt: Option<(String, String)> = tx
        .query_row(
            "SELECT action,result FROM receipts WHERE player=?1 AND id=?2",
            params![player.bytes().as_slice(), command.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((previous, state)) = receipt {
        if previous != action.key() {
            return Ok(refused(Reason::ChangedRetry));
        }
        let state = serde_json::from_str(&state).map_err(|_| rusqlite::Error::InvalidQuery)?;
        return Ok(ResultBody::State { state });
    }
    let (mut world, salt, deeds) = load_world(tx)?;
    let mut rng = Rng::seeded(&[&salt, player.bytes(), &command, &deeds.to_be_bytes()]);
    character.dawn(today());
    let season = world.season;
    let outcome = match character.act(&mut world, &action.verb, action.arg.as_deref(), &mut rng) {
        Ok(outcome) => outcome,
        Err(detail) => return Ok(explained(Reason::InvalidMove, detail)),
    };
    if action.verb == "name" {
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM characters WHERE name=?1 AND player<>?2)",
            params![character.name, player.bytes().as_slice()],
            |row| row.get(0),
        )?;
        if taken {
            return Ok(explained(
                Reason::InvalidMove,
                "Someone in town already goes by that name.",
            ));
        }
    }
    store(tx, player, &character, &outcome.log)?;
    store_world(tx, &world, deeds + 1)?;
    if outcome.bell_damage > 0 {
        tx.execute(
            "INSERT INTO bell_damage VALUES(?1,?2,?3)
             ON CONFLICT(season,player) DO UPDATE SET damage=damage+excluded.damage",
            params![season, player.bytes().as_slice(), outcome.bell_damage],
        )?;
    }
    if outcome.bell_broken {
        tx.execute(
            "UPDATE characters SET bells=min(bells+1,?2)
             WHERE player IN (SELECT player FROM bell_damage WHERE season=?1)",
            params![season, deepwell::MAX_COUNT],
        )?;
    }
    announce(tx, &outcome.news)?;
    let state = view(tx, player)?.ok_or(rusqlite::Error::InvalidQuery)?;
    let encoded = serde_json::to_string(&state).map_err(|_| rusqlite::Error::InvalidQuery)?;
    tx.execute(
        "INSERT INTO receipts VALUES(?1,?2,?3,?4)",
        params![
            player.bytes().as_slice(),
            command.as_slice(),
            action.key(),
            encoded
        ],
    )?;
    Ok(ResultBody::State { state })
}
