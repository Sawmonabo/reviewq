-- A launch no longer ends "uncertain": a launch that reached its agent stays pending until the
-- settling task reads the agent's own record, then it is confirmed or rejected. A rejected
-- launch whose request was written to the agent keeps its conversation and run while the agent's
-- server that held the request lives, as its record may still show the launch. The table is built
-- again with its new list; the runner turns foreign keys off and keeps references by name while
-- it does (schema.rs, `rebuilding`).
--
-- Every attempt that exists now is marked: one still pending has no stored server identity, so
-- the settling task settles it with one read of the agent's record at the first start.
UPDATE launch_attempts SET state='pending' WHERE state='uncertain';

CREATE TABLE launch_attempts_settled (
    id TEXT PRIMARY KEY,
    actor BLOB NOT NULL CHECK (length(actor) = 32),
    submission_id TEXT NOT NULL,
    review_id TEXT NOT NULL REFERENCES reviews,
    request_digest BLOB NOT NULL CHECK (length(request_digest) = 32),
    settings_revision INTEGER NOT NULL CHECK (settings_revision >= 0),
    source_sha TEXT NOT NULL,
    provider TEXT NOT NULL CHECK (length(provider) BETWEEN 1 AND 32 AND provider NOT GLOB '*[^a-z0-9-]*'),
    -- Whether the agent confirms a launch with the first turn of its session, written when the
    -- attempt is made.
    needs_turn INTEGER NOT NULL CHECK (needs_turn IN (0, 1)),
    checkout BLOB NOT NULL,
    common_dir BLOB NOT NULL,
    requested_model TEXT,
    requested_effort TEXT,
    invocation TEXT NOT NULL CHECK (json_valid(invocation) AND length(CAST(invocation AS BLOB)) <= 153600),
    -- Where the agent's own launch can be found again, as the agent saves it before it starts:
    -- for an agent that saves one, its home, the session name and the job.
    agent_locator TEXT CHECK (agent_locator IS NULL OR json_valid(agent_locator)),
    observed_model TEXT,
    observed_effort TEXT,
    agent_home BLOB,
    agent_id TEXT,
    agent_job_id TEXT,
    agent_turn_id TEXT,
    -- NULL in a confirmed attempt with a turn only when the agent's reply named the turn and its
    -- record shows no input ID, as on an agent version whose items carry none.
    agent_input_id TEXT,
    run_id TEXT REFERENCES runs,
    state TEXT NOT NULL CHECK (state IN ('pending', 'confirmed', 'rejected')),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    -- The agent's server process that took the conversation, as the agent names it, written when
    -- the run is registered: the watch of a rejected launch ends once it is gone.
    server_process TEXT CHECK (length(CAST(server_process AS BLOB)) BETWEEN 1 AND 256),
    -- Set only by this step, on every attempt that existed when it ran.
    converted INTEGER NOT NULL DEFAULT 0 CHECK (converted IN (0, 1)),
    -- What a read of the written first turn hands the next one while the attempt is open: the
    -- turn the agent's reply or record named, when the first turn was written, in Unix
    -- milliseconds, just before the write, the agent's error reply, its code and its data as
    -- JSON, and how far the search of the agent's record got, in the agent's own terms: the
    -- newest part covered, where the walk goes on, the part being read, where in it and how
    -- many items a page of it asks for, and whether the walk reached its end.
    turn_id TEXT CHECK (length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 256),
    sent_at_ms INTEGER,
    reply_code INTEGER,
    reply_data TEXT,
    read_head TEXT CHECK (length(CAST(read_head AS BLOB)) BETWEEN 1 AND 2048),
    read_cursor TEXT CHECK (length(CAST(read_cursor AS BLOB)) BETWEEN 1 AND 2048),
    read_part TEXT CHECK (length(CAST(read_part AS BLOB)) BETWEEN 1 AND 2048),
    read_items TEXT CHECK (length(CAST(read_items AS BLOB)) BETWEEN 1 AND 2048),
    read_page INTEGER CHECK (read_page BETWEEN 0 AND 64),
    read_complete INTEGER NOT NULL DEFAULT 0 CHECK (read_complete IN (0, 1)),
    UNIQUE (actor, submission_id),
    CHECK (reply_data IS NULL OR reply_code IS NOT NULL),
    CHECK ((agent_id IS NULL) = (agent_home IS NULL)),
    CHECK (agent_input_id IS NULL OR agent_turn_id IS NOT NULL),
    CHECK (agent_job_id IS NULL OR agent_id IS NOT NULL),
    CHECK (state <> 'confirmed' OR needs_turn = 0 OR agent_turn_id IS NOT NULL),
    CHECK (state <> 'confirmed' OR (agent_id IS NOT NULL AND run_id IS NOT NULL)),
    CHECK (state <> 'rejected' OR agent_id IS NULL OR (needs_turn = 1 AND agent_turn_id IS NULL))
) STRICT, WITHOUT ROWID;

INSERT INTO launch_attempts_settled (id, actor, submission_id, review_id, request_digest,
    settings_revision, source_sha, provider, needs_turn, checkout, common_dir, requested_model,
    requested_effort, invocation, agent_locator, observed_model, observed_effort, agent_home,
    agent_id, agent_job_id, agent_turn_id, agent_input_id, run_id, state, created_at_ms,
    updated_at_ms, converted)
SELECT id, actor, submission_id, review_id, request_digest, settings_revision, source_sha,
    provider, needs_turn, checkout, common_dir, requested_model, requested_effort, invocation,
    agent_locator, observed_model, observed_effort, agent_home, agent_id, agent_job_id,
    agent_turn_id, agent_input_id, run_id, state, created_at_ms, updated_at_ms, 1
FROM launch_attempts;
DROP TABLE launch_attempts;
ALTER TABLE launch_attempts_settled RENAME TO launch_attempts;

CREATE UNIQUE INDEX launch_attempts_agent
    ON launch_attempts(provider, agent_home, agent_id) WHERE agent_id IS NOT NULL;
CREATE INDEX launch_attempts_pending ON launch_attempts(id) WHERE state='pending';
CREATE UNIQUE INDEX launch_attempts_run ON launch_attempts(run_id) WHERE run_id IS NOT NULL;
