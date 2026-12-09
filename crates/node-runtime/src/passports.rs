// SPDX-License-Identifier: AGPL-3.0-or-later
//! Operator (GM) commands for Game Passports: inspect a passport file and accept it for a local
//! account. Run them while the node is stopped; they use the bundled worker directly.
//!
//! Acceptance is the operator's decision. A passport proves which node issued a snapshot, not
//! that the person in front of you owns it, so check with the player before importing.
use crate::{Config, Result, games};
use bbsbox_game_host::{
    passport::{self, Passport},
    protocol::{Operation, ResultBody},
    sessions::PlayerId,
};
use bbsbox_identity::node::NodeSigner;
use std::{ffi::OsString, path::Path};

pub const USAGE: &str = "Usage: bbsbox-node <command> --config <node.json> [arguments]
  game-passport-inspect <passport-file>              check a Game Passport without changing anything
  game-passport-import <passport-file> <username>    accept it as a new copy of the character for that account
Stop the node before running these commands.";

pub fn is_command(name: &str) -> bool {
    name.starts_with("game-passport-")
}

fn refused(problem: impl std::fmt::Display) -> Box<dyn std::error::Error + Send + Sync> {
    problem.to_string().into()
}

pub fn command(arguments: &[OsString]) -> Result<serde_json::Value> {
    let args: Vec<String> = arguments
        .iter()
        .map(|a| {
            a.to_str()
                .map(str::to_owned)
                .ok_or("Arguments must be UTF-8")
        })
        .collect::<std::result::Result<_, _>>()?;
    let import = match (args.first().map(String::as_str), args.len()) {
        (Some("game-passport-inspect"), 4) => false,
        (Some("game-passport-import"), 5) => true,
        _ => return Err(USAGE.into()),
    };
    if args[1] != "--config" {
        return Err(USAGE.into());
    }
    let config_path = Path::new(&args[2]);
    let config = Config::read(config_path)?;
    if config.game_origin.is_none() {
        return Err("This node has no game origin configured.".into());
    }
    if games::is_appliance_layout(
        config_path.parent().unwrap_or(Path::new("")),
        &config.database,
    ) {
        return Err("Passport import on the appliance layout is not available yet.".into());
    }
    let bytes = std::fs::read(&args[3])?;
    if bytes.len() > passport::MAX_ENVELOPE {
        return Err(refused(passport::Error::Malformed));
    }
    let manifest = games::bundled_manifest()?;
    let passport = passport::verify(&bytes, &manifest).map_err(refused)?;
    let node = NodeSigner::inspect_existing(&config.database)?;
    let from_here = passport.issuer()? == node;
    let (_, mut worker) = games::bundled_worker(&config.database, &manifest, true)
        .map_err(|_| "The game worker could not start. Stop the node first, then try again.")?;
    let summary = match worker.call(Operation::InspectImport {
        snapshot: passport.snapshot.clone(),
    })? {
        ResultBody::Inspected { summary, .. } => summary,
        ResultBody::Refused { detail, .. } => {
            return Err(detail
                .unwrap_or_else(|| "The game refused this passport.".into())
                .into());
        }
        _ => return Err("The game worker gave an unexpected answer.".into()),
    };
    if !import {
        return Ok(describe(&passport, &summary, from_here));
    }
    if from_here {
        return Err(
            "This passport was issued by this node. Passports carry characters between nodes."
                .into(),
        );
    }
    let account = {
        let reader = bbsbox_storage::open_reader(&config.database)?;
        bbsbox_identity::account_by_username(&reader, &args[4])?
    };
    if !account.active {
        return Err("That account is not active.".into());
    }
    let player = PlayerId::for_account(node, &manifest, account.id);
    match worker.call(Operation::AcceptImport {
        player,
        export: passport.export_id()?,
        origin: passport.issuer.clone(),
        snapshot: passport.snapshot.clone(),
    })? {
        ResultBody::State { .. } => (),
        ResultBody::Refused { detail, .. } => {
            return Err(detail
                .unwrap_or_else(|| "The game refused this passport.".into())
                .into());
        }
        _ => return Err("The game worker gave an unexpected answer.".into()),
    }
    let mut result = describe(&passport, &summary, false);
    result["format"] = "bbsbox.game-passport-import/v1".into();
    result["state"] = "accepted".into();
    result["username"] = account.username.into();
    Ok(result)
}

fn describe(passport: &Passport, summary: &str, from_here: bool) -> serde_json::Value {
    serde_json::json!({
        "format": "bbsbox.game-passport-inspect/v1",
        "game_id": passport.game_id,
        "passport_schema": passport.passport_schema,
        "character": summary,
        "issuer": passport.issuer,
        "issued_by_this_node": from_here,
        "issued_at_ms": passport.issued_at,
        "export": passport.export,
        "predecessor": passport.predecessor,
        "semantics": passport.semantics,
        "signature": "valid",
    })
}
