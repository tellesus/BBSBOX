// SPDX-License-Identifier: AGPL-3.0-or-later
//! M16 public slices A–B: file-based Pigeon lumps.
//!
//! A lump is one file a courier carries between nodes (USB stick, laptop). It holds a manifest
//! signed by the origin node and bounded chunks of signed events:
//!
//! ```text
//! MAGIC (16 bytes) | u32 BE length | signed manifest | (u32 BE length | chunk)*
//! ```
//!
//! The manifest binds the format and protocol versions, the package stamp
//! `(origin node, signing incarnation, dispatch sequence)`, declared destinations and scopes, and
//! the SHA-256 and length of every chunk. A truncated or damaged file still yields every intact
//! chunk, and a later complete copy resumes where the import stopped. Imports go through the same
//! importer as online exchange (`bbsbox_sync::import`); event signatures stay authoritative and
//! courier spool encryption is an OS-level choice. Delivering-person attribution and Lump Drop
//! credit are slice C and are not implemented here.
use bbsbox_event_codec::{self as codec};
use bbsbox_event_core::Delivery;
use bbsbox_identity::node::NodeSigner;
use bbsbox_storage::{Database, Migration, disk::Class};
use bbsbox_sync::{
    Bytes, Error as SyncError, Feed, ImportReport, Item, PAGE, Summary,
    bytes::{decode, encode},
    feed_for, hex, inventory, items, node_id,
    protocol::{EVENT_MAJOR, EVENT_MINOR, ModuleVersion, PROTOCOL},
    subscribed, subscriptions, summary,
};
use ed25519_dalek::{Signature, VerifyingKey};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "bbsbox.lump/v1";
pub const RECEIPT_FORMAT: &str = "bbsbox.lump-receipt/v1";
pub const MAGIC: &[u8; 16] = b"BBSBOX-LUMP-V1\n\0";
/// Chunks stay small so a damaged copy loses little.
pub const CHUNK_BYTES: usize = 256 * 1024;
pub const MAX_CHUNKS: usize = 4096;
const MAX_MANIFEST: usize = 512 * 1024;
const MAX_FRAME: usize = CHUNK_BYTES + 128 * 1024;
const MAX_RECEIPT: usize = 512 * 1024;
const MANIFEST_DOMAIN: &str = "bbsbox.lump/v1/manifest";
const RECEIPT_DOMAIN: &str = "bbsbox.lump-receipt/v1";

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Sync(SyncError),
    /// Not a lump, or the header/manifest itself is unreadable.
    Malformed(&'static str),
    BadSignature,
    /// The lump is for a different node; nothing was imported.
    NotAddressedHere,
    /// Incompatible format or core protocol; nothing was imported.
    Incompatible(String),
    /// The same package stamp was seen before with different manifest bytes.
    StampReused,
    UnknownDispatch,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sync(error) => write!(f, "{error}"),
            Self::Malformed(what) => write!(f, "not a readable Pigeon lump ({what})"),
            Self::BadSignature => write!(f, "the origin node signature does not verify"),
            Self::NotAddressedHere => write!(f, "this lump is addressed to a different node"),
            Self::Incompatible(why) => write!(f, "incompatible lump: {why}"),
            Self::StampReused => write!(f, "package stamp reused for different contents"),
            Self::UnknownDispatch => write!(f, "receipt names a lump this node did not send"),
        }
    }
}
impl std::error::Error for Error {}
macro_rules! via_sync {
    ($($from:ty),*) => {$(
        impl From<$from> for Error {
            fn from(value: $from) -> Self {
                Self::Sync(value.into())
            }
        }
    )*};
}
via_sync!(
    bbsbox_storage::Error,
    rusqlite::Error,
    bbsbox_event_core::Error,
    codec::Error
);
impl From<SyncError> for Error {
    fn from(value: SyncError) -> Self {
        Self::Sync(value)
    }
}

pub fn migrations() -> Vec<Migration> {
    vec![Migration {
        module: "pigeon",
        version: 1,
        sql: include_str!("schema.sql"),
    }]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub digest: Bytes,
    pub length: u32,
    pub events: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub protocol: String,
    pub event_major: u16,
    pub event_minor: u16,
    /// Origin node public key.
    pub origin: Bytes,
    pub incarnation: Bytes,
    pub dispatch: u64,
    /// Display only.
    pub claimed_time: i64,
    /// Destination node ids.
    pub destinations: Vec<Bytes>,
    pub scopes: Vec<String>,
    pub modules: Vec<ModuleVersion>,
    pub chunks: Vec<ChunkRef>,
}
impl Manifest {
    pub fn origin_key(&self) -> Result<[u8; 32]> {
        self.origin.array().ok_or(Error::Malformed("origin"))
    }
    pub fn origin_node(&self) -> Result<[u8; 32]> {
        Ok(node_id(&self.origin_key()?)?)
    }
    pub fn events(&self) -> u64 {
        self.chunks.iter().map(|c| u64::from(c.events)).sum()
    }
}

#[derive(Serialize, Deserialize)]
struct Signed {
    payload: Bytes,
    signature: Bytes,
}
fn signing_input(domain: &str, payload: &[u8]) -> Result<Vec<u8>> {
    Ok(encode(&(domain, Bytes(payload.to_vec())))?)
}
fn sign(signer: &NodeSigner, domain: &str, payload: Vec<u8>) -> Result<Vec<u8>> {
    let signature = signer
        .sign_current(signer.incarnation(), &signing_input(domain, &payload)?)
        .map_err(|_| Error::Malformed("signer_unavailable"))?;
    Ok(encode(&Signed {
        payload: Bytes(payload),
        signature: Bytes(signature.to_vec()),
    })?)
}
fn verify(public: &[u8; 32], domain: &str, signed: &Signed) -> Result<()> {
    let key = VerifyingKey::from_bytes(public).map_err(|_| Error::BadSignature)?;
    let signature: [u8; 64] = signed.signature.array().ok_or(Error::BadSignature)?;
    key.verify_strict(
        &signing_input(domain, &signed.payload.0)?,
        &Signature::from_bytes(&signature),
    )
    .map_err(|_| Error::BadSignature)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChunkState {
    Intact(Vec<Item>),
    /// Bytes present but hash/length/content differ from the signed manifest.
    Corrupt,
    /// Not present (truncated or interrupted copy).
    Missing,
}

/// A lump read without any database: what a courier can check on its own.
pub struct Parsed {
    pub manifest: Manifest,
    pub manifest_hash: [u8; 32],
    /// Signature checked against the origin key the manifest itself names. Whether that key is a
    /// trusted peer is decided by the receiving node, not the courier.
    pub chunks: Vec<ChunkState>,
}
impl Parsed {
    pub fn stamp(&self) -> String {
        format!(
            "{}/{}/{}",
            self.manifest
                .origin_node()
                .map(|n| hex(&n))
                .unwrap_or_default(),
            hex(&self.manifest.incarnation.0),
            self.manifest.dispatch
        )
    }
}

fn frame(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}
fn next_frame<'a>(input: &mut &'a [u8], max: usize) -> Option<std::result::Result<&'a [u8], ()>> {
    if input.len() < 4 {
        return None;
    }
    let length = u32::from_be_bytes(input[..4].try_into().expect("4 bytes")) as usize;
    if length > max {
        return Some(Err(()));
    }
    if input.len() < 4 + length {
        return None;
    }
    let bytes = &input[4..4 + length];
    *input = &input[4 + length..];
    Some(Ok(bytes))
}

/// Parses and checks a lump without trusting it: magic, manifest signature against its own
/// origin key, format/protocol versions, and every chunk against the signed manifest, including
/// each event's signature and body commitment.
pub fn parse(lump: &[u8]) -> Result<Parsed> {
    let Some(mut rest) = lump.strip_prefix(MAGIC.as_slice()) else {
        return Err(Error::Malformed("magic"));
    };
    let header = match next_frame(&mut rest, MAX_MANIFEST) {
        Some(Ok(bytes)) => bytes,
        _ => return Err(Error::Malformed("manifest")),
    };
    let signed: Signed = decode(header, MAX_MANIFEST).map_err(|_| Error::Malformed("manifest"))?;
    let manifest: Manifest =
        decode(&signed.payload.0, MAX_MANIFEST).map_err(|_| Error::Malformed("manifest"))?;
    if manifest.format != FORMAT {
        return Err(Error::Incompatible(format!(
            "format {} is not {FORMAT}",
            manifest.format
        )));
    }
    if manifest.protocol != PROTOCOL || manifest.event_major != EVENT_MAJOR {
        return Err(Error::Incompatible(format!(
            "protocol {} with signed events {}.x is not {PROTOCOL} with {EVENT_MAJOR}.x",
            manifest.protocol, manifest.event_major
        )));
    }
    if manifest.chunks.len() > MAX_CHUNKS || manifest.incarnation.0.len() != 16 {
        return Err(Error::Malformed("manifest_bounds"));
    }
    verify(&manifest.origin_key()?, MANIFEST_DOMAIN, &signed)?;
    let manifest_hash: [u8; 32] = Sha256::digest(&signed.payload.0).into();
    let mut chunks = Vec::with_capacity(manifest.chunks.len());
    for expected in &manifest.chunks {
        let state = match next_frame(&mut rest, MAX_FRAME) {
            None => ChunkState::Missing,
            Some(Err(())) => {
                // A corrupt length prefix makes everything after it unlocatable.
                chunks.push(ChunkState::Corrupt);
                break;
            }
            Some(Ok(bytes)) => check_chunk(expected, bytes),
        };
        let missing = state == ChunkState::Missing;
        chunks.push(state);
        if missing {
            break;
        }
    }
    chunks.resize(manifest.chunks.len(), ChunkState::Missing);
    Ok(Parsed {
        manifest,
        manifest_hash,
        chunks,
    })
}

fn check_chunk(expected: &ChunkRef, bytes: &[u8]) -> ChunkState {
    if bytes.len() != expected.length as usize
        || Sha256::digest(bytes).as_slice() != expected.digest.0.as_slice()
    {
        return ChunkState::Corrupt;
    }
    let Ok(items) = decode::<Vec<Item>>(bytes, MAX_FRAME) else {
        return ChunkState::Corrupt;
    };
    if items.len() != expected.events as usize {
        return ChunkState::Corrupt;
    }
    // Courier-side integrity: every event must at least carry a valid signature and body.
    for item in &items {
        match codec::verify_signature(&item.envelope.0) {
            Ok(signed) if signed.check_body(&item.body.0).is_ok() => (),
            // Unknown future structures are left for the receiver to classify.
            Err(
                codec::Error::UnsupportedMajor(_)
                | codec::Error::UnsupportedMinor(_)
                | codec::Error::UnsupportedStructure
                | codec::Error::UnsupportedRole(_)
                | codec::Error::UnsupportedDependency(_),
            ) => (),
            _ => return ChunkState::Corrupt,
        }
    }
    ChunkState::Intact(items)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    pub bytes: Vec<u8>,
    pub dispatch: u64,
    pub events: u64,
    pub manifest_hash: [u8; 32],
}

/// Collects everything a peer lacks for its subscribed scopes (sender policy) into a signed lump
/// addressed to it. What the peer lacks comes from its last signed receipt; without one, the
/// whole accepted history of those scopes is included.
pub fn export(
    database: &mut Database,
    signer: &NodeSigner,
    feeds: &[Feed<'_>],
    destination: &[u8; 32],
    claimed_time: i64,
) -> Result<Exported> {
    database.write(Class::Content, 512 * 1024, |tx| {
        let peer = bbsbox_sync::peer(tx, destination)?.ok_or(SyncError::UnknownPeer)?;
        if !peer.enabled {
            return Err(SyncError::PeerDisabled.into());
        }
        let scopes: Vec<String> = subscriptions(tx, destination)?
            .into_iter()
            .filter(|resource| feed_for(feeds, resource).is_some())
            .collect();
        let mut chunks: Vec<Vec<Item>> = vec![];
        let mut current: Vec<Item> = vec![];
        let mut size = 0;
        for resource in &scopes {
            let feed = feed_for(feeds, resource).expect("filtered");
            let have = acknowledged(tx, destination, resource)?;
            let mut after = None;
            loop {
                let (positions, next) = inventory(tx, feed, resource, &have, after, PAGE)?;
                let mut ids: Vec<_> = positions.iter().map(|p| p.id).collect();
                while !ids.is_empty() {
                    let batch = items(tx, feeds, destination, &ids, CHUNK_BYTES)?;
                    if batch.is_empty() {
                        break;
                    }
                    for item in batch {
                        let id =
                            codec::EventId::from_bytes(Sha256::digest(&item.envelope.0).into());
                        ids.retain(|x| *x != id);
                        if size + item.len() > CHUNK_BYTES && !current.is_empty() {
                            chunks.push(std::mem::take(&mut current));
                            size = 0;
                        }
                        size += item.len();
                        current.push(item);
                    }
                }
                match next {
                    Some(cursor) => after = Some(cursor),
                    None => break,
                }
            }
        }
        if !current.is_empty() {
            chunks.push(current);
        }
        if chunks.len() > MAX_CHUNKS {
            return Err(Error::Malformed("too_many_chunks_for_one_lump"));
        }
        let encoded: Vec<Vec<u8>> = chunks
            .iter()
            .map(encode)
            .collect::<std::result::Result<_, _>>()?;
        let dispatch: i64 = tx.query_row(
            "SELECT coalesce(max(dispatch),0)+1 FROM pigeon_dispatches",
            [],
            |row| row.get(0),
        )?;
        let manifest = Manifest {
            format: FORMAT.into(),
            protocol: PROTOCOL.into(),
            event_major: EVENT_MAJOR,
            event_minor: EVENT_MINOR,
            origin: Bytes(signer.public().to_vec()),
            incarnation: Bytes(signer.incarnation().to_vec()),
            dispatch: dispatch as u64,
            claimed_time,
            destinations: vec![Bytes(destination.to_vec())],
            scopes,
            modules: feeds
                .iter()
                .map(|feed| ModuleVersion {
                    id: feed.module.id().into(),
                    version: feed.version,
                })
                .collect(),
            chunks: encoded
                .iter()
                .zip(&chunks)
                .map(|(bytes, items)| ChunkRef {
                    digest: Bytes(Sha256::digest(bytes).to_vec()),
                    length: bytes.len() as u32,
                    events: items.len() as u32,
                })
                .collect(),
        };
        let payload = encode(&manifest)?;
        let manifest_hash: [u8; 32] = Sha256::digest(&payload).into();
        let header = sign(signer, MANIFEST_DOMAIN, payload)?;
        let mut bytes = MAGIC.to_vec();
        frame(&mut bytes, &header);
        for chunk in &encoded {
            frame(&mut bytes, chunk);
        }
        tx.execute(
            "INSERT INTO pigeon_dispatches VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                dispatch,
                signer.incarnation().as_slice(),
                destination.as_slice(),
                manifest_hash.as_slice(),
                encoded.len() as i64,
                manifest.events() as i64,
                claimed_time
            ],
        )?;
        Ok(Exported {
            bytes,
            dispatch: dispatch as u64,
            events: manifest.events(),
            manifest_hash,
        })
    })
}

fn acknowledged(tx: &Transaction<'_>, node: &[u8; 32], resource: &str) -> Result<Summary> {
    let mut statement = tx
        .prepare("SELECT stream,sequence FROM pigeon_peer_summary WHERE node=?1 AND resource=?2")?;
    let rows = statement
        .query_map(params![node.as_slice(), resource], |row| {
            Ok((row.get::<_, [u8; 32]>(0)?, row.get::<_, i64>(1)? as u64))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LumpReport {
    pub stamp: String,
    pub manifest_hash: [u8; 32],
    pub chunks: usize,
    pub imported_now: usize,
    pub already_imported: usize,
    pub missing: usize,
    pub corrupt: usize,
    /// Feed modules skipped because this node runs another version.
    pub declined: Vec<String>,
    pub events: ImportReport,
    /// Every chunk has now been imported at this node (across all attempts).
    pub complete: bool,
}

/// Imports a lump delivered by a courier. The origin must be a pinned, enabled peer and this node
/// a declared destination. Only scopes both declared in the manifest and subscribed with the
/// origin are taken. Each chunk commits separately and is remembered, so an interrupted import
/// or a damaged copy can be completed later from another copy.
pub fn import(
    database: &mut Database,
    signer: &NodeSigner,
    feeds: &[Feed<'_>],
    lump: &[u8],
    local_time: i64,
) -> Result<LumpReport> {
    let parsed = parse(lump)?;
    let manifest = &parsed.manifest;
    let origin = manifest.origin_node()?;
    let here = *signer.id().bytes();
    let incarnation: [u8; 16] = manifest
        .incarnation
        .array()
        .ok_or(Error::Malformed("incarnation"))?;
    database.write(Class::Control, 64 * 1024, |tx| {
        let peer = bbsbox_sync::peer(tx, &origin)?.ok_or(SyncError::UnknownPeer)?;
        if !peer.enabled {
            return Err(SyncError::PeerDisabled.into());
        }
        if peer.public_key != manifest.origin_key()? {
            return Err(Error::BadSignature);
        }
        if !manifest.destinations.iter().any(|d| d.0 == here) {
            return Err(Error::NotAddressedHere);
        }
        let old: Option<Vec<u8>> = tx
            .query_row(
                "SELECT manifest_hash FROM pigeon_packages WHERE origin=?1 AND incarnation=?2 AND dispatch=?3",
                params![origin.as_slice(), incarnation.as_slice(), manifest.dispatch as i64],
                |row| row.get(0),
            )
            .optional()?;
        match old {
            Some(hash) if hash != parsed.manifest_hash => return Err(Error::StampReused),
            Some(_) => (),
            None => {
                tx.execute(
                    "INSERT INTO pigeon_packages VALUES(?1,?2,?3,?4,?5,?6)",
                    params![
                        origin.as_slice(),
                        incarnation.as_slice(),
                        manifest.dispatch as i64,
                        parsed.manifest_hash.as_slice(),
                        manifest.chunks.len() as i64,
                        local_time
                    ],
                )?;
            }
        }
        Ok::<_, Error>(())
    })?;
    let declined: Vec<String> = feeds
        .iter()
        .filter(|feed| {
            !manifest
                .modules
                .iter()
                .any(|m| m.id == feed.module.id() && m.version == feed.version)
        })
        .map(|feed| feed.module.id().to_owned())
        .collect();
    let mut report = LumpReport {
        stamp: parsed.stamp(),
        manifest_hash: parsed.manifest_hash,
        chunks: manifest.chunks.len(),
        declined: declined.clone(),
        ..Default::default()
    };
    let delivery = Delivery {
        source: bbsbox_sync::peer_source(&origin),
        transfer: format!("lump:{}", hex(&parsed.manifest_hash[..16])),
    };
    for (index, state) in parsed.chunks.iter().enumerate() {
        let done: bool = database.write(Class::Control, 64 * 1024, |tx| {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pigeon_chunks WHERE manifest_hash=?1 AND chunk=?2)",
                params![parsed.manifest_hash.as_slice(), index as i64],
                |row| row.get(0),
            )
            .map_err(SyncError::from)
        })?;
        if done {
            report.already_imported += 1;
            continue;
        }
        let items = match state {
            ChunkState::Missing => {
                report.missing += 1;
                continue;
            }
            ChunkState::Corrupt => {
                report.corrupt += 1;
                continue;
            }
            ChunkState::Intact(items) => items,
        };
        let bytes: usize = items.iter().map(Item::len).sum();
        let events = database.write(Class::Content, (bytes as u64) * 4 + 256 * 1024, |tx| {
            let allowed =
                |connection: &rusqlite::Connection, resource: &str| -> bbsbox_sync::Result<bool> {
                    Ok(manifest.scopes.iter().any(|s| s == resource)
                        && subscribed(connection, &origin, resource)?)
                };
            let events = bbsbox_sync::import(tx, feeds, &delivery, &allowed, &declined, items)?;
            tx.execute(
                "INSERT INTO pigeon_chunks VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    parsed.manifest_hash.as_slice(),
                    index as i64,
                    events.accepted,
                    events.duplicate,
                    events.staged,
                    events.rejected,
                    events.unsupported,
                    events.refused
                ],
            )?;
            bbsbox_sync::record_contact(tx, &origin, "pigeon", local_time, "lump imported")?;
            Ok::<_, Error>(events)
        })?;
        report.events.add(&events);
        report.imported_now += 1;
    }
    report.complete = report.already_imported + report.imported_now == report.chunks;
    Ok(report)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub format: String,
    /// Receiver node public key.
    pub receiver: Bytes,
    /// Origin node id and stamp of the lump this answers.
    pub origin: Bytes,
    pub incarnation: Bytes,
    pub dispatch: u64,
    pub manifest_hash: Bytes,
    pub chunks: u32,
    pub chunks_done: u32,
    pub events: ImportReport,
    /// Per scope, the receiver's accepted summary, so the next lump carries only what it lacks.
    pub have: Vec<(String, Vec<(Bytes, u64)>)>,
    /// Display only.
    pub claimed_time: i64,
}

/// Signs a receipt for an imported lump, for the courier to carry back to the origin. It records
/// results and reasons; a missing receipt leaves delivery unknown, not failed.
pub fn receipt(
    database: &mut Database,
    signer: &NodeSigner,
    feeds: &[Feed<'_>],
    lump: &[u8],
    claimed_time: i64,
) -> Result<Vec<u8>> {
    let parsed = parse(lump)?;
    let manifest = parsed.manifest;
    let origin = manifest.origin_node()?;
    let receipt = database.write(Class::Control, 64 * 1024, |tx| {
        let (chunks, done, sums): (i64, i64, [i64; 6]) = tx.query_row(
            "SELECT p.chunks,count(c.chunk),coalesce(sum(c.accepted),0),coalesce(sum(c.duplicate),0),coalesce(sum(c.staged),0),coalesce(sum(c.rejected),0),coalesce(sum(c.unsupported),0),coalesce(sum(c.refused),0) FROM pigeon_packages p LEFT JOIN pigeon_chunks c ON c.manifest_hash=p.manifest_hash WHERE p.manifest_hash=?1 GROUP BY p.manifest_hash",
            [parsed.manifest_hash.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?, [row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?])),
        ).optional()?.ok_or(Error::UnknownDispatch)?;
        let mut have = vec![];
        for resource in &manifest.scopes {
            if let Some(feed) = feed_for(feeds, resource)
                && subscribed(tx, &origin, resource)?
            {
                have.push((
                    resource.clone(),
                    summary(tx, feed, resource)?
                        .into_iter()
                        .map(|(stream, seq)| (Bytes(stream.to_vec()), seq))
                        .collect(),
                ));
            }
        }
        Ok::<_, Error>(Receipt {
            format: RECEIPT_FORMAT.into(),
            receiver: Bytes(signer.public().to_vec()),
            origin: Bytes(origin.to_vec()),
            incarnation: manifest.incarnation.clone(),
            dispatch: manifest.dispatch,
            manifest_hash: Bytes(parsed.manifest_hash.to_vec()),
            chunks: chunks as u32,
            chunks_done: done as u32,
            events: ImportReport {
                accepted: sums[0] as u32,
                duplicate: sums[1] as u32,
                staged: sums[2] as u32,
                rejected: sums[3] as u32,
                unsupported: sums[4] as u32,
                refused: sums[5] as u32,
            },
            have,
            claimed_time,
        })
    })?;
    sign(signer, RECEIPT_DOMAIN, encode(&receipt)?)
}

/// Reads a receipt without trusting it (courier view). The signature is checked against the
/// receiver key it names.
pub fn parse_receipt(bytes: &[u8]) -> Result<Receipt> {
    let signed: Signed = decode(bytes, MAX_RECEIPT).map_err(|_| Error::Malformed("receipt"))?;
    let receipt: Receipt =
        decode(&signed.payload.0, MAX_RECEIPT).map_err(|_| Error::Malformed("receipt"))?;
    if receipt.format != RECEIPT_FORMAT {
        return Err(Error::Incompatible(format!(
            "receipt format {}",
            receipt.format
        )));
    }
    let key = receipt
        .receiver
        .array()
        .ok_or(Error::Malformed("receiver"))?;
    verify(&key, RECEIPT_DOMAIN, &signed)?;
    Ok(receipt)
}

/// Origin side: applies a receipt carried back by a courier. The receiver must be the pinned
/// peer the lump was addressed to. Idempotent; the newest summary per stream wins.
pub fn apply_receipt(
    database: &mut Database,
    signer: &NodeSigner,
    bytes: &[u8],
    local_time: i64,
) -> Result<Receipt> {
    let receipt = parse_receipt(bytes)?;
    let receiver_key = receipt
        .receiver
        .array()
        .ok_or(Error::Malformed("receiver"))?;
    let receiver = node_id(&receiver_key)?;
    if receipt.origin.0 != signer.id().bytes() {
        return Err(Error::UnknownDispatch);
    }
    database.write(Class::Control, 128 * 1024, |tx| {
        let peer = bbsbox_sync::peer(tx, &receiver)?.ok_or(SyncError::UnknownPeer)?;
        if peer.public_key != receiver_key {
            return Err(Error::BadSignature);
        }
        let known: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pigeon_dispatches WHERE dispatch=?1 AND incarnation=?2 AND destination=?3 AND manifest_hash=?4)",
            params![receipt.dispatch as i64, receipt.incarnation.0, receiver.as_slice(), receipt.manifest_hash.0],
            |row| row.get(0),
        )?;
        if !known {
            return Err(Error::UnknownDispatch);
        }
        tx.execute(
            "INSERT INTO pigeon_receipts VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(receiver,dispatch) DO UPDATE SET chunks_done=max(chunks_done,excluded.chunks_done),complete=max(complete,excluded.complete),receipt=excluded.receipt,local_time=excluded.local_time",
            params![
                receiver.as_slice(),
                receipt.dispatch as i64,
                receipt.chunks_done,
                receipt.chunks_done == receipt.chunks,
                bytes,
                local_time
            ],
        )?;
        for (resource, have) in &receipt.have {
            for (stream, sequence) in have {
                let stream: [u8; 32] = stream.array().ok_or(Error::Malformed("stream"))?;
                let sequence = i64::try_from(*sequence).map_err(|_| Error::Malformed("sequence"))?;
                tx.execute(
                    "INSERT INTO pigeon_peer_summary VALUES(?1,?2,?3,?4) ON CONFLICT(node,resource,stream) DO UPDATE SET sequence=max(sequence,excluded.sequence)",
                    params![receiver.as_slice(), resource, stream.as_slice(), sequence],
                )?;
            }
        }
        bbsbox_sync::record_contact(tx, &receiver, "pigeon", local_time, "receipt returned")?;
        Ok(())
    })?;
    Ok(receipt)
}

/// Courier-facing summary as JSON (no database, no trust decisions).
pub fn describe(parsed: &Parsed) -> serde_json::Value {
    let manifest = &parsed.manifest;
    let count = |want: fn(&ChunkState) -> bool| parsed.chunks.iter().filter(|c| want(c)).count();
    serde_json::json!({
        "format": manifest.format,
        "stamp": parsed.stamp(),
        "origin_fingerprint": manifest.origin_key().ok().and_then(|k| bbsbox_sync::fingerprint(&k).ok()),
        "destinations": manifest.destinations.iter().map(|d| hex(&d.0)).collect::<Vec<_>>(),
        "scopes": manifest.scopes,
        "modules": manifest.modules.iter().map(|m| format!("{}@{}", m.id, m.version)).collect::<Vec<_>>(),
        "events": manifest.events(),
        "chunks": parsed.chunks.len(),
        "intact": count(|c| matches!(c, ChunkState::Intact(_))),
        "missing": count(|c| matches!(c, ChunkState::Missing)),
        "corrupt": count(|c| matches!(c, ChunkState::Corrupt)),
        "manifest_hash": hex(&parsed.manifest_hash),
        "claimed_time": manifest.claimed_time,
        "signature": "valid for the origin key named in the manifest",
    })
}
