// SPDX-License-Identifier: AGPL-3.0-or-later
//! Selected shared public boards (M15/M16 public slices). An origin node creates a board under
//! `shared/<origin-node-hex>/<slug>`; any node may attest threads and replies from its own local
//! accounts. Which peers may deliver into a shared board is node-local exchange policy (M15
//! subscriptions), never a membership grant. Encrypted forums remain M13.
use super::{LocalResolver, Payload, payload_for, required, slug};
use bbsbox_event_codec::{
    self as codec, Actor, CompleteEvent, Dependency, DependencyKind, Distribution, EventId, Role,
    Scope,
    authority::{Decision, KindRule, Registry},
};
use bbsbox_event_core::{
    self as events, Delivery, Fork, Inbox,
    authoring::{self, Action, Authored},
    integration::{self, Integration, Module, Relevance},
};
use bbsbox_identity::{Account, Role as AccountRole, node::NodeSigner};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::Error;

pub const MODULE: &str = "discussions.shared";
/// Module version advertised in exchange handshakes; bump on incompatible kind/schema changes.
pub const VERSION: u16 = 1;
pub const AUDIENCE: &str = "public";
pub const PREFIX: &str = "shared/";
pub(crate) const CREATE: &str = "discussions.shared.board.create";
pub(crate) const THREAD: &str = "discussions.shared.thread.create";
pub(crate) const REPLY: &str = "discussions.shared.reply.create";

/// `shared/<64 lowercase hex origin node>/<slug>`.
pub fn resource(origin: &[u8; 32], board: &str) -> Option<String> {
    slug(board).then(|| format!("{PREFIX}{}/{board}", hex(origin)))
}

/// Parses a shared board resource into its origin node and slug.
pub fn parse_resource(resource: &str) -> Option<([u8; 32], &str)> {
    let rest = resource.strip_prefix(PREFIX)?;
    let (origin, board) = rest.split_once('/')?;
    if origin.len() != 64 || !slug(board) {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, chunk) in origin.as_bytes().chunks(2).enumerate() {
        let text = std::str::from_utf8(chunk).ok()?;
        if text.bytes().any(|b| b.is_ascii_uppercase()) {
            return None;
        }
        bytes[index] = u8::from_str_radix(text, 16).ok()?;
    }
    Some((bytes, board))
}

pub fn scope(resource: &str) -> Scope {
    Scope {
        resource: resource.into(),
        audience: AUDIENCE.into(),
        distribution: Distribution::Shared,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn local_kind(kind: &str) -> Option<&'static str> {
    Some(match kind {
        CREATE => super::CREATE,
        THREAD => super::THREAD,
        REPLY => super::REPLY,
        _ => return None,
    })
}

pub enum SharedChange<'a> {
    /// SysOp only; the board's origin is this node.
    Board {
        slug: &'a str,
        title: &'a str,
    },
    Thread {
        title: &'a str,
        text: &'a str,
    },
    Reply {
        parent: EventId,
        text: &'a str,
    },
}

pub struct SharedBoards {
    node: [u8; 32],
    registry: Registry,
}

fn live_board(connection: &Connection, resource: &str) -> rusqlite::Result<Option<[u8; 32]>> {
    connection.query_row(
        "SELECT id FROM discussions_shared_entries WHERE resource=?1 AND kind='board' AND resource NOT IN (SELECT resource FROM discussions_shared_quarantined)",
        [resource], |row| row.get(0),
    ).optional()
}

fn parent_thread(
    connection: &Connection,
    resource: &str,
    parent: &[u8; 32],
) -> rusqlite::Result<Option<[u8; 32]>> {
    connection.query_row(
        "SELECT thread FROM discussions_shared_entries WHERE id=?1 AND resource=?2 AND kind IN ('thread','reply')",
        params![parent.as_slice(), resource], |row| row.get(0),
    ).optional()
}

fn decode(event: &CompleteEvent) -> Option<Payload> {
    payload_for(event, local_kind(&event.metadata().kind)?)
}

impl SharedBoards {
    pub fn new(signer: &NodeSigner) -> Self {
        Self::for_node(*signer.id().bytes())
    }
    /// Verification-only instance for a node identity (for example a courier inspection tool).
    pub fn for_node(node: [u8; 32]) -> Self {
        let registry = Registry::new(
            [CREATE, THREAD, REPLY]
                .map(|kind| KindRule {
                    kind: kind.into(),
                    schema: 1,
                    actor: Role::Node,
                    purpose: None,
                })
                .into(),
            vec![],
        )
        .expect("valid shared board rules");
        Self { node, registry }
    }

    /// Authors a local action into a shared board. Returns `(resource, event)`.
    pub fn record(
        &self,
        tx: &Transaction<'_>,
        signer: &NodeSigner,
        account: &Account,
        resource: Option<&str>,
        change: SharedChange<'_>,
        time: i64,
    ) -> Result<(String, EventId), Error> {
        let account = bbsbox_identity::account(tx, account.id).map_err(Error::Identity)?;
        if !account.active || signer.id().bytes() != &self.node {
            return Err(Error::Forbidden);
        }
        let mut payload = Payload {
            account: *account.id.bytes(),
            username: account.username.clone(),
            title: None,
            text: None,
            thread: None,
            parent: None,
        };
        let (resource, kind, dependencies) = match change {
            SharedChange::Board { slug, title } => {
                if account.role != AccountRole::Sysop {
                    return Err(Error::Forbidden);
                }
                let resource = self::resource(&self.node, slug).ok_or(Error::InvalidInput)?;
                if live_board(tx, &resource)?.is_some() {
                    return Err(Error::BoardExists);
                }
                payload.title = Some(title.to_owned());
                (resource, CREATE, vec![])
            }
            SharedChange::Thread { title, text } => {
                let resource = resource.ok_or(Error::InvalidInput)?.to_owned();
                let board = live_board(tx, &resource)?.ok_or(Error::MissingBoard)?;
                payload.title = Some(title.to_owned());
                payload.text = Some(text.to_owned());
                (resource, THREAD, required(board, None))
            }
            SharedChange::Reply { parent, text } => {
                let resource = resource.ok_or(Error::InvalidInput)?.to_owned();
                let board = live_board(tx, &resource)?.ok_or(Error::MissingBoard)?;
                payload.thread = Some(
                    parent_thread(tx, &resource, parent.bytes())?.ok_or(Error::MissingParent)?,
                );
                payload.parent = Some(*parent.bytes());
                payload.text = Some(text.to_owned());
                (resource, REPLY, required(board, payload.parent))
            }
        };
        if parse_resource(&resource).is_none() || !payload.valid(local_kind(kind).expect("known")) {
            return Err(Error::InvalidInput);
        }
        let body = serde_json::to_vec(&payload).map_err(|_| Error::InvalidInput)?;
        if body.len() > codec::MAX_BODY {
            return Err(Error::InvalidInput);
        }
        let actor = Actor::root(Role::Node, signer.public(), *signer.incarnation())
            .map_err(events::Error::from)?;
        let event = authoring::author(
            tx,
            Inbox::default(),
            Authored {
                action: Action {
                    kind: kind.into(),
                    schema: 1,
                    scope: scope(&resource),
                    dependencies,
                    claimed_time: time,
                    extensions: vec![],
                },
                actor,
                credential: None,
                body: &body,
                delivery: &Delivery {
                    source: "local".into(),
                    transfer: "discussions.shared".into(),
                },
            },
            &LocalResolver,
            &[self],
            |bytes| {
                signer
                    .sign_current(signer.incarnation(), bytes)
                    .map_err(|_| codec::Error::SignerUnavailable)
            },
        )?;
        match integration::integrate(tx, event.id(), self, &LocalResolver)? {
            Integration::Accepted(_) => Ok((resource, event.id())),
            _ => Err(Error::NotAccepted),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SharedBoard {
    pub resource: String,
    pub origin: [u8; 32],
    pub slug: String,
    pub title: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SharedPost {
    pub id: EventId,
    pub thread: EventId,
    pub parent: Option<EventId>,
    /// Node that attested the local account.
    pub node: [u8; 32],
    pub username: String,
    pub title: Option<String>,
    pub text: String,
    pub created_at: i64,
}

pub fn boards(connection: &Connection) -> Result<Vec<SharedBoard>, Error> {
    integration::ensure_projection_current(connection, MODULE)?;
    let mut query = connection.prepare(
        "SELECT resource,origin,board,title FROM discussions_shared_entries WHERE kind='board' AND resource NOT IN (SELECT resource FROM discussions_shared_quarantined) ORDER BY resource LIMIT 100",
    )?;
    let rows = query.query_map([], |row| {
        Ok(SharedBoard {
            resource: row.get(0)?,
            origin: row.get(1)?,
            slug: row.get(2)?,
            title: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every thread and reply of a shared board in deterministic (claimed time, id) display order.
/// Claimed time is display data only; it never decides authority.
pub fn posts(connection: &Connection, resource: &str) -> Result<Vec<SharedPost>, Error> {
    integration::ensure_projection_current(connection, MODULE)?;
    if live_board(connection, resource)?.is_none() {
        return Err(Error::MissingBoard);
    }
    let mut query = connection.prepare(
        "SELECT id,thread,parent,node,username,title,body,created_at FROM discussions_shared_entries WHERE resource=?1 AND kind IN ('thread','reply') ORDER BY created_at,id LIMIT 1000",
    )?;
    let rows = query.query_map([resource], |row| {
        Ok(SharedPost {
            id: EventId::from_bytes(row.get(0)?),
            thread: EventId::from_bytes(row.get(1)?),
            parent: row.get::<_, Option<[u8; 32]>>(2)?.map(EventId::from_bytes),
            node: row.get(3)?,
            username: row.get(4)?,
            title: row.get(5)?,
            text: row.get(6)?,
            created_at: row.get(7)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Module for SharedBoards {
    fn id(&self) -> &str {
        MODULE
    }
    fn registry(&self) -> &Registry {
        &self.registry
    }

    fn action(&self, connection: &Connection, event: &CompleteEvent) -> events::Result<Decision> {
        let metadata = event.metadata();
        let scope = &metadata.scope;
        let Some((origin, _)) = parse_resource(&scope.resource) else {
            return Ok(Decision::Deny("invalid_shared_board"));
        };
        if scope.distribution != Distribution::Shared || scope.audience != AUDIENCE {
            return Ok(Decision::Deny("not_a_shared_public_board_event"));
        }
        if connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM discussions_shared_quarantined WHERE resource=?1)",
            [&scope.resource],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(Decision::Deny("board_quarantined"));
        }
        let Some(body) = decode(event) else {
            return Ok(Decision::Deny("invalid_discussion_body"));
        };
        let current = live_board(connection, &scope.resource)?;
        if metadata.kind == CREATE {
            return Ok(if metadata.actor.subject != origin {
                Decision::Deny("board_not_created_by_origin")
            } else if current.is_none() && metadata.dependencies.is_empty() {
                Decision::Allow
            } else {
                Decision::Deny("duplicate_board_or_dependencies")
            });
        }
        let Some(board) = current else {
            return Ok(Decision::Missing(metadata.dependencies.clone()));
        };
        if metadata.dependencies != required(board, body.parent) {
            return Ok(Decision::Deny("invalid_discussion_dependencies"));
        }
        if let Some(parent) = body.parent {
            match parent_thread(connection, &scope.resource, &parent)? {
                Some(thread) if Some(thread) == body.thread => (),
                Some(_) => return Ok(Decision::Deny("parent_thread_mismatch")),
                None => {
                    return Ok(Decision::Missing(vec![Dependency::event(
                        EventId::from_bytes(parent),
                    )]));
                }
            }
        }
        Ok(Decision::Allow)
    }

    fn dependency(
        &self,
        _: &Connection,
        _: &CompleteEvent,
        dependency: Dependency,
    ) -> events::Result<Decision> {
        Ok(if dependency.kind == DependencyKind::Event {
            Decision::Allow
        } else {
            Decision::Deny("unsupported_discussion_dependency")
        })
    }

    fn dependency_effective(&self, connection: &Connection, id: EventId) -> events::Result<bool> {
        Ok(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM discussions_shared_entries WHERE id=?1 AND resource NOT IN (SELECT resource FROM discussions_shared_quarantined))",
            [id.bytes().as_slice()], |row| row.get(0),
        )?)
    }

    fn reduce(&self, tx: &Transaction<'_>, event: &CompleteEvent) -> events::Result<Relevance> {
        let metadata = event.metadata();
        let (origin, board) =
            parse_resource(&metadata.scope.resource).ok_or(events::Error::CorruptRecord)?;
        let body = decode(event).ok_or(events::Error::CorruptRecord)?;
        let id = event.id();
        let (kind, thread) = match metadata.kind.as_str() {
            CREATE => ("board", None),
            THREAD => ("thread", Some(*id.bytes())),
            REPLY => ("reply", body.thread),
            _ => return Err(events::Error::CorruptRecord),
        };
        let stream = codec::stream_id(&metadata.actor, &metadata.scope)?;
        tx.execute(
            "INSERT INTO discussions_shared_entries VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                id.bytes().as_slice(),
                metadata.scope.resource,
                origin.as_slice(),
                board,
                kind,
                metadata.actor.subject.as_slice(),
                body.account.as_slice(),
                body.username,
                thread.as_ref().map(<[u8; 32]>::as_slice),
                body.parent.as_ref().map(<[u8; 32]>::as_slice),
                body.title,
                body.text,
                metadata.claimed_time,
                stream.as_slice()
            ],
        )?;
        Ok(Relevance::Relevant)
    }

    fn invalidate_fork(&self, tx: &Transaction<'_>, fork: &Fork) -> events::Result<()> {
        tx.execute(
            "INSERT OR IGNORE INTO discussions_shared_quarantined SELECT resource FROM discussions_shared_entries WHERE stream=?1",
            [fork.stream.as_slice()],
        )?;
        Ok(())
    }
}

impl integration::ReplayModule for SharedBoards {
    fn project(&self, tx: &Transaction<'_>, event: &CompleteEvent) -> events::Result<()> {
        self.reduce(tx, event).map(|_| ())
    }
}
