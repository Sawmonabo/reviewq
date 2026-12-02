CREATE TABLE notification_native_failures (
    session_key TEXT PRIMARY KEY REFERENCES sessions(session_key),
    native_turn_id TEXT NOT NULL
) STRICT, WITHOUT ROWID;
