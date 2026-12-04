-- An interrupt is open (`reserved`) until it ends `interrupted` or `rejected`; "deferred" and
-- "uncertain" are no longer written. An open stop of an agent with no job is checked again by the
-- settling task at `check_at_ms`; on an open stop of an agent with a job, `check_at_ms` marks that
-- ReviewQ's own records show the turn over, for one read of the agent's job list, and
-- `presence_generation` is the presence generation that held the turn when it was pressed. Every
-- open, deferred or uncertain row is open again: one with no job is checked at once, and one with a
-- job has no generation. The table is built again with its new list; the runner turns foreign keys
-- off and keeps references by name while it does (schema.rs, `rebuilding`).
CREATE TABLE interrupts_ended (
    run_id TEXT NOT NULL,
    lead_session_key TEXT NOT NULL,
    agent_turn_id TEXT NOT NULL,
    agent_job_id TEXT CHECK (agent_job_id IS NULL OR length(agent_job_id) BETWEEN 1 AND 64),
    state TEXT NOT NULL CHECK (state IN ('reserved','interrupted','rejected')),
    check_at_ms INTEGER,
    presence_generation TEXT,
    PRIMARY KEY (run_id,lead_session_key,agent_turn_id),
    FOREIGN KEY (run_id,lead_session_key) REFERENCES runs(run_id,lead_session_key)
) STRICT, WITHOUT ROWID;

INSERT INTO interrupts_ended (run_id, lead_session_key, agent_turn_id, agent_job_id, state,
    check_at_ms, presence_generation)
SELECT run_id, lead_session_key, agent_turn_id, agent_job_id,
    CASE WHEN state IN ('reserved','uncertain','deferred') THEN 'reserved' ELSE state END,
    CASE WHEN state IN ('reserved','uncertain','deferred') AND agent_job_id IS NULL
        THEN CAST(unixepoch('subsec')*1000 AS INTEGER) END,
    NULL
FROM interrupts;
DROP TABLE interrupts;
ALTER TABLE interrupts_ended RENAME TO interrupts;
