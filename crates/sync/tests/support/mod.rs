// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(dead_code)]
use bbsbox_discussions::shared::{self, SharedBoards, SharedChange};
use bbsbox_event_codec::EventId;
use bbsbox_identity::{Account, bootstrap_sysop, node::NodeSigner, password::Engine};
use bbsbox_storage::{Database, disk::Class};
use bbsbox_sync::{
    Feed,
    protocol::{Server, Transport},
};
use zeroize::Zeroizing;

pub struct Node {
    pub _dir: tempfile::TempDir,
    pub db: Database,
    pub signer: NodeSigner,
    pub sysop: Account,
    pub boards: SharedBoards,
    pub version: u16,
}

pub fn registry() -> Vec<bbsbox_storage::Migration> {
    let mut registry = bbsbox_identity::migrations();
    registry.extend(bbsbox_event_core::migrations());
    registry.extend(bbsbox_discussions::migrations());
    registry.extend(bbsbox_sync::migrations());
    registry
}

impl Node {
    pub fn new(name: &str) -> Self {
        Self::with(name, vec![])
    }
    pub fn with(name: &str, extra: Vec<bbsbox_storage::Migration>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = registry();
        registry.extend(extra);
        let mut db = Database::open(dir.path().join(format!("{name}.sqlite")), &registry).unwrap();
        let signer = NodeSigner::start(&mut db).unwrap();
        let prepared = Engine::default()
            .prepare(Zeroizing::new("fixture sysop passphrase".into()))
            .unwrap();
        let sysop = db
            .write(Class::Control, 65536, |tx| {
                bootstrap_sysop(tx, "operator", prepared)
            })
            .unwrap();
        let boards = SharedBoards::new(&signer);
        Self {
            _dir: dir,
            db,
            signer,
            sysop,
            boards,
            version: shared::VERSION,
        }
    }
    pub fn feeds(&self) -> [Feed<'_>; 1] {
        [Feed {
            module: &self.boards,
            version: self.version,
            resource_prefix: shared::PREFIX,
            audience: shared::AUDIENCE,
        }]
    }
    pub fn node(&self) -> [u8; 32] {
        *self.signer.id().bytes()
    }
    pub fn record(
        &mut self,
        resource: Option<&str>,
        change: SharedChange<'_>,
        time: i64,
    ) -> (String, EventId) {
        let (boards, signer, sysop) = (&self.boards, &self.signer, &self.sysop);
        self.db
            .write(Class::Content, 256 * 1024, |tx| {
                boards.record(tx, signer, sysop, resource, change, time)
            })
            .unwrap()
    }
    pub fn board(&mut self, slug: &str) -> String {
        self.record(None, SharedChange::Board { slug, title: slug }, 1)
            .0
    }
    pub fn thread(&mut self, resource: &str, title: &str, time: i64) -> EventId {
        self.record(
            Some(resource),
            SharedChange::Thread {
                title,
                text: "hello neighbors",
            },
            time,
        )
        .1
    }
    pub fn reply(&mut self, resource: &str, parent: EventId, text: &str, time: i64) -> EventId {
        self.record(Some(resource), SharedChange::Reply { parent, text }, time)
            .1
    }
    pub fn pin(&mut self, other: &Node) {
        let (public, label) = (other.signer.public(), "peer");
        let fingerprint = bbsbox_sync::fingerprint(&public).unwrap();
        self.db
            .write(Class::Control, 65536, |tx| {
                bbsbox_sync::add_peer(tx, public, label, Some(&fingerprint), 0)
            })
            .unwrap();
    }
    pub fn subscribe(&mut self, other: &Node, resource: &str) {
        let node = other.node();
        let boards = &self.boards;
        let feeds = [Feed {
            module: boards,
            version: self.version,
            resource_prefix: shared::PREFIX,
            audience: shared::AUDIENCE,
        }];
        self.db
            .write(Class::Control, 65536, |tx| {
                bbsbox_sync::subscribe(tx, &feeds, &node, resource)
            })
            .unwrap();
    }
    pub fn posts(&mut self, resource: &str) -> Vec<String> {
        self.db
            .write(Class::Control, 65536, |tx| {
                Ok::<_, bbsbox_storage::Error>(
                    shared::posts(tx, resource)
                        .map(|posts| {
                            posts
                                .into_iter()
                                .map(|p| p.title.unwrap_or(p.text))
                                .collect()
                        })
                        .unwrap_or_default(),
                )
            })
            .unwrap()
    }
    pub fn board_names(&mut self) -> Vec<String> {
        self.db
            .write(Class::Control, 65536, |tx| {
                Ok::<_, bbsbox_storage::Error>(
                    shared::boards(tx)
                        .unwrap()
                        .into_iter()
                        .map(|b| b.slug)
                        .collect(),
                )
            })
            .unwrap()
    }
}

pub fn feeds(boards: &SharedBoards, version: u16) -> [Feed<'_>; 1] {
    [Feed {
        module: boards,
        version,
        resource_prefix: shared::PREFIX,
        audience: shared::AUDIENCE,
    }]
}

/// In-process transport straight into the remote node's server.
pub struct Direct<'a> {
    pub server: &'a Server,
    pub remote: &'a mut Node,
    pub calls: usize,
    /// Fail every call after this many (simulates a link dropping mid-exchange).
    pub fail_after: Option<usize>,
    pub captured: Vec<Vec<u8>>,
}
impl<'a> Direct<'a> {
    pub fn new(server: &'a Server, remote: &'a mut Node) -> Self {
        Self {
            server,
            remote,
            calls: 0,
            fail_after: None,
            captured: vec![],
        }
    }
}
impl Transport for Direct<'_> {
    fn call(&mut self, request: Vec<u8>) -> Result<Vec<u8>, String> {
        if self.fail_after.is_some_and(|limit| self.calls >= limit) {
            return Err("link dropped".into());
        }
        self.calls += 1;
        self.captured.push(request.clone());
        let remote = &mut *self.remote;
        let feeds = [Feed {
            module: &remote.boards,
            version: remote.version,
            resource_prefix: shared::PREFIX,
            audience: shared::AUDIENCE,
        }];
        self.server
            .handle(&mut remote.db, &remote.signer, &feeds, &request, 10)
            .map_err(|e| e.to_string())
    }
}

/// Runs `local` as client against `remote`'s server.
pub fn exchange(
    local: &mut Node,
    remote: &mut Node,
    server: &Server,
) -> bbsbox_sync::Result<bbsbox_sync::protocol::ExchangeReport> {
    let peer = remote.node();
    let mut transport = Direct::new(server, remote);
    let feeds = [Feed {
        module: &local.boards,
        version: local.version,
        resource_prefix: shared::PREFIX,
        audience: shared::AUDIENCE,
    }];
    bbsbox_sync::protocol::exchange(
        &mut local.db,
        &local.signer,
        &feeds,
        &peer,
        &mut transport,
        10,
    )
}
