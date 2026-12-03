CREATE TABLE launch_attempts (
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
    agent_input_id TEXT,
    run_id TEXT REFERENCES runs,
    state TEXT NOT NULL CHECK (state IN ('pending', 'confirmed', 'rejected', 'uncertain')),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    UNIQUE (actor, submission_id),
    CHECK ((agent_id IS NULL) = (agent_home IS NULL)),
    CHECK ((agent_turn_id IS NULL) = (agent_input_id IS NULL)),
    CHECK (agent_job_id IS NULL OR agent_id IS NOT NULL),
    CHECK (state <> 'confirmed' OR needs_turn = 0 OR agent_turn_id IS NOT NULL),
    CHECK (state <> 'confirmed' OR (agent_id IS NOT NULL AND run_id IS NOT NULL)),
    CHECK (state <> 'rejected' OR agent_id IS NULL)
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX launch_attempts_agent
    ON launch_attempts(provider, agent_home, agent_id) WHERE agent_id IS NOT NULL;
CREATE INDEX launch_attempts_pending ON launch_attempts(id) WHERE state='pending';
CREATE UNIQUE INDEX launch_attempts_run ON launch_attempts(run_id) WHERE run_id IS NOT NULL;

-- Launches saved in line before they wait for a slot, so a restart enters them again. Each
-- leaves when it ends; `request` holds the canonical request bytes `request_digest` is of, until
-- the launch is cancelled while it waits: it then keeps its row, `cancelled` and without its
-- request, so a later save of the same submission is refused until the row is pruned.
CREATE TABLE launch_queue (
    actor BLOB NOT NULL CHECK (length(actor) = 32),
    submission_id TEXT NOT NULL,
    review_id TEXT NOT NULL REFERENCES reviews,
    request_digest BLOB NOT NULL CHECK (length(request_digest) = 32),
    requester TEXT NOT NULL CHECK (requester IN ('dashboard', 'agent')),
    request TEXT CHECK (request IS NULL OR json_valid(request)),
    state TEXT NOT NULL CHECK (state IN ('waiting', 'cancelled')),
    entered_at_ms INTEGER NOT NULL,
    PRIMARY KEY (actor, submission_id),
    CHECK ((state = 'cancelled') = (request IS NULL))
) STRICT, WITHOUT ROWID;

CREATE TABLE run_request_evidence (
    run_id TEXT PRIMARY KEY,
    lead_session_key TEXT NOT NULL,
    requested_model TEXT CHECK (length(CAST(requested_model AS BLOB)) BETWEEN 1 AND 256),
    requested_effort TEXT CHECK (length(CAST(requested_effort AS BLOB)) BETWEEN 1 AND 64),
    skill_name TEXT NOT NULL CHECK (length(CAST(skill_name AS BLOB)) BETWEEN 1 AND 256),
    input_slot TEXT CHECK (input_slot IN ('review_request','skill_arguments')),
    agent_turn_id TEXT CHECK (length(CAST(agent_turn_id AS BLOB)) BETWEEN 1 AND 256),
    agent_input_id TEXT CHECK (length(CAST(agent_input_id AS BLOB)) BETWEEN 1 AND 256),
    source_generation TEXT CHECK (length(source_generation)=64 AND source_generation NOT GLOB '*[^0-9a-f]*'),
    CHECK ((input_slot IS NULL) = (agent_turn_id IS NULL)
       AND (input_slot IS NULL) = (agent_input_id IS NULL)
       AND (input_slot IS NULL) = (source_generation IS NULL)),
    FOREIGN KEY (run_id, lead_session_key) REFERENCES runs(run_id, lead_session_key)
) STRICT, WITHOUT ROWID;
