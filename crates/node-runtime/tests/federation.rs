// SPDX-License-Identifier: AGPL-3.0-or-later
//! Operator path for M15/M16 public slices: pin peers, select a shared board, carry a Pigeon lump
//! and its receipt between two stopped nodes using only files.
use bbsbox_identity::{node::NodeSigner, password::Engine};
use bbsbox_node_runtime::{Config, federation, migrations};
use bbsbox_storage::{Database, disk::Class};
use std::{ffi::OsString, fs, path::PathBuf};
use zeroize::Zeroizing;

struct Node {
    _root: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
}
impl Node {
    fn new(name: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let database = root.join("node.sqlite");
        let mut db = Database::open(&database, &migrations()).unwrap();
        NodeSigner::start(&mut db).unwrap();
        let prepared = Engine::default()
            .prepare(Zeroizing::new("fixture sysop passphrase".into()))
            .unwrap();
        db.write(Class::Control, 65536, |tx| {
            bbsbox_identity::bootstrap_sysop(tx, "operator", prepared)
        })
        .unwrap();
        drop(db);
        let configuration = root.join("configuration");
        fs::create_dir(&configuration).unwrap();
        let config = configuration.join("node.json");
        fs::write(
            &config,
            serde_json::to_vec(&Config {
                format: "bbsbox.node-config/v1".into(),
                name: name.into(),
                bind: "127.0.0.1:8443".parse().unwrap(),
                additional_binds: vec![],
                origin: "https://localhost:8443".into(),
                additional_origins: vec![],
                game_origin: None,
                database,
                certificate: configuration.join("tls/server.pem"),
                certificate_key: configuration.join("tls/server-key.pem"),
                welcome: None,
            })
            .unwrap(),
        )
        .unwrap();
        Self {
            _root: directory,
            root,
            config,
        }
    }
    fn run(&self, command: &str, rest: &[&str]) -> serde_json::Value {
        let mut args: Vec<OsString> = vec![
            command.into(),
            "--config".into(),
            self.config.clone().into(),
        ];
        args.extend(rest.iter().map(OsString::from));
        federation::command(&args, migrations()).unwrap()
    }
}

#[test]
fn two_nodes_exchange_a_selected_board_by_lump_files() {
    let a = Node::new("Library");
    let b = Node::new("Laundromat");
    let id_a = a.run("sync-identity", &[]);
    let id_b = b.run("sync-identity", &[]);
    let (node_a, node_b) = (
        id_a["node"].as_str().unwrap(),
        id_b["node"].as_str().unwrap(),
    );
    // Operators compare fingerprints in person, then pin each other.
    a.run(
        "sync-peer-add",
        &[
            id_b["public_key"].as_str().unwrap(),
            id_b["fingerprint"].as_str().unwrap(),
            "Laundromat",
        ],
    );
    b.run(
        "sync-peer-add",
        &[
            id_a["public_key"].as_str().unwrap(),
            id_a["fingerprint"].as_str().unwrap(),
            "Library",
        ],
    );
    let board = a.run(
        "shared-board-create",
        &["operator", "commons", "Neighborhood commons"],
    );
    let resource = board["resource"].as_str().unwrap();
    a.run("sync-subscribe", &[node_b, resource]);
    b.run("sync-subscribe", &[node_a, resource]);

    let lump = a.root.join("to-laundromat.bbslump");
    let exported = a.run("lump-export", &[node_b, lump.to_str().unwrap()]);
    assert_eq!(exported["events"], 1);
    // The courier tool can read it with no database.
    let parsed = bbsbox_pigeon::parse(&fs::read(&lump).unwrap()).unwrap();
    assert_eq!(bbsbox_pigeon::describe(&parsed)["intact"], 1);

    let receipt = b.root.join("receipt.bbsreceipt");
    let imported = b.run(
        "lump-import",
        &[lump.to_str().unwrap(), receipt.to_str().unwrap()],
    );
    assert_eq!(
        (
            imported["accepted"].as_u64(),
            imported["complete"].as_bool()
        ),
        (Some(1), Some(true))
    );
    let boards = b.run("shared-boards", &[]);
    assert_eq!(boards["boards"][0]["title"], "Neighborhood commons");
    let applied = a.run("lump-receipt-apply", &[receipt.to_str().unwrap()]);
    assert_eq!(applied["accepted"], 1);
    let peers = a.run("sync-peers", &[]);
    assert_eq!(
        peers["peers"][0]["last_contact"]["outcome"],
        "receipt returned"
    );
    // Nothing new to carry after the receipt.
    let again = a.root.join("again.bbslump");
    assert_eq!(
        a.run("lump-export", &[node_b, again.to_str().unwrap()])["events"],
        0
    );
}
