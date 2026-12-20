CREATE TABLE events (
    relay_id INTEGER PRIMARY KEY CHECK(relay_id > 0),
    source TEXT NOT NULL CHECK(length(source) BETWEEN 1 AND 64),
    event_type TEXT NOT NULL CHECK(length(event_type) BETWEEN 1 AND 256),
    received_at_ms INTEGER NOT NULL CHECK(received_at_ms >= 0),
    payload_json TEXT NOT NULL CHECK(json_valid(payload_json) AND json_type(payload_json) = 'object'),
    r2_keys_json TEXT NOT NULL CHECK(json_valid(r2_keys_json) AND json_type(r2_keys_json) = 'array'),
    ingested_at_ms INTEGER NOT NULL CHECK(ingested_at_ms >= 0),
    relay_acked_at_ms INTEGER CHECK(relay_acked_at_ms >= 0)
) STRICT;
CREATE INDEX events_source ON events(source, relay_id);
CREATE INDEX events_unacked ON events(relay_id) WHERE relay_acked_at_ms IS NULL;
CREATE TABLE media (
    key TEXT PRIMARY KEY CHECK(length(key) BETWEEN 1 AND 1024),
    relay_event_id INTEGER NOT NULL REFERENCES events(relay_id),
    path TEXT NOT NULL UNIQUE CHECK(length(path) BETWEEN 1 AND 1024),
    size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 20971520),
    sha256 TEXT NOT NULL CHECK(length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    content_type TEXT NOT NULL CHECK(length(content_type) BETWEEN 1 AND 256),
    etag TEXT CHECK(length(etag) <= 256),
    downloaded_at_ms INTEGER NOT NULL CHECK(downloaded_at_ms >= 0)
) STRICT;
CREATE INDEX media_event ON media(relay_event_id);
CREATE TABLE cursor (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    after_id INTEGER NOT NULL CHECK(after_id >= 0),
    updated_at_ms INTEGER NOT NULL CHECK(updated_at_ms >= 0)
) STRICT;
INSERT INTO cursor(id, after_id, updated_at_ms) VALUES (1, 0, 0);
