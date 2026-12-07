-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Selected shared public boards. Rows are a rebuildable projection of accepted signed events.
CREATE TABLE discussions_shared_entries (
    id BLOB PRIMARY KEY CHECK(length(id)=32),
    resource TEXT NOT NULL,
    origin BLOB NOT NULL CHECK(length(origin)=32),
    board TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('board','thread','reply')),
    node BLOB NOT NULL CHECK(length(node)=32),
    author BLOB NOT NULL CHECK(length(author)=16),
    username TEXT NOT NULL,
    thread BLOB CHECK(length(thread)=32),
    parent BLOB CHECK(length(parent)=32),
    title TEXT,
    body TEXT,
    created_at INTEGER NOT NULL,
    stream BLOB NOT NULL CHECK(length(stream)=32),
    CHECK((kind='board' AND thread IS NULL AND parent IS NULL AND title IS NOT NULL AND body IS NULL)
       OR (kind='thread' AND thread=id AND parent IS NULL AND title IS NOT NULL AND body IS NOT NULL)
       OR (kind='reply' AND thread IS NOT NULL AND parent IS NOT NULL AND title IS NULL AND body IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX discussions_shared_board ON discussions_shared_entries(resource) WHERE kind='board';
CREATE INDEX discussions_shared_by_resource ON discussions_shared_entries(resource,created_at,id);
CREATE INDEX discussions_shared_by_stream ON discussions_shared_entries(stream);
CREATE TABLE discussions_shared_quarantined (resource TEXT PRIMARY KEY) STRICT;
