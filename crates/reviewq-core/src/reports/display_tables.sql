CREATE TABLE display_entries (
    id INTEGER PRIMARY KEY,
    artifact_id TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK (length(sha256)=64),
    index_format INTEGER NOT NULL CHECK (index_format>0),
    published_at_ms INTEGER NOT NULL,
    span_count INTEGER NOT NULL CHECK (span_count BETWEEN 0 AND 512),
    byte_length INTEGER NOT NULL CHECK (byte_length BETWEEN 0 AND 1048576),
    scalar_length INTEGER NOT NULL CHECK (scalar_length BETWEEN 0 AND byte_length),
    utf16_length INTEGER NOT NULL CHECK (utf16_length BETWEEN scalar_length AND byte_length),
    fallback TEXT,
    checksum BLOB NOT NULL CHECK (length(checksum)=32),
    CHECK ((fallback IS NULL) = (span_count>0)),
    UNIQUE (artifact_id, sha256, index_format)
) STRICT;

CREATE TABLE display_spans (
    entry_id INTEGER NOT NULL REFERENCES display_entries(id) ON DELETE CASCADE,
    byte_start INTEGER NOT NULL CHECK (byte_start>=0),
    byte_end INTEGER NOT NULL CHECK (byte_end>byte_start),
    scalar_start INTEGER NOT NULL CHECK (scalar_start BETWEEN 0 AND byte_start),
    utf16_start INTEGER NOT NULL CHECK (utf16_start BETWEEN scalar_start AND byte_start),
    kind TEXT NOT NULL,
    heading_level INTEGER CHECK (heading_level BETWEEN 1 AND 6),
    lead_markdown TEXT CHECK (length(CAST(lead_markdown AS BLOB))<=1024),
    checksum BLOB NOT NULL CHECK (length(checksum)=32),
    CHECK ((kind='heading')=(heading_level IS NOT NULL)),
    PRIMARY KEY (entry_id, byte_start)
) STRICT, WITHOUT ROWID;
