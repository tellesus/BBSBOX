// SPDX-License-Identifier: AGPL-3.0-or-later
//! M15 selected offline peer exchange, public streams (slices A–B).
//!
//! Peers are pinned by node public key after an operator compares fingerprints. Each node keeps
//! its own subscription policy and enforces it both when serving and when receiving. Exchange uses
//! per-stream sequence summaries, bounded inventories and explicit `want` requests; every path
//! (online sessions here, Pigeon lumps in `bbsbox-pigeon`) feeds the same [`import`] function.
//! Signed events stay authoritative across carriage; transport authentication only decides who
//! may deliver. Encrypted forum/case traffic (slice C) is out of scope until M13/M14.
use bbsbox_credentials::{Credential, CredentialId, NodeId};
use bbsbox_event_codec::{self as codec, Distribution, EventId, Scope};
use bbsbox_event_core::{
    self as events, Delivery, Inbox, Resolver,
    integration::{self, Integration, Module},
};
use bbsbox_storage::Migration;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::BTreeMap;

pub mod bytes;
pub mod protocol;
pub use bytes::Bytes;

pub type Result<T> = std::result::Result<T, Error>;

/// Upper bound on one chunk of event bytes, before CBOR framing overhead.
pub const MAX_CHUNK_BYTES: usize = 1024 * 1024;
/// Positions per inventory page and ids per want request.
pub const PAGE: usize = 100;
const MAX_SETTLE_PASSES: usize = 16;
const MAX_LABEL: usize = 64;

#[derive(Debug)]
pub enum Error {
    Storage(bbsbox_storage::Error),
    Sqlite(rusqlite::Error),
    Event(events::Error),
    Codec(codec::Error),
    Encoding(String),
    InvalidInput(&'static str),
    UnknownPeer,
    PeerDisabled,
    BadSignature,
    /// The remote side speaks an incompatible core protocol; nothing was exchanged.
    Incompatible(String),
    Protocol(&'static str),
    Refused(String),
    Transport(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Incompatible(why) => write!(f, "peer is incompatible: {why}"),
            Self::Refused(why) => write!(f, "peer refused the request: {why}"),
            Self::Transport(why) => write!(f, "transport failed: {why}"),
            Self::UnknownPeer => write!(f, "peer is not pinned on this node"),
            Self::PeerDisabled => write!(f, "peer is disabled on this node"),
            other => write!(f, "exchange failed: {other:?}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<bbsbox_storage::Error> for Error {
    fn from(value: bbsbox_storage::Error) -> Self {
        Self::Storage(value)
    }
}
impl From<rusqlite::Error> for Error {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}
impl From<events::Error> for Error {
    fn from(value: events::Error) -> Self {
        Self::Event(value)
    }
}
impl From<codec::Error> for Error {
    fn from(value: codec::Error) -> Self {
        Self::Codec(value)
    }
}

pub fn migrations() -> Vec<Migration> {
    vec![Migration {
        module: "sync",
        version: 1,
        sql: include_str!("schema.sql"),
    }]
}

/// A compiled feature whose selected shared resources may cross nodes. The feature module owns
/// authorization and reducers; this crate only routes events to it.
#[derive(Clone, Copy)]
pub struct Feed<'a> {
    pub module: &'a dyn Module,
    /// Advertised in the handshake; a peer with another version is declined for this feed only.
    pub version: u16,
    pub resource_prefix: &'a str,
    pub audience: &'a str,
}
impl Feed<'_> {
    pub fn owns(&self, scope: &Scope) -> bool {
        scope.distribution == Distribution::Shared
            && scope.audience == self.audience
            && scope.resource.starts_with(self.resource_prefix)
    }
    fn scope(&self, resource: &str) -> Scope {
        Scope {
            resource: resource.into(),
            audience: self.audience.into(),
            distribution: Distribution::Shared,
        }
    }
}
pub fn feed_for<'f, 'a>(feeds: &'f [Feed<'a>], resource: &str) -> Option<&'f Feed<'a>> {
    feeds
        .iter()
        .find(|feed| resource.starts_with(feed.resource_prefix))
}

/// Shared public streams are node- or root-signed; person-device credentials are not exchanged in
/// these slices, so a credential lookup simply reports the credential as missing (staged).
pub struct NoCredentials;
impl Resolver for NoCredentials {
    fn resolve(&self, _: &Connection, _: CredentialId) -> codec::Result<Option<Credential>> {
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub node: [u8; 32],
    pub public_key: [u8; 32],
    pub label: String,
    pub enabled: bool,
}

pub fn node_id(public_key: &[u8; 32]) -> Result<[u8; 32]> {
    Ok(*NodeId::from_public_key(public_key)
        .map_err(|_| Error::InvalidInput("node_public_key"))?
        .bytes())
}

/// Human comparison string for operator introductions (spoken, printed or put in a QR code):
/// the first 20 bytes of the node identity as ten groups of four hex digits.
pub fn fingerprint(public_key: &[u8; 32]) -> Result<String> {
    let node = node_id(public_key)?;
    Ok(node[..20]
        .chunks(2)
        .map(|pair| format!("{:02x}{:02x}", pair[0], pair[1]))
        .collect::<Vec<_>>()
        .join("-"))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn parse_hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks(2).enumerate() {
        out[index] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// Pins a peer. The operator must have compared [`fingerprint`] out of band first; when an
/// expected fingerprint is supplied it is checked here too.
pub fn add_peer(
    tx: &Transaction<'_>,
    public_key: [u8; 32],
    label: &str,
    expected_fingerprint: Option<&str>,
    local_time: i64,
) -> Result<Peer> {
    let label = label.trim();
    if label.is_empty() || label.len() > MAX_LABEL || label.chars().any(char::is_control) {
        return Err(Error::InvalidInput("label"));
    }
    if let Some(expected) = expected_fingerprint
        && !expected.eq_ignore_ascii_case(&fingerprint(&public_key)?)
    {
        return Err(Error::InvalidInput("fingerprint_mismatch"));
    }
    let node = node_id(&public_key)?;
    tx.execute(
        "INSERT INTO sync_peers VALUES(?1,?2,?3,1,?4) ON CONFLICT(node) DO UPDATE SET label=excluded.label",
        params![node.as_slice(), public_key.as_slice(), label, local_time],
    )?;
    peer(tx, &node)?.ok_or(Error::UnknownPeer)
}

fn peer_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Peer> {
    Ok(Peer {
        node: row.get(0)?,
        public_key: row.get(1)?,
        label: row.get(2)?,
        enabled: row.get(3)?,
    })
}
pub fn peer(connection: &Connection, node: &[u8; 32]) -> Result<Option<Peer>> {
    Ok(connection
        .query_row(
            "SELECT node,public_key,label,enabled FROM sync_peers WHERE node=?1",
            [node.as_slice()],
            peer_row,
        )
        .optional()?)
}
pub fn peer_by_key(connection: &Connection, public_key: &[u8; 32]) -> Result<Option<Peer>> {
    Ok(connection
        .query_row(
            "SELECT node,public_key,label,enabled FROM sync_peers WHERE public_key=?1",
            [public_key.as_slice()],
            peer_row,
        )
        .optional()?)
}
pub fn peers(connection: &Connection) -> Result<Vec<Peer>> {
    let mut statement = connection
        .prepare("SELECT node,public_key,label,enabled FROM sync_peers ORDER BY label,node")?;
    let rows = statement.query_map([], peer_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
/// Disabling stops all future exchange with the peer. Already accepted content stays usable.
pub fn set_enabled(tx: &Transaction<'_>, node: &[u8; 32], enabled: bool) -> Result<()> {
    if tx.execute(
        "UPDATE sync_peers SET enabled=?2 WHERE node=?1",
        params![node.as_slice(), enabled],
    )? == 0
    {
        return Err(Error::UnknownPeer);
    }
    Ok(())
}
pub fn enabled_peer(connection: &Connection, node: &[u8; 32]) -> Result<Peer> {
    let peer = peer(connection, node)?.ok_or(Error::UnknownPeer)?;
    if !peer.enabled {
        return Err(Error::PeerDisabled);
    }
    Ok(peer)
}

pub fn subscribe(
    tx: &Transaction<'_>,
    feeds: &[Feed<'_>],
    node: &[u8; 32],
    resource: &str,
) -> Result<()> {
    let Some(feed) = feed_for(feeds, resource) else {
        return Err(Error::InvalidInput("resource_not_shareable"));
    };
    let valid = resource.len() <= 256
        && resource
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b));
    if !valid || !feed.owns(&feed.scope(resource)) {
        return Err(Error::InvalidInput("resource"));
    }
    peer(tx, node)?.ok_or(Error::UnknownPeer)?;
    tx.execute(
        "INSERT OR IGNORE INTO sync_subscriptions VALUES(?1,?2)",
        params![node.as_slice(), resource],
    )?;
    Ok(())
}
/// Stops future offers and intake for this resource with the peer; accepted history is retained
/// until an explicit local removal.
pub fn unsubscribe(tx: &Transaction<'_>, node: &[u8; 32], resource: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM sync_subscriptions WHERE node=?1 AND resource=?2",
        params![node.as_slice(), resource],
    )?;
    Ok(())
}
pub fn subscriptions(connection: &Connection, node: &[u8; 32]) -> Result<Vec<String>> {
    let mut statement = connection
        .prepare("SELECT resource FROM sync_subscriptions WHERE node=?1 ORDER BY resource")?;
    let rows = statement.query_map([node.as_slice()], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
pub fn subscribed(connection: &Connection, node: &[u8; 32], resource: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_subscriptions s JOIN sync_peers p ON p.node=s.node WHERE s.node=?1 AND s.resource=?2 AND p.enabled=1)",
        params![node.as_slice(), resource],
        |row| row.get(0),
    )?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub stream: [u8; 32],
    pub sequence: u64,
    pub id: EventId,
}
/// Per stream, the highest sequence this node has accepted. Chains are contiguous below it.
pub type Summary = BTreeMap<[u8; 32], u64>;
/// Inventory resume point: (stream, last sequence returned).
pub type Cursor = ([u8; 32], u64);
type StoredItem = (Vec<u8>, Vec<u8>, String, String, i64, String);

fn seq(bytes: &[u8]) -> Result<u64> {
    Ok(u64::from_be_bytes(
        bytes
            .try_into()
            .map_err(|_| Error::Protocol("corrupt_sequence"))?,
    ))
}

pub fn summary(connection: &Connection, feed: &Feed<'_>, resource: &str) -> Result<Summary> {
    let scope = feed.scope(resource);
    let mut statement = connection.prepare(
        "SELECT l.stream,max(l.sequence) FROM events_links l JOIN events_receipts r ON r.event_id=l.id WHERE l.resource=?1 AND l.audience=?2 AND l.distribution=?3 AND r.module=?4 GROUP BY l.stream",
    )?;
    let rows = statement
        .query_map(
            params![
                scope.resource,
                scope.audience,
                scope.distribution as u8,
                feed.module.id()
            ],
            |row| Ok((row.get::<_, [u8; 32]>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(stream, sequence)| Ok((stream, seq(&sequence)?)))
        .collect()
}

/// Accepted positions the other side lacks according to its summary, ordered by (stream,
/// sequence), at most `limit`, resuming strictly after `after`. Callers apply peer policy first.
pub fn inventory(
    connection: &Connection,
    feed: &Feed<'_>,
    resource: &str,
    have: &Summary,
    after: Option<Cursor>,
    limit: usize,
) -> Result<(Vec<Position>, Option<Cursor>)> {
    if limit == 0 || limit > PAGE {
        return Err(Error::InvalidInput("limit"));
    }
    let scope = feed.scope(resource);
    let mut streams = connection.prepare(
        "SELECT DISTINCT l.stream FROM events_links l JOIN events_receipts r ON r.event_id=l.id WHERE l.resource=?1 AND l.audience=?2 AND l.distribution=?3 AND r.module=?4 AND (?5 IS NULL OR l.stream>=?5) ORDER BY l.stream",
    )?;
    let streams = streams
        .query_map(
            params![
                scope.resource,
                scope.audience,
                scope.distribution as u8,
                feed.module.id(),
                after.as_ref().map(|(stream, _)| stream.as_slice())
            ],
            |row| row.get::<_, [u8; 32]>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    let mut statement = connection.prepare(
        "SELECT l.sequence,l.id FROM events_links l JOIN events_receipts r ON r.event_id=l.id WHERE l.stream=?1 AND l.resource=?2 AND r.module=?3 AND l.sequence>?4 ORDER BY l.sequence,l.id LIMIT ?5",
    )?;
    for stream in streams {
        let mut floor = have.get(&stream).copied().unwrap_or(0);
        if let Some((after_stream, after_seq)) = after
            && after_stream == stream
        {
            floor = floor.max(after_seq);
        }
        let rows = statement
            .query_map(
                params![
                    stream.as_slice(),
                    scope.resource,
                    feed.module.id(),
                    floor.to_be_bytes().as_slice(),
                    (limit - out.len()) as i64
                ],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, [u8; 32]>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (sequence, id) in rows {
            out.push(Position {
                stream,
                sequence: seq(&sequence)?,
                id: EventId::from_bytes(id),
            });
        }
        if out.len() == limit {
            let last = out.last().expect("nonempty");
            return Ok((out.clone(), Some((last.stream, last.sequence))));
        }
    }
    Ok((out, None))
}

/// Whether this node already holds the event with a verified body.
pub fn known(connection: &Connection, id: &EventId) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM events_raw WHERE id=?1 AND body IS NOT NULL)",
        [id.bytes().as_slice()],
        |row| row.get(0),
    )?)
}

/// One signed event and its detached body, exactly as stored.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Item {
    pub envelope: Bytes,
    pub body: Bytes,
}
impl Item {
    pub fn len(&self) -> usize {
        self.envelope.0.len() + self.body.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Sender policy: only accepted events of an enabled peer's subscribed shared resources, owned by
/// a compiled feed, are released. Unknown or unauthorized ids are silently omitted. Stops before
/// `max_bytes`; the caller asks again for what was omitted.
pub fn items(
    connection: &Connection,
    feeds: &[Feed<'_>],
    peer: &[u8; 32],
    ids: &[EventId],
    max_bytes: usize,
) -> Result<Vec<Item>> {
    if ids.len() > PAGE {
        return Err(Error::InvalidInput("too_many_ids"));
    }
    enabled_peer(connection, peer)?;
    let mut out = Vec::new();
    let mut total = 0;
    for id in ids {
        let row: Option<StoredItem> = connection
            .query_row(
                "SELECT r.envelope,r.body,l.resource,l.audience,l.distribution,a.module FROM events_raw r JOIN events_links l ON l.id=r.id JOIN events_receipts a ON a.event_id=r.id WHERE r.id=?1 AND r.state=0 AND r.body IS NOT NULL",
                [id.bytes().as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        let Some((envelope, body, resource, audience, distribution, module)) = row else {
            continue;
        };
        let scope = Scope {
            resource,
            audience,
            distribution: if distribution == 1 {
                Distribution::Shared
            } else {
                Distribution::Local
            },
        };
        let Some(feed) = feed_for(feeds, &scope.resource) else {
            continue;
        };
        if !feed.owns(&scope)
            || feed.module.id() != module
            || !subscribed(connection, peer, &scope.resource)?
        {
            continue;
        }
        let item = Item {
            envelope: Bytes(envelope),
            body: Bytes(body),
        };
        if total + item.len() > max_bytes && !out.is_empty() {
            break;
        }
        total += item.len();
        out.push(item);
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportReport {
    /// Newly accepted from this delivery, including its events that were staged until a later item.
    pub accepted: u32,
    pub duplicate: u32,
    /// Retained, waiting for a predecessor or dependency.
    pub staged: u32,
    pub rejected: u32,
    pub unsupported: u32,
    /// Refused by local subscription/feed policy before retention.
    pub refused: u32,
}
impl ImportReport {
    pub fn add(&mut self, other: &ImportReport) {
        self.accepted += other.accepted;
        self.duplicate += other.duplicate;
        self.staged += other.staged;
        self.rejected += other.rejected;
        self.unsupported += other.unsupported;
        self.refused += other.refused;
    }
}

/// Provenance token for events delivered by a pinned peer.
pub fn peer_source(node: &[u8; 32]) -> String {
    format!("peer:{}", hex(node))
}

/// Receiver policy + the one shared importer. Runs inside the caller's single-writer transaction.
/// `allowed` decides whether a resource may be taken from this delivery (subscription and, for
/// Pigeon lumps, declared scope); `declined` lists feed modules negotiated away for version reasons.
pub fn import(
    tx: &Transaction<'_>,
    feeds: &[Feed<'_>],
    delivery: &Delivery,
    allowed: &dyn Fn(&Connection, &str) -> Result<bool>,
    declined: &[String],
    items: &[Item],
) -> Result<ImportReport> {
    let modules: Vec<&dyn Module> = feeds.iter().map(|feed| feed.module).collect();
    let mut report = ImportReport::default();
    let mut staged = Vec::new();
    for item in items {
        let signed = match codec::verify_signature(&item.envelope.0) {
            Ok(signed) => signed,
            Err(
                codec::Error::UnsupportedMajor(_)
                | codec::Error::UnsupportedMinor(_)
                | codec::Error::UnsupportedStructure
                | codec::Error::UnsupportedRole(_)
                | codec::Error::UnsupportedDependency(_),
            ) => {
                // A scope cannot be checked for unknown structures, so it is not retained here.
                report.unsupported += 1;
                continue;
            }
            Err(_) => {
                report.rejected += 1;
                continue;
            }
        };
        let scope = &signed.claims().scope;
        let Some(feed) = feed_for(feeds, &scope.resource) else {
            report.refused += 1;
            continue;
        };
        if !feed.owns(scope)
            || declined.iter().any(|id| id == feed.module.id())
            || !allowed(tx, &scope.resource)?
        {
            report.refused += 1;
            continue;
        }
        if signed.check_body(&item.body.0).is_err() {
            report.rejected += 1;
            continue;
        }
        let intake = match integration::receive(
            tx,
            Inbox::default(),
            &item.envelope.0,
            Some(&item.body.0),
            delivery,
            &NoCredentials,
            &modules,
        ) {
            Ok(intake) => intake,
            Err(events::Error::Codec(_)) => {
                report.rejected += 1;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        match integration::integrate(tx, intake.id, feed.module, &NoCredentials)? {
            Integration::Accepted(_) => report.accepted += 1,
            Integration::Duplicate(_) => report.duplicate += 1,
            Integration::Staged(_)
            | Integration::CommitmentOnly
            | Integration::MissingEvent
            | Integration::RepairPending
            | Integration::Replayed => staged.push(intake.id),
            Integration::Unsupported => report.unsupported += 1,
            Integration::Rejected(_) => report.rejected += 1,
        }
    }
    settle(tx, feeds)?;
    for id in staged {
        if integration::receipt(tx, id)?.is_some() {
            report.accepted += 1;
        } else {
            report.staged += 1;
        }
    }
    Ok(report)
}

/// Retries staged shared events after new arrivals; repeats bounded passes until no progress.
/// Returns how many became accepted.
pub fn settle(tx: &Transaction<'_>, feeds: &[Feed<'_>]) -> Result<u32> {
    let modules: Vec<&dyn Module> = feeds.iter().map(|feed| feed.module).collect();
    let mut total = 0;
    for _ in 0..MAX_SETTLE_PASSES {
        // Newly arrived predecessors/credentials connect successors that were waiting on them.
        let mut progress = 0;
        let mut cursor = None;
        loop {
            let batch = integration::reconcile(
                tx,
                Inbox::default(),
                cursor,
                events::MAX_BATCH,
                &NoCredentials,
                &modules,
            )?;
            progress += batch.changed;
            match batch.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let mut cursor = None;
        loop {
            let page = integration::pending(tx, cursor, events::MAX_BATCH)?;
            for id in &page {
                let Some(metadata) = events::metadata(tx, *id, &NoCredentials).ok().flatten()
                else {
                    continue;
                };
                let Some(feed) = feed_for(feeds, &metadata.scope.resource) else {
                    continue;
                };
                if !feed.owns(&metadata.scope) {
                    continue;
                }
                if let Integration::Accepted(_) =
                    integration::integrate(tx, *id, feed.module, &NoCredentials)?
                {
                    progress += 1;
                    total += 1;
                }
            }
            if page.len() < events::MAX_BATCH {
                break;
            }
            cursor = page.last().copied();
        }
        if progress == 0 {
            break;
        }
    }
    Ok(total)
}

/// Records last-contact evidence without claiming network freshness.
pub fn record_contact(
    tx: &Transaction<'_>,
    node: &[u8; 32],
    via: &str,
    local_time: i64,
    outcome: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO sync_contacts VALUES(?1,?2,?3,?4) ON CONFLICT(node) DO UPDATE SET via=excluded.via,local_time=excluded.local_time,outcome=excluded.outcome",
        params![node.as_slice(), via, local_time, outcome],
    )?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    pub via: String,
    pub local_time: i64,
    pub outcome: String,
}
pub fn last_contact(connection: &Connection, node: &[u8; 32]) -> Result<Option<Contact>> {
    Ok(connection
        .query_row(
            "SELECT via,local_time,outcome FROM sync_contacts WHERE node=?1",
            [node.as_slice()],
            |row| {
                Ok(Contact {
                    via: row.get(0)?,
                    local_time: row.get(1)?,
                    outcome: row.get(2)?,
                })
            },
        )
        .optional()?)
}
