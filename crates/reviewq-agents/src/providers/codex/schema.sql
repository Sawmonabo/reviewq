-- Publishes nothing.

-- One row once Codex's stop hook has reported on this installation.
CREATE TABLE codex_stop_hook_reported (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1)
) STRICT;

-- What Codex's attention poll keeps of one session: where its next page of subagents starts,
-- and the failed turn it already reported. A session has a row once either is first stored.
CREATE TABLE codex_session_polls (
    session_key TEXT PRIMARY KEY REFERENCES sessions(session_key),
    subagent_cursor TEXT CHECK (length(CAST(subagent_cursor AS BLOB)) BETWEEN 1 AND 4096),
    subagents_archived INTEGER CHECK (subagents_archived IN (0,1)),
    failed_turn_id TEXT,
    CHECK ((subagent_cursor IS NULL) = (subagents_archived IS NULL))
) STRICT, WITHOUT ROWID;
