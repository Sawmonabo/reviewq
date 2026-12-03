-- What reports publishes to other features' statements: the versions and heads
-- (`report_versions`, `report_heads`), the published findings (`report_findings`), the passes
-- (`review_passes`), the closing calls (`report_tool_calls`, by `report_tool_call_closing`),
-- a published finding's title (`report_draft_changes` at `run_id`, `finding` and `revision`,
-- for the queue's title search), the unresolved delivery failures (`report_delivery_failures`),
-- and the runs an idle lead would let settling decide (`report_settle_waiting`, which an agent's
-- poll reads). Every other table here is read and written by reports alone.

CREATE TABLE artifacts (
    artifact_id TEXT PRIMARY KEY,
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    byte_length INTEGER NOT NULL CHECK (byte_length >= 0),
    total_code_points INTEGER NOT NULL CHECK (total_code_points BETWEEN 0 AND byte_length),
    line_count INTEGER NOT NULL CHECK (line_count BETWEEN 0 AND total_code_points),
    max_line_bytes INTEGER NOT NULL CHECK (max_line_bytes BETWEEN 0 AND byte_length)
) STRICT;

CREATE TABLE artifact_chunks (
    artifact_id TEXT NOT NULL REFERENCES artifacts(artifact_id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    byte_start INTEGER NOT NULL CHECK (byte_start >= 0),
    scalar_start INTEGER NOT NULL CHECK (scalar_start >= 0),
    raw BLOB NOT NULL CHECK (length(raw) BETWEEN 1 AND 65536),
    PRIMARY KEY (artifact_id, ordinal),
    UNIQUE (artifact_id, byte_start),
    UNIQUE (artifact_id, scalar_start)
) STRICT, WITHOUT ROWID;

CREATE TABLE report_versions (
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    receipt_id TEXT NOT NULL,
    artifact_id TEXT NOT NULL REFERENCES artifacts(artifact_id),
    kind TEXT NOT NULL CHECK (kind IN ('full_review', 'selected_threads', 'update')),
    draft_sequence INTEGER NOT NULL CHECK (draft_sequence >= 0),
    parent_receipt_id TEXT,
    attention_receipt_id TEXT NOT NULL,
    reviewed_sha TEXT CHECK (length(reviewed_sha) IN (40, 64)),
    revision_reason TEXT CHECK (length(CAST(revision_reason AS BLOB)) BETWEEN 1 AND 1024),
    full_mr_reviewed_sha TEXT CHECK (length(full_mr_reviewed_sha) IN (40, 64)),
    coverage TEXT NOT NULL CHECK (coverage IN ('full_mr', 'selected_threads')),
    coverage_source_sha TEXT CHECK (length(coverage_source_sha) IN (40, 64)),
    coverage_target_sha TEXT CHECK (length(coverage_target_sha) IN (40, 64)),
    verdict TEXT NOT NULL CHECK (verdict IN ('approve', 'request_changes', 'blocked', 'not_specified')),
    published_at_ms INTEGER NOT NULL,
    checked_at_ms INTEGER NOT NULL,
    starting_disposition_version INTEGER NOT NULL CHECK (starting_disposition_version >= 0),
    closing_disposition_version INTEGER CHECK (closing_disposition_version >= starting_disposition_version),
    CHECK ((reviewed_sha IS NULL) <> (revision_reason IS NULL)),
    CHECK (parent_receipt_id IS NULL OR parent_receipt_id <> receipt_id),
    PRIMARY KEY (run_id, receipt_id),
    FOREIGN KEY (run_id, parent_receipt_id) REFERENCES report_versions(run_id, receipt_id),
    FOREIGN KEY (run_id, attention_receipt_id) REFERENCES report_versions(run_id, receipt_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX report_version_history ON report_versions(run_id, published_at_ms DESC, receipt_id DESC);
CREATE INDEX report_version_artifact ON report_versions(artifact_id);
CREATE INDEX report_version_parent ON report_versions(run_id, parent_receipt_id);
CREATE INDEX report_version_attention ON report_versions(run_id, attention_receipt_id);

CREATE TABLE report_heads (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id),
    receipt_id TEXT NOT NULL,
    disposition_version INTEGER NOT NULL CHECK (disposition_version >= 0),
    FOREIGN KEY (run_id, receipt_id) REFERENCES report_versions(run_id, receipt_id)
) STRICT, WITHOUT ROWID;

-- A published finding or outcome names the draft change row it was read from, at
-- `(run_id, finding, record_revision)`: its title, severity and blocking value, or its
-- conclusion, reason and discussions, are that row's, which is never changed or removed.
CREATE TABLE report_findings (
    run_id TEXT NOT NULL,
    receipt_id TEXT NOT NULL,
    finding INTEGER NOT NULL CHECK (finding BETWEEN 1 AND 999999999),
    record_revision INTEGER NOT NULL CHECK (record_revision > 0),
    scalar_offset INTEGER NOT NULL CHECK (scalar_offset >= 0),
    scalar_length INTEGER NOT NULL CHECK (scalar_length > 0),
    evidence_sha256 TEXT NOT NULL CHECK (length(evidence_sha256) = 64),
    PRIMARY KEY (run_id, receipt_id, finding),
    FOREIGN KEY (run_id, receipt_id) REFERENCES report_versions(run_id, receipt_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE report_sections (
    run_id TEXT NOT NULL,
    receipt_id TEXT NOT NULL,
    scalar_offset INTEGER NOT NULL CHECK (scalar_offset >= 0),
    scalar_length INTEGER NOT NULL CHECK (scalar_length > 0),
    -- A section heading or an extra note's title: at most 120 characters of up to 4 bytes.
    title TEXT NOT NULL CHECK (length(CAST(title AS BLOB)) BETWEEN 1 AND 480),
    evidence_sha256 TEXT NOT NULL CHECK (length(evidence_sha256) = 64),
    PRIMARY KEY (run_id, receipt_id, scalar_offset),
    FOREIGN KEY (run_id, receipt_id) REFERENCES report_versions(run_id, receipt_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE report_changes (
    run_id TEXT NOT NULL,
    receipt_id TEXT NOT NULL,
    finding INTEGER NOT NULL CHECK (finding BETWEEN 1 AND 999999999),
    record_revision INTEGER NOT NULL CHECK (record_revision > 0),
    checked_sha TEXT CHECK (length(checked_sha) IN (40, 64)),
    PRIMARY KEY (run_id, receipt_id, finding),
    FOREIGN KEY (run_id, receipt_id) REFERENCES report_versions(run_id, receipt_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE finding_dispositions (
    run_id TEXT NOT NULL,
    disposition_version INTEGER NOT NULL CHECK (disposition_version > 0),
    receipt_id TEXT NOT NULL,
    finding INTEGER NOT NULL CHECK (finding BETWEEN 1 AND 999999999),
    blocking INTEGER CHECK (blocking IN (0, 1)),
    publication TEXT CHECK (publication IN ('withheld', 'authorized', 'published')),
    reason TEXT NOT NULL CHECK (length(CAST(reason AS BLOB)) BETWEEN 1 AND 384),
    removed INTEGER NOT NULL CHECK (removed IN (0, 1)),
    PRIMARY KEY (run_id, disposition_version, finding),
    FOREIGN KEY (run_id, receipt_id) REFERENCES report_versions(run_id, receipt_id),
    CHECK (removed=0 OR (blocking IS NULL AND publication IS NULL))
) STRICT, WITHOUT ROWID;

CREATE INDEX finding_disposition_at ON finding_dispositions(run_id, finding, disposition_version DESC);
CREATE INDEX finding_disposition_receipt ON finding_dispositions(run_id, receipt_id);

CREATE TABLE report_reads (
    viewer_key BLOB NOT NULL CHECK (length(viewer_key) = 32),
    run_id TEXT NOT NULL,
    receipt_id TEXT NOT NULL,
    PRIMARY KEY (viewer_key, run_id, receipt_id),
    FOREIGN KEY (run_id, receipt_id) REFERENCES report_versions(run_id, receipt_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX report_read_version ON report_reads(run_id, receipt_id);

CREATE TABLE report_mutation_receipts (
    actor_key BLOB NOT NULL,
    operation TEXT NOT NULL CHECK (operation IN ('report_disposition', 'report_viewed')),
    submission_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    receipt_id TEXT NOT NULL,
    disposition_version INTEGER,
    finding INTEGER,
    previous_receipt_id TEXT,
    rendered_batch_id TEXT,
    PRIMARY KEY (actor_key, operation, submission_id),
    FOREIGN KEY (actor_key, operation, submission_id)
        REFERENCES mutation_receipts(actor_key, operation, submission_id),
    FOREIGN KEY (run_id, receipt_id) REFERENCES report_versions(run_id, receipt_id),
    FOREIGN KEY (run_id, previous_receipt_id) REFERENCES report_versions(run_id, receipt_id),
    FOREIGN KEY (run_id, disposition_version, finding)
        REFERENCES finding_dispositions(run_id, disposition_version, finding),
    CHECK ((operation='report_disposition') = (disposition_version IS NOT NULL AND finding IS NOT NULL))
) STRICT, WITHOUT ROWID;

CREATE TABLE report_drafts (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id),
    sequence INTEGER NOT NULL CHECK (sequence >= 0),
    published_sequence INTEGER NOT NULL DEFAULT 0 CHECK (published_sequence BETWEEN 0 AND sequence)
) STRICT, WITHOUT ROWID;

CREATE INDEX report_drafts_unpublished ON report_drafts(run_id) WHERE sequence > published_sequence;

CREATE TABLE report_draft_changes (
    run_id TEXT NOT NULL REFERENCES report_drafts(run_id),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    finding INTEGER CHECK (finding BETWEEN 1 AND 999999999),
    note_section TEXT CHECK (note_section IN ('title', 'summary', 'rationale', 'flow', 'changes',
        'threads', 'questions', 'verification', 'publication', 'extra')),
    note_title TEXT CHECK (length(note_title) <= 120),
    revision INTEGER NOT NULL CHECK (revision > 0),
    author TEXT CHECK (length(CAST(author AS BLOB)) BETWEEN 1 AND 512),
    severity TEXT CHECK (severity IN ('P0', 'P1', 'P2', 'P3')),
    blocking INTEGER CHECK (blocking IN (0, 1)),
    kind TEXT CHECK (kind IN ('functional', 'quality')),
    title TEXT CHECK (length(title) BETWEEN 1 AND 200),
    category TEXT CHECK (length(category) BETWEEN 1 AND 48),
    evidence_kind TEXT CHECK (evidence_kind IN ('observed', 'gap')),
    conclusion TEXT CHECK (conclusion IN (
        'fixed', 'clarified_withdrawn', 'superseded', 'partly_addressed', 'still_present', 'unverified')),
    checked_sha TEXT CHECK (length(checked_sha) IN (40, 64)),
    outcome_reason TEXT CHECK (length(outcome_reason) BETWEEN 1 AND 1024),
    discussion_ids TEXT CHECK (json_valid(discussion_ids)),
    locations TEXT CHECK (json_valid(locations)),
    issue TEXT,
    consequence TEXT,
    evidence TEXT,
    proposed_comment TEXT CHECK (length(proposed_comment) > 0),
    reply_to_note TEXT CHECK (length(reply_to_note) BETWEEN 1 AND 255
        AND reply_to_note NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    details TEXT CHECK (length(details) > 0),
    body TEXT,
    PRIMARY KEY (run_id, sequence),
    CHECK ((finding IS NULL) <> (note_section IS NULL)),
    CHECK (note_section IS NULL OR (note_title IS NOT NULL AND body IS NOT NULL
        AND (note_section = 'extra') = (note_title <> ''))),
    CHECK (finding IS NULL OR (severity IS NOT NULL AND blocking IS NOT NULL AND kind IS NOT NULL
        AND title IS NOT NULL AND evidence_kind IS NOT NULL AND locations IS NOT NULL
        AND issue IS NOT NULL AND consequence IS NOT NULL AND evidence IS NOT NULL AND body IS NULL)),
    CHECK (reply_to_note IS NULL OR proposed_comment IS NOT NULL),
    CHECK ((conclusion IS NULL) = (outcome_reason IS NULL)
        AND (conclusion IS NULL) = (discussion_ids IS NULL)
        AND (conclusion IS NOT NULL OR checked_sha IS NULL))
) STRICT;

-- Change rows are the record's history: none is ever changed or removed.
CREATE TRIGGER report_draft_changes_no_update BEFORE UPDATE ON report_draft_changes
BEGIN
    SELECT RAISE(ABORT, 'report_draft_changes rows are never changed');
END;
CREATE TRIGGER report_draft_changes_no_delete BEFORE DELETE ON report_draft_changes
BEGIN
    SELECT RAISE(ABORT, 'report_draft_changes rows are never removed');
END;

CREATE UNIQUE INDEX report_draft_change_finding ON report_draft_changes(run_id, finding, revision)
    WHERE finding IS NOT NULL;
CREATE UNIQUE INDEX report_draft_change_section ON report_draft_changes(run_id, note_section, note_title, revision)
    WHERE note_section IS NOT NULL;

CREATE TABLE report_draft_findings (
    run_id TEXT NOT NULL REFERENCES report_drafts(run_id),
    finding INTEGER NOT NULL CHECK (finding BETWEEN 1 AND 999999999),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    outcome_sequence INTEGER CHECK (outcome_sequence BETWEEN 1 AND sequence),
    state TEXT NOT NULL CHECK (state IN ('active', 'retired')),
    title TEXT NOT NULL CHECK (length(title) BETWEEN 1 AND 200),
    first_path TEXT CHECK (length(first_path) BETWEEN 1 AND 512),
    first_line INTEGER CHECK (first_line IS NULL OR (first_line > 0 AND first_path IS NOT NULL)),
    PRIMARY KEY (run_id, finding),
    FOREIGN KEY (run_id, sequence) REFERENCES report_draft_changes(run_id, sequence)
) STRICT, WITHOUT ROWID;

CREATE INDEX report_draft_finding_changed ON report_draft_findings(run_id, sequence);
CREATE INDEX report_draft_finding_active ON report_draft_findings(run_id, sequence)
    WHERE state = 'active';
CREATE INDEX report_draft_finding_match ON report_draft_findings(run_id, title, first_path, first_line)
    WHERE state = 'active';

CREATE TABLE report_draft_sections (
    run_id TEXT NOT NULL REFERENCES report_drafts(run_id),
    section TEXT NOT NULL CHECK (section IN ('title', 'summary', 'rationale', 'flow', 'changes',
        'threads', 'questions', 'verification', 'publication', 'extra')),
    title TEXT NOT NULL CHECK ((section = 'extra') = (title <> '') AND length(title) <= 120),
    -- The note's newest change row: its revision, and whether it is present (a body that is
    -- not empty). The note's first sequence is that of its oldest change row.
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    PRIMARY KEY (run_id, section, title),
    FOREIGN KEY (run_id, sequence) REFERENCES report_draft_changes(run_id, sequence)
) STRICT, WITHOUT ROWID;

CREATE INDEX report_draft_section_changed ON report_draft_sections(run_id, sequence);

CREATE TABLE review_passes (
    pass_id INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    kind TEXT NOT NULL CHECK (kind IN ('full_review', 'selected_threads')),
    state TEXT NOT NULL CHECK (state IN ('open', 'waiting', 'closed')),
    review_id TEXT,
    batch_id TEXT,
    opened_sequence INTEGER NOT NULL CHECK (opened_sequence >= 0),
    -- The ordinal of the run's last accepted tool call when it opened, 0 before any.
    opened_call INTEGER NOT NULL CHECK (opened_call >= 0),
    -- When the lead was first seen starting a turn for this pass. Settling waits for it.
    lead_started_at_ms INTEGER,
    held_turn_id TEXT CHECK (length(CAST(held_turn_id AS BLOB)) BETWEEN 1 AND 512),
    held_at_ms INTEGER,
    question TEXT CHECK (length(question) BETWEEN 1 AND 1024),
    stop_turn_id TEXT CHECK (length(CAST(stop_turn_id AS BLOB)) BETWEEN 1 AND 512),
    stop_blocks INTEGER NOT NULL DEFAULT 0 CHECK (stop_blocks >= 0),
    FOREIGN KEY (review_id, batch_id) REFERENCES followup_batches(review_id, batch_id),
    CHECK ((kind = 'selected_threads') = (batch_id IS NOT NULL)),
    CHECK ((batch_id IS NULL) = (review_id IS NULL)),
    CHECK (state <> 'waiting' OR held_at_ms IS NOT NULL),
    CHECK ((held_at_ms IS NULL) = (question IS NULL) AND (held_turn_id IS NULL OR held_at_ms IS NOT NULL))
) STRICT;

CREATE UNIQUE INDEX review_pass_current ON review_passes(run_id) WHERE state <> 'closed';

-- One row per run whose idle lead would let settling decide something: a pass that reads as
-- open, or no pass and records changed after the published version. The CASE is the pass's
-- state as the lead sees it, `EFFECTIVE_STATE` in `reports/passes.rs`; keep both equal.
CREATE VIEW report_settle_waiting AS
SELECT u.run_id FROM runs u
WHERE EXISTS(SELECT 1 FROM review_passes p WHERE p.run_id = u.run_id AND p.state <> 'closed'
        AND CASE WHEN p.state='waiting' AND (
      EXISTS(SELECT 1 FROM runs r JOIN messages m ON m.run_id=r.run_id AND m.session_key=r.lead_session_key
             WHERE r.run_id=p.run_id AND m.state='started' AND m.updated_at_ms>p.held_at_ms)
      OR EXISTS(SELECT 1 FROM runs r JOIN session_presence c ON c.session_key=r.lead_session_key
             WHERE r.run_id=p.run_id AND p.held_turn_id IS NOT NULL AND c.turn_id<>p.held_turn_id))
    THEN 'open' ELSE p.state END = 'open')
   OR (NOT EXISTS(SELECT 1 FROM review_passes p WHERE p.run_id = u.run_id AND p.state <> 'closed')
     AND EXISTS(SELECT 1 FROM report_drafts l JOIN report_heads h USING(run_id)
       WHERE l.run_id = u.run_id AND l.sequence > l.published_sequence));

CREATE TABLE report_tool_calls (
    provider TEXT NOT NULL CHECK (length(provider) BETWEEN 1 AND 32 AND provider NOT GLOB '*[^a-z0-9-]*'),
    agent_session_id TEXT NOT NULL CHECK (length(CAST(agent_session_id AS BLOB)) BETWEEN 1 AND 512),
    call_id TEXT NOT NULL CHECK (length(CAST(call_id AS BLOB)) BETWEEN 1 AND 512),
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    tool TEXT NOT NULL CHECK (tool IN ('save_finding', 'set_finding_outcome', 'save_section',
        'submit_review', 'wait_for_user')),
    target TEXT NOT NULL CHECK (length(CAST(target AS BLOB)) BETWEEN 1 AND 512),
    agent_turn_id TEXT CHECK (length(CAST(agent_turn_id AS BLOB)) BETWEEN 1 AND 512),
    sequence INTEGER NOT NULL CHECK (sequence >= 0),
    -- The order the run's calls were accepted in, from 1.
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    result TEXT NOT NULL CHECK (json_valid(result)),
    PRIMARY KEY (provider, agent_session_id, call_id)
) STRICT;

CREATE INDEX report_tool_call_closing ON report_tool_calls(run_id, agent_turn_id) WHERE tool = 'submit_review';
CREATE UNIQUE INDEX report_tool_call_order ON report_tool_calls(run_id, ordinal);

CREATE TABLE report_delivery_failures (
    failure_id INTEGER PRIMARY KEY,
    notification_id TEXT UNIQUE REFERENCES notifications(notification_id),
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    pass_id INTEGER REFERENCES review_passes(pass_id),
    kind TEXT NOT NULL CHECK (kind IN ('unfinished_review', 'closing_refused', 'update_failed')),
    agent_turn_id TEXT CHECK (length(CAST(agent_turn_id AS BLOB)) BETWEEN 1 AND 512),
    reason TEXT NOT NULL CHECK (length(CAST(reason AS BLOB)) BETWEEN 1 AND 2048),
    draft_sequence INTEGER NOT NULL CHECK (draft_sequence >= 0),
    occurred_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= occurred_at_ms),
    state TEXT NOT NULL CHECK (state IN ('unresolved', 'resolved')),
    CHECK (notification_id IS NOT NULL OR state = 'resolved')
) STRICT;

CREATE UNIQUE INDEX report_delivery_failure_key
    ON report_delivery_failures(run_id, coalesce(pass_id, 0), kind) WHERE state = 'unresolved';
CREATE INDEX report_delivery_failure_pending ON report_delivery_failures(run_id, occurred_at_ms DESC, failure_id DESC)
    WHERE state = 'unresolved';
