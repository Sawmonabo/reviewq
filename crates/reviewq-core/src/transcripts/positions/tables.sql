CREATE TABLE transcript_position_files (
    file INTEGER PRIMARY KEY,
    session_key TEXT NOT NULL REFERENCES sessions(session_key) ON DELETE CASCADE,
    generation TEXT NOT NULL CHECK (length(generation) BETWEEN 1 AND 512),
    UNIQUE (session_key, generation)
) STRICT;

CREATE TABLE transcript_position_ranges (
    file INTEGER NOT NULL REFERENCES transcript_position_files(file) ON DELETE CASCADE,
    start_offset INTEGER NOT NULL CHECK (start_offset >= 0),
    end_offset INTEGER NOT NULL CHECK (end_offset > start_offset),
    end_witness BLOB NOT NULL CHECK (length(end_witness) = 32),
    PRIMARY KEY (file, start_offset)
) STRICT, WITHOUT ROWID;

CREATE TABLE transcript_positions (
    file INTEGER NOT NULL REFERENCES transcript_position_files(file) ON DELETE CASCADE,
    mark INTEGER NOT NULL CHECK (mark IN (1, 2)),
    key TEXT NOT NULL CHECK (length(key) <= 512),
    offset INTEGER NOT NULL CHECK (offset >= 0),
    PRIMARY KEY (file, mark, key, offset)
) STRICT, WITHOUT ROWID;
