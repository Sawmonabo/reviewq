-- A message to an agent no longer ends "uncertain": it stays dispatching until the agent's own
-- record shows it, or the agent refuses it, or its definite end comes, and then it is started or
-- rejected. Recovery episodes and answers sent as messages follow their message. The rows that
-- exist are converted first, then each table is built again with its new lists; the runner turns
-- foreign keys off and keeps references by name while it does (schema.rs, `rebuilding`).

-- An uncertain message that was sent is read again now, in the turn it landed in when one is
-- known; one never sent is queued again. Its created time is kept, so it keeps its place. One
-- handed over to an agent that fetches its messages keeps its authorized lease, which it was
-- handed over under: its claim is the lease's again, past its claim time, so the session's next
-- offer reads its transcript at once.
UPDATE outbox SET claim_kind=CASE WHEN EXISTS (SELECT 1 FROM polling_leases c
        WHERE c.delivery_id=outbox.delivery_id AND c.fence=outbox.fence AND c.state='authorized')
    THEN 'dispatch' END, retry_count=0,
    due_at_ms=min(due_at_ms, CAST(unixepoch('subsec')*1000 AS INTEGER))
 WHERE delivery_id IN (SELECT message_id FROM messages WHERE state='uncertain');
UPDATE messages SET state=CASE WHEN EXISTS (SELECT 1 FROM outbox o
        WHERE o.delivery_id=messages.message_id AND (o.sent_fence IS NOT NULL OR o.claim_kind='dispatch'))
    THEN 'dispatching' ELSE 'queued' END
 WHERE state='uncertain';
-- A lease whose message was queued again hands nothing over any more.
UPDATE polling_leases SET state='dropped'
 WHERE state='authorized' AND delivery_id IN (SELECT message_id FROM messages WHERE state='queued');
-- The two values that kept a message waiting for its first look or marked a steered automatic
-- send; the row settles by the rule.
UPDATE messages SET outcome_detail=NULL
 WHERE outcome_detail IN ('awaiting_input','turn_start_unproved');

-- An uncertain recovery follows its message: in flight it is queued, started it is started, and
-- otherwise it is cancelled as rejected.
UPDATE recovery_episodes SET
    state=CASE (SELECT m.state FROM messages m WHERE m.message_id=recovery_episodes.delivery_id)
        WHEN 'queued' THEN 'queued' WHEN 'dispatching' THEN 'queued' WHEN 'started' THEN 'started'
        ELSE 'cancelled' END,
    reason=CASE (SELECT m.state FROM messages m WHERE m.message_id=recovery_episodes.delivery_id)
        WHEN 'queued' THEN NULL WHEN 'dispatching' THEN NULL WHEN 'started' THEN NULL
        ELSE 'recovery_dispatch_rejected' END,
    resumed_turn_id=coalesce(resumed_turn_id, (SELECT m.agent_turn_id FROM messages m
        WHERE m.message_id=recovery_episodes.delivery_id AND m.state='started')),
    revision=revision+1
 WHERE state='uncertain';
UPDATE recovery_episodes SET reason='recovery_dispatch_rejected'
 WHERE reason='recovery_delivery_uncertain';

-- An answer whose message was uncertain is being submitted again: its message settles it.
UPDATE agent_questions SET state='submitting' WHERE state='uncertain';

CREATE TABLE messages_arrival (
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
    state TEXT NOT NULL CHECK (state IN ('queued', 'dispatching', 'started', 'rejected')),
    outcome_detail TEXT CHECK (length(CAST(outcome_detail AS BLOB)) <= 2048),
    followup_batch_id TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    agent_turn_id TEXT,
    -- NULL in a started message only when the agent's reply named the turn and its record
    -- shows no input ID, as on an agent version whose items carry none.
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
        (agent_input_id IS NULL OR agent_turn_id IS NOT NULL))),
    UNIQUE (actor_key, operation, submission_id),
    FOREIGN KEY (actor_key, operation, submission_id)
        REFERENCES mutation_receipts(actor_key, operation, submission_id),
    FOREIGN KEY (run_id, session_key) REFERENCES sessions(run_id, session_key)
) STRICT;

INSERT INTO messages_arrival (rowid, message_id, actor_key, operation, submission_id, run_id,
    session_key, purpose, body, receipt_id, report_hash, current_receipt_id, quoted_text,
    quoted_offset, state, outcome_detail, followup_batch_id, created_at_ms, updated_at_ms,
    agent_turn_id, agent_input_id)
SELECT rowid, message_id, actor_key, operation, submission_id, run_id, session_key, purpose, body,
    receipt_id, report_hash, current_receipt_id, quoted_text, quoted_offset, state, outcome_detail,
    followup_batch_id, created_at_ms, updated_at_ms, agent_turn_id, agent_input_id
FROM messages;
DROP TABLE messages;
ALTER TABLE messages_arrival RENAME TO messages;

CREATE INDEX messages_session_history ON messages(run_id, session_key, created_at_ms DESC, message_id DESC);
CREATE INDEX messages_session_pending ON messages(run_id, session_key, created_at_ms)
    WHERE state IN ('queued', 'dispatching');
CREATE UNIQUE INDEX messages_observed_input ON messages(session_key, agent_turn_id, agent_input_id)
    WHERE actor_key IS NOT NULL AND agent_input_id IS NOT NULL;
CREATE INDEX messages_agent_history ON messages(run_id, session_key, agent_input_id)
    WHERE state='started' AND actor_key IS NOT NULL;
CREATE INDEX messages_started ON messages(run_id, session_key, updated_at_ms) WHERE state='started';

-- A rejected message keeps its row here while its agent's record may still show it late.
CREATE TABLE outbox_arrival (
    delivery_id TEXT PRIMARY KEY REFERENCES messages(message_id),
    fence INTEGER NOT NULL DEFAULT 0 CHECK (fence >= 0),
    claim_kind TEXT CHECK (claim_kind IN ('dispatch', 'reconcile')),
    due_at_ms INTEGER NOT NULL,
    retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count BETWEEN 0 AND 7),
    -- The fence of the dispatch claim whose send to the agent was authorized; NULL from each new
    -- dispatch claim until then, so a claim cut off before it provably sent nothing.
    sent_fence INTEGER CHECK (sent_fence >= 0),
    -- The turn whose end decides the message: the running turn it was sent into, or the turn the
    -- agent's reply named.
    turn_id TEXT,
    -- The agent's server process that held the written request, as the agent names it.
    server_process TEXT CHECK (length(CAST(server_process AS BLOB)) BETWEEN 1 AND 256),
    -- When the send was authorized, just before the write, in Unix milliseconds: nothing the
    -- agent finished before it holds the message. NULL for a message sent by an earlier build.
    sent_at_ms INTEGER,
    -- What a read of the written message hands the next one: the agent's error reply, its code
    -- and its data as JSON, and how far the search of the agent's record got, in the agent's
    -- own terms: the newest part covered, where the walk goes on, the part being read, where in
    -- it and how many items a page of it asks for, and whether the walk reached its end. Each
    -- new send starts them afresh.
    reply_code INTEGER,
    reply_data TEXT,
    read_head TEXT CHECK (length(CAST(read_head AS BLOB)) BETWEEN 1 AND 2048),
    read_cursor TEXT CHECK (length(CAST(read_cursor AS BLOB)) BETWEEN 1 AND 2048),
    read_part TEXT CHECK (length(CAST(read_part AS BLOB)) BETWEEN 1 AND 2048),
    read_items TEXT CHECK (length(CAST(read_items AS BLOB)) BETWEEN 1 AND 2048),
    read_page INTEGER CHECK (read_page BETWEEN 0 AND 64),
    read_complete INTEGER NOT NULL DEFAULT 0 CHECK (read_complete IN (0, 1)),
    CHECK (reply_data IS NULL OR reply_code IS NOT NULL)
) STRICT, WITHOUT ROWID;

INSERT INTO outbox_arrival (delivery_id, fence, claim_kind, due_at_ms, retry_count, sent_fence, turn_id)
SELECT delivery_id, fence, claim_kind, due_at_ms, retry_count, sent_fence, uncertain_turn_id FROM outbox;
DROP TABLE outbox;
ALTER TABLE outbox_arrival RENAME TO outbox;

CREATE INDEX outbox_due ON outbox(due_at_ms, delivery_id);

CREATE TRIGGER outbox_requires_authority BEFORE INSERT ON outbox
WHEN NOT EXISTS (
    SELECT 1 FROM messages WHERE message_id=NEW.delivery_id AND actor_key IS NOT NULL
       AND state IN ('queued', 'dispatching')
)
BEGIN
    SELECT RAISE(ABORT, 'dispatch requires an admitted message');
END;

CREATE TABLE recovery_episodes_arrival (
    episode_id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES reviews(review_id),
    run_id TEXT NOT NULL,
    lead_session_key TEXT NOT NULL,
    failed_turn_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('usage_limit','model_capacity','access')),
    state TEXT NOT NULL CHECK (state IN ('disabled','waiting','queued','started','cancelled','complete')),
    revision INTEGER NOT NULL CHECK (revision>0),
    head_sha TEXT NOT NULL CHECK (length(head_sha) IN (40,64)),
    settings_revision INTEGER NOT NULL CHECK (settings_revision>=0),
    attempted_count INTEGER NOT NULL DEFAULT 0 CHECK (attempted_count>=0),
    observed_at_ms INTEGER NOT NULL,
    due_at_ms INTEGER,
    reason TEXT,
    account_hash TEXT CHECK (length(account_hash)=64),
    capacity_hash TEXT CHECK (length(capacity_hash)=64),
    model_provider TEXT,
    root_turn_id TEXT,
    reviewer_id TEXT,
    submission_id TEXT,
    delivery_id TEXT REFERENCES messages(message_id),
    resumed_turn_id TEXT,
    FOREIGN KEY (review_id,run_id) REFERENCES runs(review_id,run_id),
    FOREIGN KEY (run_id,lead_session_key) REFERENCES runs(run_id,lead_session_key),
    UNIQUE (run_id,lead_session_key,failed_turn_id),
    CHECK (state<>'queued' OR (submission_id IS NOT NULL AND root_turn_id IS NOT NULL AND account_hash IS NOT NULL
      AND capacity_hash IS NOT NULL AND model_provider IS NOT NULL))
) STRICT;

INSERT INTO recovery_episodes_arrival (rowid, episode_id, review_id, run_id, lead_session_key,
    failed_turn_id, kind, state, revision, head_sha, settings_revision, attempted_count,
    observed_at_ms, due_at_ms, reason, account_hash, capacity_hash, model_provider, root_turn_id,
    reviewer_id, submission_id, delivery_id, resumed_turn_id)
SELECT rowid, episode_id, review_id, run_id, lead_session_key, failed_turn_id, kind, state, revision,
    head_sha, settings_revision, attempted_count, observed_at_ms, due_at_ms, reason, account_hash,
    capacity_hash, model_provider, root_turn_id, reviewer_id, submission_id, delivery_id,
    resumed_turn_id
FROM recovery_episodes;
DROP TABLE recovery_episodes;
ALTER TABLE recovery_episodes_arrival RENAME TO recovery_episodes;

CREATE INDEX recovery_due ON recovery_episodes(due_at_ms,episode_id) WHERE state='waiting';
CREATE INDEX recovery_owner ON recovery_episodes(run_id,lead_session_key,observed_at_ms DESC,episode_id DESC);
CREATE INDEX recovery_dispatch ON recovery_episodes(delivery_id);

CREATE TABLE agent_questions_arrival (
    run_id TEXT NOT NULL,
    session_key TEXT NOT NULL,
    request_id TEXT NOT NULL,
    agent_turn_id TEXT NOT NULL,
    agent_item_id TEXT NOT NULL,
    source_generation TEXT NOT NULL,
    source_position INTEGER NOT NULL CHECK (source_position >= 0),
    source_line_sha256 TEXT NOT NULL CHECK (length(source_line_sha256) = 64),
    occurred_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'submitting', 'answered', 'closed', 'unavailable')),
    answer_submission_id TEXT,
    PRIMARY KEY (session_key, agent_turn_id, agent_item_id),
    UNIQUE (session_key, request_id),
    FOREIGN KEY (run_id, session_key) REFERENCES sessions(run_id, session_key)
) STRICT, WITHOUT ROWID;

INSERT INTO agent_questions_arrival SELECT * FROM agent_questions;
DROP TABLE agent_questions;
ALTER TABLE agent_questions_arrival RENAME TO agent_questions;

CREATE INDEX agent_question_pending ON agent_questions(run_id, occurred_at_ms DESC, session_key)
    WHERE state='pending';

-- The prompts the session's plugin reported, each with its turn, while the lease was
-- authorized: a JSON array of [item, turn] pairs, so the turn of the lease's own prompt stays
-- known after the person's later prompt.
ALTER TABLE polling_leases ADD COLUMN prompt_turns TEXT
    CHECK (prompt_turns IS NULL OR json_valid(prompt_turns));
