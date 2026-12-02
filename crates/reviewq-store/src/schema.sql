-- Publishes for reads by other owners: mutation_receipts (sessions reads it with messages).
CREATE TABLE store_meta (singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    store_id TEXT NOT NULL,
    event_head INTEGER NOT NULL DEFAULT 0 CHECK (event_head >= 0),
    event_floor INTEGER NOT NULL DEFAULT 0 CHECK (event_floor BETWEEN 0 AND event_head)) STRICT;
CREATE TABLE events (cursor INTEGER PRIMARY KEY CHECK (cursor > 0),
    resources TEXT NOT NULL) STRICT;
CREATE TABLE mutation_receipts (
    actor_key BLOB NOT NULL CHECK (length(actor_key) = 32),
    operation TEXT NOT NULL CHECK (operation <> ''),
    submission_id TEXT NOT NULL,
    request_digest BLOB NOT NULL CHECK (length(request_digest) = 32),
    PRIMARY KEY (actor_key, operation, submission_id)) STRICT, WITHOUT ROWID;
