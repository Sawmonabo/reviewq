-- The one key that seals page cursors. Core writes it once, at the first start, and reads it at
-- each start, so a cursor handed out before a restart still opens after it.
CREATE TABLE cursor_key (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    key BLOB NOT NULL CHECK (length(key) = 32)
) STRICT;
