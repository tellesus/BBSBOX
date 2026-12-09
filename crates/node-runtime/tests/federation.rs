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
                peers: vec![],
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
        off_runtime(|| federation::command(&args, migrations()).unwrap())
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

/// Moves exchange bytes straight into another node's router, the way the HTTPS dialer does.
struct Direct {
    router: axum::Router,
    runtime: tokio::runtime::Handle,
}
impl bbsbox_sync::protocol::Transport for Direct {
    fn call(&mut self, request: Vec<u8>) -> Result<Vec<u8>, String> {
        use tower::ServiceExt;
        let router = self.router.clone();
        self.runtime.block_on(async move {
            let response = router
                .oneshot(
                    axum::http::Request::post("/api/v1/sync")
                        .header("host", "localhost:8443")
                        .header("content-type", "application/cbor")
                        .body(axum::body::Body::from(request))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 4 << 20)
                .await
                .unwrap();
            if status != 200 {
                return Err(format!("{status}: {}", String::from_utf8_lossy(&body)));
            }
            Ok(body.to_vec())
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn running_nodes_exchange_posts_both_ways() {
    let a = Node::new("Library");
    let b = Node::new("Laundromat");
    let stranger = Node::new("Stranger");
    let id_a = a.run("sync-identity", &[]);
    let id_b = b.run("sync-identity", &[]);
    let (node_a, node_b) = (
        id_a["node"].as_str().unwrap().to_owned(),
        id_b["node"].as_str().unwrap().to_owned(),
    );
    for (node, id, label) in [(&a, &id_b, "Laundromat"), (&b, &id_a, "Library")] {
        node.run(
            "sync-peer-add",
            &[
                id["public_key"].as_str().unwrap(),
                id["fingerprint"].as_str().unwrap(),
                label,
            ],
        );
    }
    let board = a.run("shared-board-create", &["operator", "commons", "Commons"]);
    let resource = board["resource"].as_str().unwrap().to_owned();
    a.run("sync-subscribe", &[&node_b, &resource]);
    b.run("sync-subscribe", &[&node_a, &resource]);
    a.run(
        "shared-board-post",
        &[
            "operator",
            &resource,
            "Lost cat",
            "Grey tabby near the library.",
        ],
    );

    let config = |node: &Node| Config::read(&node.config).unwrap();
    let (config_a, config_b, config_s) = (config(&a), config(&b), config(&stranger));
    let runtime_a = bbsbox_node_runtime::Runtime::start(&config_a)
        .await
        .unwrap();
    let runtime_b = bbsbox_node_runtime::Runtime::start(&config_b)
        .await
        .unwrap();
    let runtime_s = bbsbox_node_runtime::Runtime::start(&config_s)
        .await
        .unwrap();
    let router_a = bbsbox_node_runtime::app(&config_a, &runtime_a).unwrap();
    let router_b = bbsbox_node_runtime::app(&config_b, &runtime_b).unwrap();
    let handle = tokio::runtime::Handle::current();
    let parse = |hex: &str| bbsbox_sync::parse_hex32(hex).unwrap();

    // B pulls the board and its first thread from running A.
    let report = off_runtime(|| {
        runtime_b.exchange_with_peer(
            parse(&node_a),
            &mut Direct {
                router: router_a.clone(),
                runtime: handle.clone(),
            },
        )
    })
    .unwrap();
    assert_eq!(report.negotiated.scopes, vec![resource.clone()]);
    assert_eq!((report.pulled.accepted, report.pushed.accepted), (2, 0));

    // A node that was never pinned is refused before any database work.
    let refused = off_runtime(|| {
        runtime_s.exchange_with_peer(
            parse(&node_a),
            &mut Direct {
                router: router_a.clone(),
                runtime: handle.clone(),
            },
        )
    });
    assert!(refused.is_err());

    runtime_b.shutdown().await.unwrap();
    runtime_s.shutdown().await.unwrap();
    b.run(
        "shared-board-post",
        &[
            "operator",
            &resource,
            "Found it",
            "The cat is at the laundromat.",
        ],
    );
    let runtime_b = bbsbox_node_runtime::Runtime::start(&config_b)
        .await
        .unwrap();
    // A dials B this time: pulls B's reply-thread and has nothing new to push.
    let router_b2 = bbsbox_node_runtime::app(&config_b, &runtime_b).unwrap();
    drop(router_b);
    let report = off_runtime(|| {
        runtime_a.exchange_with_peer(
            parse(&node_b),
            &mut Direct {
                router: router_b2.clone(),
                runtime: handle.clone(),
            },
        )
    })
    .unwrap();
    assert_eq!((report.pulled.accepted, report.pushed.accepted), (1, 0));
    // Nothing left to move either way.
    let again = off_runtime(|| {
        runtime_a.exchange_with_peer(
            parse(&node_b),
            &mut Direct {
                router: router_b2.clone(),
                runtime: handle.clone(),
            },
        )
    })
    .unwrap();
    assert_eq!((again.pulled.accepted, again.pushed.accepted), (0, 0));
    drop((router_a, router_b2));
    runtime_a.shutdown().await.unwrap();
    runtime_b.shutdown().await.unwrap();
    for node in [&a, &b] {
        let posts = node.run("shared-board-posts", &[&resource]);
        let titles: Vec<_> = posts["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["title"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(titles, ["Lost cat", "Found it"]);
    }
    let peers = a.run("sync-peers", &[]);
    assert_eq!(peers["peers"][0]["last_contact"]["outcome"], "exchanged");
}

/// Runs blocking exchange work on a plain thread, as the node does with its blocking pool.
fn off_runtime<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    tokio::task::block_in_place(|| std::thread::scope(|scope| scope.spawn(work).join().unwrap()))
}
