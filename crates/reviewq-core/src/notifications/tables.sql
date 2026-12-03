CREATE TABLE inbox_revision (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)
) STRICT;

INSERT INTO inbox_revision(singleton) VALUES (1);

CREATE TABLE notifications (
    ordinal INTEGER PRIMARY KEY,
    notification_id TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL CHECK (source IN ('git_hosting', 'agent', 'report', 'action', 'followup', 'service')),
    -- The Git hosting provider or the agent the notification comes from.
    provider TEXT CHECK (length(provider) BETWEEN 1 AND 32 AND provider NOT GLOB '*[^a-z0-9-]*'),
    occurrence_id TEXT NOT NULL CHECK (length(CAST(occurrence_id AS BLOB)) BETWEEN 1 AND 512),
    kind TEXT NOT NULL CHECK (kind IN (
        'reply', 'edited_reply', 'resolved', 'reopened', 'new_head', 'approval_withdrawn',
        'agent_question', 'agent_permission', 'agent_failure', 'quota', 'report_ready', 'report_failed',
        'action_needs_input', 'followup_ready', 'followup_needs_input')),
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    run_id TEXT,
    session_key TEXT,
    event_ref TEXT CHECK (length(CAST(event_ref AS BLOB)) <= 512),
    label TEXT NOT NULL CHECK (length(CAST(label AS BLOB)) BETWEEN 1 AND 384),
    occurred_at_ms INTEGER NOT NULL,
    read_at_ms INTEGER,
    dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1)),
    notified_at_ms INTEGER,
    desktop_episode TEXT CHECK (length(CAST(desktop_episode AS BLOB)) BETWEEN 1 AND 512),
    UNIQUE (source, occurrence_id),
    FOREIGN KEY (review_id, run_id) REFERENCES runs(review_id, run_id),
    FOREIGN KEY (run_id, session_key) REFERENCES sessions(run_id, session_key),
    CHECK (session_key IS NULL OR run_id IS NOT NULL),
    CHECK ((provider IS NOT NULL) = (source IN ('git_hosting','agent')))
) STRICT;

-- The inbox's order: within one millisecond by provider or source, which gives one text order
-- across both.
CREATE INDEX notifications_order
    ON notifications(occurred_at_ms DESC, coalesce(provider, source), notification_id DESC)
    WHERE dismissed=0;
CREATE INDEX notifications_unread ON notifications(review_id, ordinal)
    WHERE dismissed=0 AND read_at_ms IS NULL;
CREATE INDEX notifications_desktop ON notifications(ordinal)
    WHERE read_at_ms IS NULL AND dismissed=0 AND notified_at_ms IS NULL;
CREATE INDEX notifications_review ON notifications(review_id, occurred_at_ms DESC);
CREATE INDEX notifications_run_owner ON notifications(review_id, run_id);
CREATE INDEX notifications_session_owner ON notifications(run_id, session_key);

CREATE TABLE desktop_receipts (
    receipt_id TEXT PRIMARY KEY,
    episode_key TEXT NOT NULL UNIQUE CHECK (length(CAST(episode_key AS BLOB)) BETWEEN 1 AND 512),
    notification_id TEXT NOT NULL REFERENCES notifications(notification_id),
    state TEXT NOT NULL CHECK (state IN ('claimed', 'delivered', 'failed', 'uncertain')),
    fence INTEGER NOT NULL CHECK (fence BETWEEN 1 AND 3),
    due_at_ms INTEGER,
    reason TEXT CHECK (reason IN (
        'service_interrupted', 'notification_no_longer_unread', 'notification_bridge_unknown',
        'desktop_client_unavailable', 'desktop_client_failed_to_start',
        'desktop_acknowledgement_unavailable', 'windows_notification_unavailable',
        'windows_notification_acknowledgement_unavailable',
        'browser_notification_acknowledgement_unavailable')),
    CHECK (due_at_ms IS NULL OR state='failed')
) STRICT;

CREATE INDEX desktop_receipt_notification ON desktop_receipts(notification_id);
CREATE INDEX desktop_receipt_due ON desktop_receipts(due_at_ms, receipt_id) WHERE state='failed';

CREATE TABLE desktop_members (
    receipt_id TEXT NOT NULL REFERENCES desktop_receipts(receipt_id),
    notification_id TEXT NOT NULL REFERENCES notifications(notification_id),
    PRIMARY KEY (receipt_id, notification_id),
    UNIQUE (notification_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE notification_heads (
    review_id TEXT PRIMARY KEY REFERENCES reviews(review_id),
    sha TEXT NOT NULL CHECK (length(sha) IN (40,64)),
    updated_at_ms INTEGER NOT NULL,
    version INTEGER NOT NULL CHECK (version>0)
) STRICT, WITHOUT ROWID;

CREATE TABLE notification_observations (
    review_id TEXT PRIMARY KEY REFERENCES reviews(review_id),
    actor_id TEXT NOT NULL,
    observed_at_ms INTEGER NOT NULL,
    personally_approved INTEGER CHECK (personally_approved IN (0,1)),
    approval_version INTEGER NOT NULL CHECK (approval_version>0)
) STRICT, WITHOUT ROWID;

CREATE TABLE notification_threads (
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    root_note_id TEXT NOT NULL,
    resolved INTEGER NOT NULL CHECK (resolved IN (0,1)),
    version INTEGER NOT NULL CHECK (version>0),
    PRIMARY KEY (review_id,root_note_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE notification_notes (
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    note_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK (length(sha256)=64),
    version INTEGER NOT NULL CHECK (version>0),
    PRIMARY KEY (review_id,note_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE notification_evidence (
    notification_id TEXT PRIMARY KEY REFERENCES notifications(notification_id),
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    discussion_id TEXT NOT NULL,
    note_id TEXT,
    sha256 TEXT CHECK (length(sha256)=64)
) STRICT, WITHOUT ROWID;

CREATE INDEX notification_evidence_link ON notification_evidence(review_id,discussion_id,note_id,sha256);
