-- SPDX-License-Identifier: AGPL-3.0-or-later
-- M16 public slices A–B: file-based Pigeon lumps. Credit/attribution (slice C) is not here yet.
-- Origin side: every lump this node signed. (incarnation, dispatch) is never reused.
CREATE TABLE pigeon_dispatches (
    dispatch INTEGER PRIMARY KEY CHECK(dispatch > 0),
    incarnation BLOB NOT NULL CHECK(length(incarnation)=16),
    destination BLOB NOT NULL CHECK(length(destination)=32),
    manifest_hash BLOB NOT NULL UNIQUE CHECK(length(manifest_hash)=32),
    chunks INTEGER NOT NULL,
    events INTEGER NOT NULL,
    local_time INTEGER NOT NULL
) STRICT;
-- Origin side: signed receipts carried back, and what each peer reported holding.
CREATE TABLE pigeon_receipts (
    receiver BLOB NOT NULL CHECK(length(receiver)=32),
    dispatch INTEGER NOT NULL REFERENCES pigeon_dispatches(dispatch),
    chunks_done INTEGER NOT NULL,
    complete INTEGER NOT NULL CHECK(complete IN (0,1)),
    receipt BLOB NOT NULL,
    local_time INTEGER NOT NULL,
    PRIMARY KEY(receiver, dispatch)
) STRICT;
CREATE TABLE pigeon_peer_summary (
    node BLOB NOT NULL CHECK(length(node)=32),
    resource TEXT NOT NULL,
    stream BLOB NOT NULL CHECK(length(stream)=32),
    sequence INTEGER NOT NULL,
    PRIMARY KEY(node, resource, stream)
) STRICT;
-- Receiver side: package identity and per-chunk progress, so interrupted imports resume.
CREATE TABLE pigeon_packages (
    origin BLOB NOT NULL CHECK(length(origin)=32),
    incarnation BLOB NOT NULL CHECK(length(incarnation)=16),
    dispatch INTEGER NOT NULL,
    manifest_hash BLOB NOT NULL CHECK(length(manifest_hash)=32),
    chunks INTEGER NOT NULL,
    local_time INTEGER NOT NULL,
    PRIMARY KEY(origin, incarnation, dispatch)
) STRICT;
CREATE TABLE pigeon_chunks (
    manifest_hash BLOB NOT NULL CHECK(length(manifest_hash)=32),
    chunk INTEGER NOT NULL,
    accepted INTEGER NOT NULL,
    duplicate INTEGER NOT NULL,
    staged INTEGER NOT NULL,
    rejected INTEGER NOT NULL,
    unsupported INTEGER NOT NULL,
    refused INTEGER NOT NULL,
    PRIMARY KEY(manifest_hash, chunk)
) STRICT;
