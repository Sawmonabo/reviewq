-- Read by other features: runs, sessions, messages (not their bodies), agent_questions,
-- recovery_episodes, session_presence, session_turns, active_sessions and the SQL functions
-- reviewq_presence_live and reviewq_presence_gone. claude_plugin_sessions is the Claude
-- agent's own table, kept here until that agent registers its own schema.

CREATE TABLE runs (
    run_id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    lead_session_key TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    FOREIGN KEY (run_id, lead_session_key)
        REFERENCES sessions(run_id, session_key) DEFERRABLE INITIALLY DEFERRED
) STRICT;

CREATE INDEX runs_review_order ON runs(review_id, started_at_ms DESC, run_id DESC);
CREATE UNIQUE INDEX runs_lead_scope ON runs(run_id, lead_session_key);

CREATE TABLE sessions (
    session_key TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    provider TEXT NOT NULL CHECK (provider IN ('codex', 'claude')),
    agent_home BLOB NOT NULL,
    agent_id TEXT NOT NULL,
    cwd BLOB NOT NULL,
    source_path BLOB,
    state TEXT CHECK (state IS NULL OR state IN ('idle','working','blocked','failed')),
    questions_pending INTEGER NOT NULL DEFAULT 0 CHECK (questions_pending IN (0,1)),
    agent_name TEXT CHECK (length(CAST(agent_name AS BLOB)) BETWEEN 1 AND 512),
    agent_status TEXT CHECK (length(CAST(agent_status AS BLOB)) BETWEEN 1 AND 32),
    agent_started_at_ms INTEGER,
    agent_model TEXT CHECK (length(CAST(agent_model AS BLOB)) BETWEEN 1 AND 256),
    agent_effort TEXT CHECK (length(CAST(agent_effort AS BLOB)) BETWEEN 1 AND 64),
    child_scan_cursor TEXT CHECK (length(CAST(child_scan_cursor AS BLOB)) BETWEEN 1 AND 4096),
    child_scan_archived INTEGER CHECK (child_scan_archived IN (0,1)),
    parent_session_key TEXT CHECK (parent_session_key <> session_key),
    -- What the session's agent is, stored when the row is made: whether ReviewQ sends its
    -- messages (direct) or the agent fetches them (polling), whether it reports presence,
    -- and whether messages wait while another session of its run is busy.
    delivery TEXT NOT NULL CHECK (delivery IN ('direct','polling')),
    reports_presence INTEGER NOT NULL CHECK (reports_presence IN (0,1)),
    run_activity_holds_messages INTEGER NOT NULL CHECK (run_activity_holds_messages IN (0,1)),
    -- 0 once the agent says it unloaded the session, else NULL.
    agent_loaded INTEGER CHECK (agent_loaded = 0),
    -- A permission prompt waits, as the agent's own permission columns hold.
    permission_pending INTEGER NOT NULL DEFAULT 0 CHECK (permission_pending IN (0,1)),
    UNIQUE (run_id, session_key),
    UNIQUE (provider, agent_home, agent_id),
    CHECK ((child_scan_cursor IS NULL) = (child_scan_archived IS NULL)),
    FOREIGN KEY (run_id, parent_session_key) REFERENCES sessions(run_id, session_key)
) STRICT;

CREATE UNIQUE INDEX sessions_one_lead ON sessions(run_id) WHERE parent_session_key IS NULL;
CREATE INDEX sessions_parent_scope ON sessions(run_id, parent_session_key, session_key);
CREATE INDEX sessions_agent ON sessions(agent_id, provider);

CREATE TABLE messages (
    message_id TEXT PRIMARY KEY,
    actor_key BLOB,
    operation TEXT,
    submission_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    session_key TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK (purpose IN ('user', 'report_feedback', 'recovery', 'thread_followup', 'publication')),
    body TEXT NOT NULL CHECK (length(CAST(body AS BLOB)) <= 48000),
    receipt_id TEXT,
    report_hash TEXT CHECK (length(report_hash) = 64),
    current_receipt_id TEXT,
    quoted_text TEXT CHECK (length(CAST(quoted_text AS BLOB)) BETWEEN 1 AND 48000),
    quoted_offset INTEGER CHECK (quoted_offset >= 0),
    state TEXT NOT NULL CHECK (state IN ('queued', 'dispatching', 'started', 'rejected', 'uncertain')),
    outcome_detail TEXT CHECK (length(CAST(outcome_detail AS BLOB)) <= 2048),
    followup_batch_id TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    agent_turn_id TEXT,
    agent_input_id TEXT,
    CHECK ((actor_key IS NULL) = (operation IS NULL)),
    CHECK (actor_key IS NULL OR (length(actor_key) = 32 AND length(message_id) = 36)),
    CHECK (quoted_offset IS NULL OR quoted_text IS NOT NULL),
    CHECK (length(CAST(body AS BLOB)) > 0 OR quoted_text IS NOT NULL),
    CHECK (actor_key IS NULL OR (
        ((purpose = 'report_feedback') = (receipt_id IS NOT NULL)) AND
        ((receipt_id IS NULL) = (report_hash IS NULL)) AND
        ((quoted_text IS NULL) = (quoted_offset IS NULL)) AND
        (quoted_text IS NULL OR receipt_id IS NOT NULL) AND
        ((state = 'started') = (agent_turn_id IS NOT NULL)) AND
        ((agent_turn_id IS NULL) = (agent_input_id IS NULL)))),
    UNIQUE (actor_key, operation, submission_id),
    FOREIGN KEY (actor_key, operation, submission_id)
        REFERENCES mutation_receipts(actor_key, operation, submission_id),
    FOREIGN KEY (run_id, session_key) REFERENCES sessions(run_id, session_key)
) STRICT;

CREATE INDEX messages_session_history ON messages(run_id, session_key, created_at_ms DESC, message_id DESC);
CREATE INDEX messages_session_pending ON messages(run_id, session_key, created_at_ms)
    WHERE state IN ('queued', 'dispatching', 'uncertain');
CREATE UNIQUE INDEX messages_observed_input ON messages(session_key, agent_turn_id, agent_input_id)
    WHERE actor_key IS NOT NULL AND agent_input_id IS NOT NULL;

CREATE INDEX messages_agent_history ON messages(run_id, session_key, agent_input_id)
    WHERE state='started' AND actor_key IS NOT NULL;
CREATE INDEX messages_started ON messages(run_id, session_key, updated_at_ms) WHERE state='started';

CREATE TABLE outbox (
    delivery_id TEXT PRIMARY KEY REFERENCES messages(message_id),
    fence INTEGER NOT NULL DEFAULT 0 CHECK (fence >= 0),
    claim_kind TEXT CHECK (claim_kind IN ('dispatch', 'reconcile')),
    due_at_ms INTEGER NOT NULL,
    retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count BETWEEN 0 AND 7),
    reconcile_cursor TEXT CHECK (length(CAST(reconcile_cursor AS BLOB)) BETWEEN 1 AND 2048),
    -- The fence of the dispatch claim whose native send was authorized; NULL from each new
    -- dispatch claim until then, so a claim cut off before it provably sent nothing.
    sent_fence INTEGER CHECK (sent_fence >= 0),
    uncertain_turn_id TEXT,
    uncertain_input_id TEXT,
    CHECK ((uncertain_turn_id IS NULL) = (uncertain_input_id IS NULL))
) STRICT, WITHOUT ROWID;

CREATE INDEX outbox_due ON outbox(due_at_ms, delivery_id);

CREATE TRIGGER outbox_requires_authority BEFORE INSERT ON outbox
WHEN NOT EXISTS (
    SELECT 1 FROM messages WHERE message_id=NEW.delivery_id AND actor_key IS NOT NULL
       AND state IN ('queued', 'dispatching', 'uncertain')
)
BEGIN
    SELECT RAISE(ABORT, 'dispatch requires an admitted message');
END;

CREATE UNIQUE INDEX runs_review_identity ON runs(review_id, run_id);

CREATE TABLE session_presence (
    session_key TEXT PRIMARY KEY REFERENCES sessions(session_key),
    generation TEXT NOT NULL CHECK (length(generation)=32 AND generation NOT GLOB '*[^0-9a-f]*'),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    seen_at_ms INTEGER NOT NULL,
    turn_id TEXT,
    turn_step INTEGER CHECK(turn_step>=0),
    model TEXT CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 128),
    effort TEXT CHECK (length(CAST(effort AS BLOB)) BETWEEN 1 AND 64),
    latest_user_item_id TEXT,
    latest_user_turn_id TEXT,
    CHECK (latest_user_turn_id IS NULL OR latest_user_item_id IS NOT NULL)
) STRICT, WITHOUT ROWID;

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

CREATE TABLE polling_leases (
    delivery_id TEXT NOT NULL REFERENCES messages(message_id),
    session_key TEXT NOT NULL REFERENCES session_presence(session_key),
    fence INTEGER NOT NULL CHECK (fence > 0),
    generation TEXT NOT NULL CHECK (length(generation)=32 AND generation NOT GLOB '*[^0-9a-f]*'),
    state TEXT NOT NULL CHECK (state IN ('offered','authorized','started','deferred','dropped')),
    anchor_generation TEXT CHECK (length(anchor_generation)=64),
    anchor_offset INTEGER CHECK (anchor_offset >= 0),
    anchor_digest BLOB CHECK (length(anchor_digest)=32),
    PRIMARY KEY(delivery_id,fence),
    CHECK ((anchor_generation IS NULL) = (anchor_offset IS NULL)
       AND (anchor_offset IS NULL) = (anchor_digest IS NULL)
       AND (anchor_digest IS NULL) = (state IN ('offered','deferred')))
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX polling_leases_one_open ON polling_leases(session_key)
    WHERE state IN ('offered','authorized');

CREATE TABLE session_turns (
    session_key TEXT NOT NULL REFERENCES session_presence(session_key),
    turn_id TEXT NOT NULL,
    generation TEXT NOT NULL CHECK (length(generation)=32),
    normal INTEGER NOT NULL CHECK (normal IN (0,1)),
    PRIMARY KEY(session_key,turn_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE session_subagents (
    session_key TEXT PRIMARY KEY REFERENCES sessions(session_key),
    generation TEXT NOT NULL CHECK (length(generation)=32),
    sequence INTEGER NOT NULL CHECK (sequence>0)
) STRICT, WITHOUT ROWID;

CREATE VIEW active_sessions AS
    SELECT s.* FROM sessions s
    JOIN runs r ON r.run_id=s.run_id
    LEFT JOIN session_presence p ON p.session_key=r.lead_session_key
    LEFT JOIN session_subagents child ON child.session_key=s.session_key
    WHERE s.reports_presence = 0
       OR (NOT reviewq_presence_gone(p.seen_at_ms) AND
           (s.parent_session_key IS NULL OR child.generation=p.generation));

CREATE TABLE agent_questions (
    run_id TEXT NOT NULL,
    session_key TEXT NOT NULL,
    request_id TEXT NOT NULL,
    agent_turn_id TEXT NOT NULL,
    agent_item_id TEXT NOT NULL,
    source_generation TEXT NOT NULL,
    source_position INTEGER NOT NULL CHECK (source_position >= 0),
    source_line_sha256 TEXT NOT NULL CHECK (length(source_line_sha256) = 64),
    occurred_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'submitting', 'answered', 'closed', 'unavailable', 'uncertain')),
    answer_submission_id TEXT,
    PRIMARY KEY (session_key, agent_turn_id, agent_item_id),
    UNIQUE (session_key, request_id),
    FOREIGN KEY (run_id, session_key) REFERENCES sessions(run_id, session_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX agent_question_pending ON agent_questions(run_id, occurred_at_ms DESC, session_key)
    WHERE state='pending';

CREATE TABLE question_attempts (
    attempt_id TEXT PRIMARY KEY,
    session_key TEXT NOT NULL REFERENCES sessions(session_key) ON DELETE CASCADE,
    request_id TEXT NOT NULL,
    agent_turn_id TEXT NOT NULL,
    agent_item_id TEXT NOT NULL,
    source_generation TEXT NOT NULL,
    source_position INTEGER NOT NULL CHECK (source_position >= 0),
    blocking INTEGER NOT NULL CHECK (blocking IN (0, 1)),
    actor_key BLOB NOT NULL CHECK (length(actor_key) = 32),
    submission_id TEXT NOT NULL,
    answer_digest BLOB CHECK (answer_digest IS NULL OR length(answer_digest) = 32),
    state TEXT NOT NULL CHECK (state IN ('submitting', 'answered', 'closed', 'uncertain', 'unavailable')),
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (actor_key, submission_id)
) STRICT, WITHOUT ROWID;

-- One answer in flight per question; `reserve` refuses one after an answer arrived or the
-- question closed, and lets one follow an uncertain answer, which keeps its state.
CREATE UNIQUE INDEX question_one_answer_in_flight
    ON question_attempts(session_key, agent_turn_id, agent_item_id)
    WHERE state='submitting';

CREATE TABLE question_receipt_heads (
    session_key TEXT NOT NULL REFERENCES sessions(session_key) ON DELETE CASCADE,
    request_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL REFERENCES question_attempts(attempt_id) ON DELETE CASCADE,
    PRIMARY KEY (session_key,request_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE recovery_preferences (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    revision INTEGER NOT NULL CHECK (revision>0),
    automatic INTEGER NOT NULL CHECK (automatic IN (0,1))
) STRICT;

CREATE TABLE recovery_episodes (
    episode_id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    run_id TEXT NOT NULL,
    lead_session_key TEXT NOT NULL,
    failed_turn_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('usage_limit','model_capacity','access')),
    state TEXT NOT NULL CHECK (state IN ('disabled','waiting','queued','started','uncertain','cancelled','complete')),
    revision INTEGER NOT NULL CHECK (revision>0),
    head_sha TEXT NOT NULL CHECK (length(head_sha) IN (40,64)),
    settings_revision INTEGER NOT NULL CHECK (settings_revision>=0),
    attempted_count INTEGER NOT NULL DEFAULT 0 CHECK (attempted_count>=0),
    observed_at_ms INTEGER NOT NULL,
    due_at_ms INTEGER,
    last_attempt_at_ms INTEGER,
    reason TEXT,
    account_hash TEXT CHECK (length(account_hash)=64),
    capacity_hash TEXT CHECK (length(capacity_hash)=64),
    model_provider TEXT,
    root_turn_id TEXT,
    model TEXT,
    effort TEXT,
    submitted_entry_id TEXT,
    reviewer_id TEXT,
    submission_id TEXT,
    delivery_id TEXT REFERENCES messages(message_id),
    resumed_turn_id TEXT,
    FOREIGN KEY (review_id,run_id) REFERENCES runs(review_id,run_id),
    FOREIGN KEY (run_id,lead_session_key) REFERENCES runs(run_id,lead_session_key),
    UNIQUE (run_id,lead_session_key,failed_turn_id),
    CHECK (state<>'queued' OR (submission_id IS NOT NULL AND root_turn_id IS NOT NULL AND account_hash IS NOT NULL
      AND capacity_hash IS NOT NULL AND model_provider IS NOT NULL AND model IS NOT NULL AND effort IS NOT NULL))
) STRICT;

CREATE INDEX recovery_due ON recovery_episodes(due_at_ms,episode_id) WHERE state='waiting';
CREATE INDEX recovery_owner ON recovery_episodes(run_id,lead_session_key,observed_at_ms DESC,episode_id DESC);
CREATE INDEX recovery_dispatch ON recovery_episodes(delivery_id);

CREATE TABLE interrupts (
    run_id TEXT NOT NULL,
    lead_session_key TEXT NOT NULL,
    agent_turn_id TEXT NOT NULL,
    agent_job_id TEXT CHECK (agent_job_id IS NULL OR length(agent_job_id) BETWEEN 1 AND 64),
    state TEXT NOT NULL CHECK (state IN ('reserved','interrupted','deferred','rejected','uncertain')),
    PRIMARY KEY (run_id,lead_session_key,agent_turn_id),
    FOREIGN KEY (run_id,lead_session_key) REFERENCES runs(run_id,lead_session_key)
) STRICT, WITHOUT ROWID;

CREATE TABLE message_readiness (
    delivery_id TEXT PRIMARY KEY REFERENCES messages(message_id),
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    action_id TEXT REFERENCES actions(action_id),
    batch_id TEXT,
    recovery_id TEXT REFERENCES recovery_episodes(episode_id),
    settings_revision INTEGER NOT NULL CHECK (settings_revision >= 0),
    authority_revision INTEGER NOT NULL CHECK (authority_revision > 0),
    head_sha TEXT NOT NULL CHECK (length(head_sha) IN (40, 64)),
    model TEXT NOT NULL CHECK (length(model) BETWEEN 1 AND 128),
    effort TEXT NOT NULL CHECK (length(effort) BETWEEN 1 AND 64),
    latest_user_item_id TEXT,
    latest_user_turn_id TEXT,
    FOREIGN KEY (review_id, batch_id) REFERENCES followup_batches(review_id, batch_id),
    CHECK ((action_id IS NOT NULL)+(batch_id IS NOT NULL)+(recovery_id IS NOT NULL)=1),
    CHECK (action_id IS NULL OR (latest_user_item_id IS NOT NULL AND latest_user_turn_id IS NOT NULL))
) STRICT, WITHOUT ROWID;

CREATE INDEX message_readiness_action ON message_readiness(action_id);

CREATE UNIQUE INDEX message_readiness_one_batch ON message_readiness(batch_id) WHERE batch_id IS NOT NULL;

CREATE UNIQUE INDEX message_readiness_recovery ON message_readiness(recovery_id) WHERE recovery_id IS NOT NULL;
