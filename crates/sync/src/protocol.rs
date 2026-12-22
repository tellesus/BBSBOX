// SPDX-License-Identifier: AGPL-3.0-or-later
//! Transport-independent, mutually authenticated exchange sessions.
//!
//! Every request is signed by the sending node key and names the pinned recipient key; every
//! response is signed by the recipient and binds the hash of the exact request it answers.
//! Sessions start with a `Hello` that advertises protocol, event-protocol and module versions plus
//! subscription scopes. Later requests carry the session id and a strictly increasing counter,
//! so a captured request cannot be replayed. A TLS/HTTPS adapter only moves these bytes; event
//! signatures stay authoritative.
use crate::{
    Bytes, Error, Feed, ImportReport, Item, MAX_CHUNK_BYTES, PAGE, Result, Summary,
    bytes::{decode, encode},
    enabled_peer, feed_for, import, inventory, items, known, peer_source, record_contact,
    subscribed, subscriptions, summary,
};
use bbsbox_event_codec::EventId;
use bbsbox_event_core::Delivery;
use bbsbox_identity::node::NodeSigner;
use bbsbox_storage::{Database, disk::Class};
use ed25519_dalek::{Signature, VerifyingKey};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

pub const PROTOCOL: &str = "bbsbox.sync/v1";
/// Signed-event protocol generation this node reads (C02 v1).
pub const EVENT_MAJOR: u16 = 1;
pub const EVENT_MINOR: u16 = 0;
pub const MAX_MESSAGE: usize = MAX_CHUNK_BYTES + 256 * 1024;
const MAX_SESSIONS: usize = 64;
const MAX_SCOPES: usize = 256;
const MAX_HAVE: usize = 4096;
const REQUEST_DOMAIN: &str = "bbsbox.sync/v1/request";
const RESPONSE_DOMAIN: &str = "bbsbox.sync/v1/response";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleVersion {
    pub id: String,
    pub version: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: String,
    pub event_major: u16,
    pub event_minor: u16,
    pub modules: Vec<ModuleVersion>,
    /// Resources this side is willing to exchange with the other side.
    pub scopes: Vec<String>,
}
impl Hello {
    pub fn new(feeds: &[Feed<'_>], scopes: Vec<String>) -> Self {
        Self {
            protocol: PROTOCOL.into(),
            event_major: EVENT_MAJOR,
            event_minor: EVENT_MINOR,
            modules: feeds
                .iter()
                .map(|feed| ModuleVersion {
                    id: feed.module.id().into(),
                    version: feed.version,
                })
                .collect(),
            scopes,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Negotiated {
    /// Resources both sides subscribe to with compatible feed versions.
    pub scopes: Vec<String>,
    /// Feed modules declined because the other side lacks them or runs another version.
    /// Other compatible streams continue.
    pub declined: Vec<String>,
}

/// Version and scope negotiation. An incompatible core protocol fails the whole session with an
/// understandable reason; an incompatible module declines only that module's resources.
pub fn negotiate(
    feeds: &[Feed<'_>],
    local_scopes: &[String],
    remote: &Hello,
) -> Result<Negotiated> {
    if remote.protocol != PROTOCOL {
        return Err(Error::Incompatible(format!(
            "exchange protocol {} is not {PROTOCOL}",
            remote.protocol
        )));
    }
    if remote.event_major != EVENT_MAJOR {
        return Err(Error::Incompatible(format!(
            "signed event protocol {}.x is not {EVENT_MAJOR}.x",
            remote.event_major
        )));
    }
    if remote.scopes.len() > MAX_SCOPES || remote.modules.len() > MAX_SCOPES {
        return Err(Error::Protocol("too_many_scopes"));
    }
    let declined: Vec<String> = feeds
        .iter()
        .filter(|feed| {
            !remote
                .modules
                .iter()
                .any(|m| m.id == feed.module.id() && m.version == feed.version)
        })
        .map(|feed| feed.module.id().to_owned())
        .collect();
    let scopes = local_scopes
        .iter()
        .filter(|resource| remote.scopes.contains(resource))
        .filter(|resource| {
            feed_for(feeds, resource)
                .is_some_and(|feed| !declined.iter().any(|d| d == feed.module.id()))
        })
        .cloned()
        .collect();
    Ok(Negotiated { scopes, declined })
}

type Have = Vec<(Bytes, u64)>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Hello(Hello),
    /// Accepted positions after `have`, resuming strictly after `after`.
    Inventory {
        resource: String,
        have: Have,
        after: Option<(Bytes, u64)>,
    },
    /// Explicit gap request by event id.
    Want {
        ids: Vec<Bytes>,
    },
    /// The responder's per-stream accepted summary, so the requester can push what it lacks.
    Summary {
        resource: String,
    },
    Deliver {
        items: Vec<Item>,
    },
    Bye,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Hello(Hello),
    Inventory {
        positions: Vec<(Bytes, u64, Bytes)>,
        next: Option<(Bytes, u64)>,
    },
    Items {
        items: Vec<Item>,
    },
    Summary {
        have: Have,
    },
    Delivered {
        report: ImportReport,
    },
    Refused {
        reason: String,
    },
    Bye,
}

#[derive(Serialize, Deserialize)]
struct RequestFrame {
    sender: Bytes,
    recipient: Bytes,
    session: Option<Bytes>,
    counter: u64,
    nonce: Bytes,
    body: Request,
}
#[derive(Serialize, Deserialize)]
struct ResponseFrame {
    session: Bytes,
    counter: u64,
    request: Bytes,
    body: Response,
}
#[derive(Serialize, Deserialize)]
struct Signed {
    payload: Bytes,
    signature: Bytes,
}

fn signing_input(domain: &str, payload: &[u8]) -> Result<Vec<u8>> {
    encode(&(domain, Bytes(payload.to_vec())))
}
fn sign(signer: &NodeSigner, domain: &str, payload: Vec<u8>) -> Result<Vec<u8>> {
    let signature = signer
        .sign_current(signer.incarnation(), &signing_input(domain, &payload)?)
        .map_err(|_| Error::Protocol("signer_unavailable"))?;
    encode(&Signed {
        payload: Bytes(payload),
        signature: Bytes(signature.to_vec()),
    })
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
fn summary_wire(summary: &Summary) -> Have {
    summary
        .iter()
        .map(|(stream, seq)| (Bytes(stream.to_vec()), *seq))
        .collect()
}
fn summary_from_wire(have: &Have) -> Result<Summary> {
    if have.len() > MAX_HAVE {
        return Err(Error::Protocol("summary_too_large"));
    }
    have.iter()
        .map(|(stream, seq)| Ok((stream.array().ok_or(Error::Protocol("stream"))?, *seq)))
        .collect()
}
fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    OsRng.fill_bytes(&mut out);
    out
}
fn growth(bytes: usize) -> u64 {
    (bytes as u64).saturating_mul(4) + 256 * 1024
}

struct Session {
    peer: [u8; 32],
    counter: u64,
    negotiated: Negotiated,
}

/// Answers authenticated requests from pinned, enabled peers.
pub struct Server {
    public: [u8; 32],
    sessions: Mutex<HashMap<[u8; 16], Session>>,
}

impl Server {
    pub fn new(signer: &NodeSigner) -> Self {
        Self {
            public: signer.public(),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Handles one request. An unauthenticated request returns `Err` (the transport answers it
    /// without a signed body); an authenticated one always gets a signed response, possibly
    /// `Refused` with a reason.
    pub fn handle(
        &self,
        database: &mut Database,
        signer: &NodeSigner,
        feeds: &[Feed<'_>],
        request: &[u8],
        local_time: i64,
    ) -> Result<Vec<u8>> {
        if signer.public() != self.public {
            return Err(Error::Protocol("wrong_signer"));
        }
        let signed: Signed = decode(request, MAX_MESSAGE)?;
        let frame: RequestFrame = decode(&signed.payload.0, MAX_MESSAGE)?;
        if frame.recipient.array::<32>() != Some(self.public) {
            return Err(Error::Protocol("wrong_recipient"));
        }
        let sender: [u8; 32] = frame.sender.array().ok_or(Error::Protocol("sender"))?;
        let peer = database.write(Class::Control, 64 * 1024, |tx| {
            crate::peer_by_key(tx, &sender)
        })?;
        let peer = peer.ok_or(Error::UnknownPeer)?;
        verify(&peer.public_key, REQUEST_DOMAIN, &signed)?;
        if !peer.enabled {
            return Err(Error::PeerDisabled);
        }
        let request_hash = Bytes(Sha256::digest(&signed.payload.0).to_vec());
        let (session, body) = match (&frame.session, frame.counter, frame.body) {
            (None, 0, Request::Hello(hello)) => {
                let local = database.write(Class::Control, 64 * 1024, |tx| {
                    subscriptions(tx, &peer.node)
                })?;
                let id = random::<16>();
                let reply = match negotiate(feeds, &local, &hello) {
                    Ok(negotiated) => {
                        let mut sessions = self.sessions.lock().expect("sessions");
                        if sessions.len() >= MAX_SESSIONS {
                            sessions.retain(|_, s| s.peer != peer.node);
                            if sessions.len() >= MAX_SESSIONS {
                                sessions.clear();
                            }
                        }
                        sessions.insert(
                            id,
                            Session {
                                peer: peer.node,
                                counter: 1,
                                negotiated,
                            },
                        );
                        Response::Hello(Hello::new(feeds, local))
                    }
                    Err(error) => Response::Refused {
                        reason: error.to_string(),
                    },
                };
                (id, reply)
            }
            (Some(id), counter, body) => {
                let id: [u8; 16] = id.array().ok_or(Error::Protocol("session"))?;
                let negotiated = {
                    let mut sessions = self.sessions.lock().expect("sessions");
                    let session = sessions
                        .get_mut(&id)
                        .ok_or(Error::Protocol("unknown_session"))?;
                    if session.peer != peer.node || session.counter != counter {
                        return Err(Error::Protocol("replayed_or_reordered_request"));
                    }
                    session.counter += 1;
                    session.negotiated.clone()
                };
                let reply =
                    match self.answer(database, feeds, &peer.node, &negotiated, body, local_time) {
                        Ok(reply) => reply,
                        Err(Error::Refused(reason)) => Response::Refused { reason },
                        Err(error) => return Err(error),
                    };
                if reply == Response::Bye {
                    self.sessions.lock().expect("sessions").remove(&id);
                }
                (id, reply)
            }
            _ => return Err(Error::Protocol("invalid_session_start")),
        };
        let response = ResponseFrame {
            session: Bytes(session.to_vec()),
            counter: frame.counter,
            request: request_hash,
            body,
        };
        sign(signer, RESPONSE_DOMAIN, encode(&response)?)
    }

    fn answer(
        &self,
        database: &mut Database,
        feeds: &[Feed<'_>],
        peer: &[u8; 32],
        negotiated: &Negotiated,
        body: Request,
        local_time: i64,
    ) -> Result<Response> {
        let in_scope = |resource: &str| -> Result<()> {
            if negotiated.scopes.iter().any(|s| s == resource) {
                Ok(())
            } else {
                Err(Error::Refused(format!(
                    "{resource} is not exchanged with this peer"
                )))
            }
        };
        Ok(match body {
            Request::Hello(_) => return Err(Error::Protocol("duplicate_hello")),
            Request::Inventory {
                resource,
                have,
                after,
            } => {
                in_scope(&resource)?;
                let have = summary_from_wire(&have)?;
                let after = after
                    .map(|(stream, seq)| {
                        Ok::<_, Error>((stream.array().ok_or(Error::Protocol("stream"))?, seq))
                    })
                    .transpose()?;
                let feed = feed_for(feeds, &resource).ok_or(Error::Protocol("feed"))?;
                let (positions, next) = database.write(Class::Control, 64 * 1024, |tx| {
                    if !subscribed(tx, peer, &resource)? {
                        return Err(Error::Refused("unsubscribed".into()));
                    }
                    inventory(tx, feed, &resource, &have, after, PAGE)
                })?;
                Response::Inventory {
                    positions: positions
                        .into_iter()
                        .map(|p| {
                            (
                                Bytes(p.stream.to_vec()),
                                p.sequence,
                                Bytes(p.id.bytes().to_vec()),
                            )
                        })
                        .collect(),
                    next: next.map(|(stream, seq)| (Bytes(stream.to_vec()), seq)),
                }
            }
            Request::Want { ids } => {
                if ids.len() > PAGE {
                    return Err(Error::Protocol("too_many_ids"));
                }
                let ids = ids
                    .iter()
                    .map(|id| {
                        id.array()
                            .map(EventId::from_bytes)
                            .ok_or(Error::Protocol("id"))
                    })
                    .collect::<Result<Vec<_>>>()?;
                let items = database.write(Class::Control, 64 * 1024, |tx| {
                    items(tx, feeds, peer, &ids, MAX_CHUNK_BYTES)
                })?;
                Response::Items {
                    items: items
                        .into_iter()
                        .filter(|item| {
                            bbsbox_event_codec::verify_signature(&item.envelope.0).is_ok_and(|s| {
                                negotiated.scopes.contains(&s.claims().scope.resource)
                            })
                        })
                        .collect(),
                }
            }
            Request::Summary { resource } => {
                in_scope(&resource)?;
                let feed = feed_for(feeds, &resource).ok_or(Error::Protocol("feed"))?;
                let have =
                    database.write(Class::Control, 64 * 1024, |tx| summary(tx, feed, &resource))?;
                Response::Summary {
                    have: summary_wire(&have),
                }
            }
            Request::Deliver { items } => {
                let bytes: usize = items.iter().map(Item::len).sum();
                if items.len() > PAGE || bytes > MAX_CHUNK_BYTES {
                    return Err(Error::Protocol("delivery_too_large"));
                }
                let delivery = Delivery {
                    source: peer_source(peer),
                    transfer: "sync:push".into(),
                };
                let scopes = negotiated.scopes.clone();
                let report = database.write(Class::Content, growth(bytes), |tx| {
                    let allowed =
                        |connection: &rusqlite::Connection, resource: &str| -> Result<bool> {
                            Ok(scopes.iter().any(|s| s == resource)
                                && subscribed(connection, peer, resource)?)
                        };
                    let report =
                        import(tx, feeds, &delivery, &allowed, &negotiated.declined, &items)?;
                    record_contact(tx, peer, "online", local_time, "received push")?;
                    Ok::<_, Error>(report)
                })?;
                Response::Delivered { report }
            }
            Request::Bye => Response::Bye,
        })
    }
}

/// Moves opaque request bytes to the peer and returns its response bytes.
pub trait Transport {
    fn call(&mut self, request: Vec<u8>) -> std::result::Result<Vec<u8>, String>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExchangeReport {
    pub negotiated: Negotiated,
    pub pulled: ImportReport,
    pub pushed: ImportReport,
}

struct Client<'a> {
    signer: &'a NodeSigner,
    peer_public: [u8; 32],
    transport: &'a mut dyn Transport,
    session: Option<[u8; 16]>,
    counter: u64,
}
impl Client<'_> {
    fn call(&mut self, body: Request) -> Result<Response> {
        let frame = RequestFrame {
            sender: Bytes(self.signer.public().to_vec()),
            recipient: Bytes(self.peer_public.to_vec()),
            session: self.session.map(|s| Bytes(s.to_vec())),
            counter: self.counter,
            nonce: Bytes(random::<16>().to_vec()),
            body,
        };
        let payload = encode(&frame)?;
        let request_hash = Sha256::digest(&payload).to_vec();
        let request = sign(self.signer, REQUEST_DOMAIN, payload)?;
        let response = self.transport.call(request).map_err(Error::Transport)?;
        let signed: Signed = decode(&response, MAX_MESSAGE)?;
        verify(&self.peer_public, RESPONSE_DOMAIN, &signed)?;
        let frame: ResponseFrame = decode(&signed.payload.0, MAX_MESSAGE)?;
        if frame.request.0 != request_hash || frame.counter != self.counter {
            return Err(Error::Protocol("response_does_not_match_request"));
        }
        let session: [u8; 16] = frame.session.array().ok_or(Error::Protocol("session"))?;
        if self.session.is_some_and(|s| s != session) {
            return Err(Error::Protocol("session_changed"));
        }
        self.session = Some(session);
        self.counter += 1;
        match frame.body {
            Response::Refused { reason } if reason.starts_with("peer is incompatible") => {
                Err(Error::Incompatible(reason))
            }
            Response::Refused { reason } => Err(Error::Refused(reason)),
            body => Ok(body),
        }
    }
}

/// Short write turns on the node database for an exchange. The exchange never holds a turn
/// across a network call, so a running node keeps serving its users (and can answer the same peer)
/// while it dials. Each turn also receives the node's compiled feeds.
pub trait Store {
    fn turn<T: Send + 'static>(&mut self, work: Turn<T>) -> Result<T>;
}
pub type Turn<T> = Box<dyn FnOnce(&mut Database, &[Feed<'_>]) -> Result<T> + Send>;

/// Direct access for a caller that already owns the database (cold commands and tests).
pub struct Direct<'d, 'f> {
    pub database: &'d mut Database,
    pub feeds: &'f [Feed<'f>],
}
impl Store for Direct<'_, '_> {
    fn turn<T: Send + 'static>(&mut self, work: Turn<T>) -> Result<T> {
        work(self.database, self.feeds)
    }
}

fn control<S: Store + ?Sized, T: Send + 'static>(
    store: &mut S,
    work: impl FnOnce(&rusqlite::Transaction<'_>, &[Feed<'_>]) -> Result<T> + Send + 'static,
) -> Result<T> {
    store.turn(Box::new(move |database, feeds| {
        database.write(Class::Control, 64 * 1024, |tx| work(tx, feeds))
    }))
}

/// Runs one full two-way exchange with a pinned peer: handshake, then for every negotiated
/// resource pull (inventory → want → import) and push (summary → deliver). Each imported chunk
/// commits separately, so an interrupted exchange keeps its progress and a rerun resumes.
pub fn exchange(
    database: &mut Database,
    signer: &NodeSigner,
    feeds: &[Feed<'_>],
    peer_node: &[u8; 32],
    transport: &mut dyn Transport,
    local_time: i64,
) -> Result<ExchangeReport> {
    exchange_with(
        &mut Direct { database, feeds },
        signer,
        feeds,
        peer_node,
        transport,
        local_time,
    )
}

/// [`exchange`] over any [`Store`]. `feeds` here only advertises module versions and maps
/// resources to feeds; database work uses the feeds each turn receives.
pub fn exchange_with<S: Store + ?Sized>(
    store: &mut S,
    signer: &NodeSigner,
    feeds: &[Feed<'_>],
    peer_node: &[u8; 32],
    transport: &mut dyn Transport,
    local_time: i64,
) -> Result<ExchangeReport> {
    let node = *peer_node;
    let (peer, local) = control(store, move |tx, _| {
        let peer = enabled_peer(tx, &node)?;
        let local = subscriptions(tx, &node)?;
        Ok((peer, local))
    })?;
    let mut client = Client {
        signer,
        peer_public: peer.public_key,
        transport,
        session: None,
        counter: 0,
    };
    let Response::Hello(remote) = client.call(Request::Hello(Hello::new(feeds, local.clone())))?
    else {
        return Err(Error::Protocol("expected_hello"));
    };
    let negotiated = negotiate(feeds, &local, &remote)?;
    let mut report = ExchangeReport {
        negotiated: negotiated.clone(),
        ..Default::default()
    };
    let delivery = Delivery {
        source: crate::peer_source(&peer.node),
        transfer: "sync:pull".into(),
    };
    for resource in &negotiated.scopes {
        feed_for(feeds, resource).ok_or(Error::Protocol("feed"))?;
        // Pull what we lack.
        let r = resource.clone();
        let have = control(store, move |tx, feeds| {
            summary(tx, feed_for(feeds, &r).ok_or(Error::Protocol("feed"))?, &r)
        })?;
        let mut after = None;
        loop {
            let Response::Inventory { positions, next } = client.call(Request::Inventory {
                resource: resource.clone(),
                have: summary_wire(&have),
                after: after.clone(),
            })?
            else {
                return Err(Error::Protocol("expected_inventory"));
            };
            if positions.len() > PAGE {
                return Err(Error::Protocol("inventory_too_large"));
            }
            let mut wanted = control(store, move |tx, _| {
                let mut out = Vec::new();
                for (_, _, id) in &positions {
                    let id = EventId::from_bytes(id.array().ok_or(Error::Protocol("id"))?);
                    if !known(tx, &id)? {
                        out.push(id);
                    }
                }
                Ok(out)
            })?;
            while !wanted.is_empty() {
                let Response::Items { items } = client.call(Request::Want {
                    ids: wanted.iter().map(|id| Bytes(id.bytes().to_vec())).collect(),
                })?
                else {
                    return Err(Error::Protocol("expected_items"));
                };
                if items.is_empty() {
                    break; // The peer withdrew them (policy change); try again next exchange.
                }
                let bytes: usize = items.iter().map(Item::len).sum();
                if bytes > MAX_CHUNK_BYTES {
                    return Err(Error::Protocol("chunk_too_large"));
                }
                let got: Vec<EventId> = items
                    .iter()
                    .map(|item| EventId::from_bytes(Sha256::digest(&item.envelope.0).into()))
                    .collect();
                let (r, d, declined, node) = (
                    resource.clone(),
                    delivery.clone(),
                    negotiated.declined.clone(),
                    peer.node,
                );
                let pulled = store.turn(Box::new(move |database, feeds| {
                    database.write(Class::Content, growth(bytes), |tx| {
                        let allowed =
                            |connection: &rusqlite::Connection, x: &str| -> Result<bool> {
                                Ok(x == r && subscribed(connection, &node, x)?)
                            };
                        import(tx, feeds, &d, &allowed, &declined, &items)
                    })
                }))?;
                report.pulled.add(&pulled);
                wanted.retain(|id| !got.contains(id));
            }
            match next {
                Some(cursor) => after = Some(cursor),
                None => break,
            }
        }
        // Push what they lack.
        let Response::Summary { have } = client.call(Request::Summary {
            resource: resource.clone(),
        })?
        else {
            return Err(Error::Protocol("expected_summary"));
        };
        let theirs = summary_from_wire(&have)?;
        let mut after = None;
        loop {
            let (r, t) = (resource.clone(), theirs.clone());
            let (positions, next) = control(store, move |tx, feeds| {
                let feed = feed_for(feeds, &r).ok_or(Error::Protocol("feed"))?;
                inventory(tx, feed, &r, &t, after, PAGE)
            })?;
            let mut ids: Vec<EventId> = positions.iter().map(|p| p.id).collect();
            while !ids.is_empty() {
                let (wanted, node) = (ids.clone(), peer.node);
                let batch = control(store, move |tx, feeds| {
                    items(tx, feeds, &node, &wanted, MAX_CHUNK_BYTES)
                })?;
                if batch.is_empty() {
                    break;
                }
                let sent: Vec<EventId> = batch
                    .iter()
                    .map(|item| EventId::from_bytes(Sha256::digest(&item.envelope.0).into()))
                    .collect();
                let Response::Delivered { report: pushed } =
                    client.call(Request::Deliver { items: batch })?
                else {
                    return Err(Error::Protocol("expected_delivered"));
                };
                report.pushed.add(&pushed);
                ids.retain(|id| !sent.contains(id));
            }
            match next {
                Some(cursor) => after = Some(cursor),
                None => break,
            }
        }
    }
    client.call(Request::Bye)?;
    let node = peer.node;
    control(store, move |tx, _| {
        record_contact(tx, &node, "online", local_time, "exchanged")
    })?;
    Ok(report)
}
