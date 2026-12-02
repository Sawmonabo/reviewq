CREATE TABLE actions (
    action_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    lead_session_key TEXT NOT NULL,
    native_turn_id TEXT NOT NULL,
    native_call_id TEXT NOT NULL,
    request_entry_id TEXT NOT NULL,
    source_generation TEXT NOT NULL,
    source_position INTEGER NOT NULL CHECK (source_position >= 0),
    settings_revision INTEGER NOT NULL CHECK (settings_revision >= 0),
    declaration_sha256 TEXT NOT NULL CHECK (length(declaration_sha256) = 64),
    reviewed_sha TEXT NOT NULL CHECK (length(reviewed_sha) IN (40, 64)),
    authenticated_actor_id TEXT NOT NULL,
    intent TEXT NOT NULL CHECK (intent IN ('comments', 'approval', 'both', 'cancel')),
    state TEXT NOT NULL CHECK (state IN ('working', 'checking', 'completed', 'retry_wait', 'needs_input', 'cancelled')),
    approval_state TEXT NOT NULL CHECK (approval_state IN ('not_requested', 'unknown', 'absent', 'confirmed')),
    approval_observed_at_ms INTEGER,
    attempts INTEGER NOT NULL CHECK (attempts BETWEEN 0 AND 3),
    uncertainty_checks INTEGER NOT NULL DEFAULT 0 CHECK (uncertainty_checks BETWEEN 0 AND 4),
    revision INTEGER NOT NULL CHECK (revision > 0),
    due_at_ms INTEGER,
    checked_at_ms INTEGER,
    pending_submission_id TEXT,
    last_executed_submission_id TEXT,
    last_executed_turn_id TEXT,
    reason TEXT CHECK (length(CAST(reason AS BLOB)) <= 1024),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (run_id, action_id),
    FOREIGN KEY (run_id, lead_session_key) REFERENCES runs(run_id, lead_session_key)
) STRICT;

CREATE UNIQUE INDEX action_native_call ON actions(run_id, lead_session_key, native_turn_id, native_call_id);
CREATE INDEX action_due ON actions(due_at_ms, action_id)
    WHERE state IN ('working', 'checking', 'retry_wait', 'needs_input');

CREATE TABLE action_heads (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id),
    action_id TEXT NOT NULL,
    FOREIGN KEY (run_id, action_id) REFERENCES actions(run_id, action_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE action_targets (
    action_id TEXT NOT NULL REFERENCES actions(action_id),
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 50),
    body_sha256 TEXT NOT NULL CHECK (length(body_sha256) = 64),
    discussion_id TEXT,
    evidence_state TEXT NOT NULL CHECK (evidence_state IN ('unknown', 'absent', 'confirmed')),
    note_id TEXT,
    observed_at_ms INTEGER,
    CHECK (note_id IS NULL OR evidence_state='confirmed'),
    PRIMARY KEY (action_id, ordinal)
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX action_target_identity ON action_targets(action_id, body_sha256, coalesce(discussion_id, ''));
CREATE UNIQUE INDEX action_target_note ON action_targets(action_id, note_id) WHERE note_id IS NOT NULL;
