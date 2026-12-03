-- An answer to an agent's question no longer ends "uncertain": it stays submitting until the
-- settling task reads the agent's record once, after the connection that carried it ended, and
-- then it is answered or closed. An uncertain answer that is the last one to its question is
-- submitting again, for that read at the first start; an older one is closed, as a later answer
-- followed it. The table is built again with its new list; the runner turns foreign keys off and
-- keeps references by name while it does (schema.rs, `rebuilding`).
UPDATE question_attempts SET state=CASE
        WHEN attempt_id IN (SELECT attempt_id FROM question_receipt_heads) THEN 'submitting'
        ELSE 'closed' END
 WHERE state='uncertain';

CREATE TABLE question_attempts_settled (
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
    state TEXT NOT NULL CHECK (state IN ('submitting', 'answered', 'closed', 'unavailable')),
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (actor_key, submission_id)
) STRICT, WITHOUT ROWID;

INSERT INTO question_attempts_settled (attempt_id, session_key, request_id, agent_turn_id,
    agent_item_id, source_generation, source_position, blocking, actor_key, submission_id,
    answer_digest, state, updated_at_ms)
SELECT attempt_id, session_key, request_id, agent_turn_id, agent_item_id, source_generation,
    source_position, blocking, actor_key, submission_id, answer_digest, state, updated_at_ms
FROM question_attempts;
DROP TABLE question_attempts;
ALTER TABLE question_attempts_settled RENAME TO question_attempts;

-- One answer in flight per question; `reserve` refuses one after an answer arrived, and lets one
-- follow an answer closed without proof, which keeps its state.
CREATE UNIQUE INDEX question_one_answer_in_flight
    ON question_attempts(session_key, agent_turn_id, agent_item_id)
    WHERE state='submitting';
