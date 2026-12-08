-- SPDX-License-Identifier: AGPL-3.0-or-later
-- M15 node-local exchange policy. Peers are pinned by node public key; nothing here is a grant of
-- forum membership or authorship authority.
CREATE TABLE sync_peers (
    node BLOB PRIMARY KEY CHECK(length(node)=32),
    public_key BLOB NOT NULL UNIQUE CHECK(length(public_key)=32),
    label TEXT NOT NULL CHECK(length(label) BETWEEN 1 AND 64),
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
    added_at INTEGER NOT NULL
) STRICT;
-- One row means this resource is exchanged with this peer, in both directions, from now on.
CREATE TABLE sync_subscriptions (
    node BLOB NOT NULL REFERENCES sync_peers(node) ON DELETE CASCADE,
    resource TEXT NOT NULL,
    PRIMARY KEY(node, resource)
) STRICT;
-- Last-contact evidence. The time is this node's local clock reading and is display data only.
CREATE TABLE sync_contacts (
    node BLOB PRIMARY KEY REFERENCES sync_peers(node) ON DELETE CASCADE,
    via TEXT NOT NULL,
    local_time INTEGER NOT NULL,
    outcome TEXT NOT NULL
) STRICT;
