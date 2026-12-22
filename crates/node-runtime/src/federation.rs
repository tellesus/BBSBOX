// SPDX-License-Identifier: AGPL-3.0-or-later
//! Operator commands for selected shared boards, pinned peers and file-based Pigeon lumps
//! (M15/M16 public slices). They run against a stopped node through the single writer; the
//! storage lock refuses them while the node is serving.
use crate::{Config, Result};
use bbsbox_discussions::shared::{self, SharedBoards, SharedChange};
use bbsbox_identity::node::NodeSigner;
use bbsbox_storage::{
    Database, Migration,
    disk::Class,
    writer::{Config as WriterConfig, Priority, Writer},
};
use bbsbox_sync::Feed;
use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const USAGE: &str = "Usage: bbsbox-node <command> --config <node.json> [arguments]
  sync-identity                                    this node's public key and fingerprint
  sync-peers                                       pinned peers and their subscriptions
  sync-peer-add <public-key-hex> <fingerprint> <label>
  sync-peer-enable <node-hex> | sync-peer-disable <node-hex>
  sync-subscribe <node-hex> <resource> | sync-unsubscribe <node-hex> <resource>
  shared-boards                                    selected shared boards on this node
  shared-board-create <sysop-username> <slug> <title>
  shared-board-post <username> <resource> <title> <text>   start a thread on a shared board
  shared-board-posts <resource>                    threads and replies on a shared board
  lump-export <node-hex> <output-file>             write a Pigeon lump for a peer
  lump-import <lump-file> <receipt-output-file>    import a lump and write its signed receipt
  lump-receipt-apply <receipt-file>                apply a receipt carried back by a courier";

pub fn is_command(name: &str) -> bool {
    name.starts_with("sync-") || name.starts_with("lump-") || name.starts_with("shared-board")
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn node_arg(text: &str) -> Result<[u8; 32]> {
    bbsbox_sync::parse_hex32(text).ok_or_else(|| "Node ids are 64 lowercase hex digits".into())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub fn command(arguments: &[OsString], registry: Vec<Migration>) -> Result<serde_json::Value> {
    let args: Vec<String> = arguments
        .iter()
        .map(|a| {
            a.to_str()
                .map(str::to_owned)
                .ok_or("Arguments must be UTF-8")
        })
        .collect::<std::result::Result<_, _>>()?;
    if args.len() < 3 || args[1] != "--config" {
        return Err(USAGE.into());
    }
    let command = args[0].clone();
    let rest = args[3..].to_vec();
    let arity = match command.as_str() {
        "sync-identity" | "sync-peers" | "shared-boards" => 0,
        "sync-peer-enable" | "sync-peer-disable" | "lump-receipt-apply" | "shared-board-posts" => 1,
        "sync-subscribe" | "sync-unsubscribe" | "lump-export" | "lump-import" => 2,
        "sync-peer-add" | "shared-board-create" => 3,
        "shared-board-post" => 4,
        _ => return Err(USAGE.into()),
    };
    if rest.len() != arity {
        return Err(USAGE.into());
    }
    let config = Config::read(Path::new(&args[2]))?;
    // Read inputs before taking the writer so a bad path fails fast.
    let input = match command.as_str() {
        "lump-import" | "lump-receipt-apply" => Some(std::fs::read(&rest[0])?),
        _ => None,
    };
    let output: Option<PathBuf> = match command.as_str() {
        "lump-export" | "lump-import" => Some(PathBuf::from(&rest[1])),
        _ => None,
    };
    let expected = NodeSigner::inspect_existing(&config.database)?;
    bbsbox_storage::verify_exact_registry(&config.database, &registry)?;
    let writer = Writer::start(&config.database, registry, WriterConfig::default())?;
    let result = writer
        .handle()
        .submit_service(Priority::Interactive, move |database: &mut Database| {
            let signer = NodeSigner::start_existing(database, expected)
                .map_err(|e| CommandError(e.to_string()))?;
            run(database, &signer, &command, &rest, input, output)
                .map_err(|e| CommandError(e.to_string()))
        })?
        .blocking_wait();
    let shutdown = writer.shutdown();
    let value = result.map_err(|e: CommandError| e.0)?;
    shutdown?;
    Ok(value)
}

struct CommandError(String);
impl From<bbsbox_storage::Error> for CommandError {
    fn from(value: bbsbox_storage::Error) -> Self {
        Self(value.to_string())
    }
}

fn run(
    database: &mut Database,
    signer: &NodeSigner,
    command: &str,
    rest: &[String],
    input: Option<Vec<u8>>,
    output: Option<PathBuf>,
) -> Result<serde_json::Value> {
    crate::peering::with_feeds(signer, |feeds| {
        run_with(database, signer, feeds, command, rest, input, output)
    })
}

fn run_with(
    database: &mut Database,
    signer: &NodeSigner,
    feeds: &[Feed<'_>],
    command: &str,
    rest: &[String],
    input: Option<Vec<u8>>,
    output: Option<PathBuf>,
) -> Result<serde_json::Value> {
    let boards = SharedBoards::new(signer);
    let time = now();
    let write =
        |database: &mut Database,
         work: &dyn Fn(&rusqlite::Transaction<'_>) -> bbsbox_sync::Result<serde_json::Value>|
         -> Result<serde_json::Value> {
            Ok(database.write(Class::Control, 64 * 1024, |tx| work(tx))?)
        };
    Ok(match command {
        "sync-identity" => serde_json::json!({
            "format": "bbsbox.node-identity/v1",
            "node": bbsbox_sync::hex(signer.id().bytes()),
            "public_key": bbsbox_sync::hex(&signer.public()),
            "fingerprint": bbsbox_sync::fingerprint(&signer.public())?,
        }),
        "sync-peers" => write(database, &|tx| {
            let mut out = vec![];
            for peer in bbsbox_sync::peers(tx)? {
                out.push(serde_json::json!({
                    "node": bbsbox_sync::hex(&peer.node),
                    "label": peer.label,
                    "enabled": peer.enabled,
                    "fingerprint": bbsbox_sync::fingerprint(&peer.public_key)?,
                    "subscriptions": bbsbox_sync::subscriptions(tx, &peer.node)?,
                    "last_contact": bbsbox_sync::last_contact(tx, &peer.node)?.map(|c| serde_json::json!({"via": c.via, "local_time": c.local_time, "outcome": c.outcome})),
                }));
            }
            Ok(serde_json::json!({"format": "bbsbox.sync-peers/v1", "peers": out}))
        })?,
        "sync-peer-add" => {
            let key = bbsbox_sync::parse_hex32(&rest[0])
                .ok_or("Public keys are 64 lowercase hex digits")?;
            write(database, &|tx| {
                let peer = bbsbox_sync::add_peer(tx, key, &rest[2], Some(&rest[1]), time)?;
                Ok(
                    serde_json::json!({"format": "bbsbox.sync-peer/v1", "node": bbsbox_sync::hex(&peer.node), "label": peer.label}),
                )
            })?
        }
        "sync-peer-enable" | "sync-peer-disable" => {
            let node = node_arg(&rest[0])?;
            let enabled = command == "sync-peer-enable";
            write(database, &|tx| {
                bbsbox_sync::set_enabled(tx, &node, enabled)?;
                Ok(
                    serde_json::json!({"format": "bbsbox.sync-peer/v1", "node": rest[0], "enabled": enabled}),
                )
            })?
        }
        "sync-subscribe" | "sync-unsubscribe" => {
            let node = node_arg(&rest[0])?;
            let subscribe = command == "sync-subscribe";
            write(database, &|tx| {
                if subscribe {
                    bbsbox_sync::subscribe(tx, feeds, &node, &rest[1])?;
                } else {
                    bbsbox_sync::unsubscribe(tx, &node, &rest[1])?;
                }
                Ok(
                    serde_json::json!({"format": "bbsbox.sync-subscription/v1", "node": rest[0], "resource": rest[1], "subscribed": subscribe}),
                )
            })?
        }
        "shared-boards" => {
            let boards = database
                .write(Class::Control, 64 * 1024, |tx| {
                    shared::boards(tx).map_err(|e| CommandError(format!("{e:?}")))
                })
                .map_err(|e: CommandError| e.0)?;
            serde_json::json!({
                "format": "bbsbox.shared-boards/v1",
                "boards": boards.into_iter().map(|b| serde_json::json!({"resource": b.resource, "title": b.title, "origin": bbsbox_sync::hex(&b.origin)})).collect::<Vec<_>>(),
            })
        }
        "shared-board-create" => {
            let (resource, _) = database
                .write(Class::Content, 256 * 1024, |tx| {
                    let account = bbsbox_identity::account_by_username(tx, &rest[0])
                        .map_err(|e| CommandError(format!("{e:?}")))?;
                    boards
                        .record(
                            tx,
                            signer,
                            &account,
                            None,
                            SharedChange::Board {
                                slug: &rest[1],
                                title: &rest[2],
                            },
                            time,
                        )
                        .map_err(|e| CommandError(format!("{e:?}")))
                })
                .map_err(|e: CommandError| e.0)?;
            serde_json::json!({"format": "bbsbox.shared-board/v1", "resource": resource})
        }
        "shared-board-post" => {
            let (resource, event) = database
                .write(Class::Content, 256 * 1024, |tx| {
                    let account = bbsbox_identity::account_by_username(tx, &rest[0])
                        .map_err(|e| CommandError(format!("{e:?}")))?;
                    boards
                        .record(
                            tx,
                            signer,
                            &account,
                            Some(&rest[1]),
                            SharedChange::Thread {
                                title: &rest[2],
                                text: &rest[3],
                            },
                            time,
                        )
                        .map_err(|e| CommandError(format!("{e:?}")))
                })
                .map_err(|e: CommandError| e.0)?;
            serde_json::json!({"format": "bbsbox.shared-post/v1", "resource": resource, "id": bbsbox_sync::hex(event.bytes())})
        }
        "shared-board-posts" => {
            let posts = database
                .write(Class::Control, 64 * 1024, |tx| {
                    shared::posts(tx, &rest[0]).map_err(|e| CommandError(format!("{e:?}")))
                })
                .map_err(|e: CommandError| e.0)?;
            serde_json::json!({
                "format": "bbsbox.shared-posts/v1",
                "resource": rest[0],
                "posts": posts.into_iter().map(|p| serde_json::json!({
                    "id": bbsbox_sync::hex(p.id.bytes()),
                    "thread": bbsbox_sync::hex(p.thread.bytes()),
                    "node": bbsbox_sync::hex(&p.node),
                    "username": p.username,
                    "title": p.title,
                    "text": p.text,
                    "created_at": p.created_at,
                })).collect::<Vec<_>>(),
            })
        }
        "lump-export" => {
            let node = node_arg(&rest[0])?;
            let path = output.ok_or("Output file is required")?;
            let lump = bbsbox_pigeon::export(database, signer, feeds, &node, time)?;
            write_new(&path, &lump.bytes)?;
            serde_json::json!({"format": "bbsbox.lump-export/v1", "file": path, "dispatch": lump.dispatch, "events": lump.events, "manifest_hash": bbsbox_sync::hex(&lump.manifest_hash)})
        }
        "lump-import" => {
            let lump = input.ok_or("Lump file is required")?;
            let path = output.ok_or("Receipt output file is required")?;
            let report = bbsbox_pigeon::import(database, signer, feeds, &lump, time)?;
            let receipt = bbsbox_pigeon::receipt(database, signer, feeds, &lump, time)?;
            write_new(&path, &receipt)?;
            serde_json::json!({
                "format": "bbsbox.lump-import/v1",
                "stamp": report.stamp,
                "complete": report.complete,
                "chunks": report.chunks,
                "imported_now": report.imported_now,
                "already_imported": report.already_imported,
                "missing": report.missing,
                "corrupt": report.corrupt,
                "declined_modules": report.declined,
                "accepted": report.events.accepted,
                "duplicate": report.events.duplicate,
                "staged": report.events.staged,
                "rejected": report.events.rejected,
                "refused": report.events.refused,
                "receipt": path,
            })
        }
        "lump-receipt-apply" => {
            let bytes = input.ok_or("Receipt file is required")?;
            let receipt = bbsbox_pigeon::apply_receipt(database, signer, &bytes, time)?;
            serde_json::json!({
                "format": "bbsbox.lump-receipt/v1",
                "dispatch": receipt.dispatch,
                "chunks_done": receipt.chunks_done,
                "chunks": receipt.chunks,
                "accepted": receipt.events.accepted,
            })
        }
        _ => return Err(USAGE.into()),
    })
}
