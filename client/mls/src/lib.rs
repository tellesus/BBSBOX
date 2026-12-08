// SPDX-License-Identifier: AGPL-3.0-or-later
//! Client-side MLS (RFC 9420) integration for private forums.
//!
//! Today this crate holds only the M00 OpenMLS feasibility fixtures in
//! `tests/async_groups.rs`: three disconnected clients, missing commits,
//! removal, retention, encrypted snapshots and recovery guards. They moved
//! here from `spikes/m00/mls`; the crate keeps its own lockfile for now
//! (see `client/README.md`).
//! The production client adapter (durable MLS state in the client vault,
//! binding to `bbsbox-private-forum` governance) belongs here as M13 lands.
//! No HTTP endpoint, production credentials or transport live in this crate.
