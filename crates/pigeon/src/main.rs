// SPDX-License-Identifier: AGPL-3.0-or-later
//! Courier tool: checks lumps and receipts without a running BBS or any database.
//! Collecting and delivering happen on the nodes (`bbsbox-node lump-export` / `lump-import`);
//! the courier carries the files and can verify them at any point along the way.
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["inspect", path] => std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| bbsbox_pigeon::parse(&bytes).map_err(|e| e.to_string()))
            .map(|parsed| bbsbox_pigeon::describe(&parsed)),
        ["inspect-receipt", path] => std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| bbsbox_pigeon::parse_receipt(&bytes).map_err(|e| e.to_string()))
            .map(|r| {
                serde_json::json!({
                    "format": r.format,
                    "receiver_fingerprint": r.receiver.array::<32>().and_then(|k| bbsbox_sync::fingerprint(&k).ok()),
                    "dispatch": r.dispatch,
                    "chunks": r.chunks,
                    "chunks_done": r.chunks_done,
                    "accepted": r.events.accepted,
                    "duplicate": r.events.duplicate,
                    "staged": r.events.staged,
                    "rejected": r.events.rejected,
                    "refused": r.events.refused,
                })
            }),
        _ => Err("Usage: bbsbox-pigeon inspect <lump> | inspect-receipt <receipt>".into()),
    };
    match result {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
