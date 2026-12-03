-- Publishes nothing.

CREATE TABLE claude_plugin_sessions (
    session_key TEXT PRIMARY KEY REFERENCES sessions(session_key),
    permission_turn_id TEXT,
    permission_step INTEGER,
    -- A permission prompt that arrived while presence was neither live nor gone, which the
    -- next report binds to the turn and step that report names.
    permission_unbound INTEGER NOT NULL DEFAULT 0 CHECK (permission_unbound IN (0,1)),
    latest_prompt_manual INTEGER NOT NULL CHECK (latest_prompt_manual IN (0,1)),
    -- The process hosting this generation, as its heartbeats name it, since the first report
    -- that named it; trusted once a report at least 5 seconds later named the same process.
    host_pid INTEGER CHECK (host_pid > 0),
    host_start INTEGER CHECK (host_start >= 0),
    host_boot TEXT CHECK (length(CAST(host_boot AS BLOB)) BETWEEN 1 AND 64),
    host_namespace TEXT CHECK (length(CAST(host_namespace AS BLOB)) BETWEEN 1 AND 64),
    host_since_ms INTEGER,
    trust_state TEXT NOT NULL DEFAULT 'untrusted' CHECK (trust_state IN ('untrusted','trusted')),
    -- The SHA-256 of the proof this generation's first report carried; every later report of
    -- the generation and every plugin request of the session must carry the same proof.
    proof_sha256 BLOB NOT NULL CHECK (length(proof_sha256) = 32),
    CHECK ((host_pid IS NULL) = (host_start IS NULL) AND (host_pid IS NULL) = (host_boot IS NULL)
       AND (host_pid IS NULL) = (host_namespace IS NULL) AND (host_pid IS NULL) = (host_since_ms IS NULL)),
    CHECK (trust_state = 'untrusted' OR host_pid IS NOT NULL)
) STRICT, WITHOUT ROWID;
