-- A follow-up batch no longer waits in `reconciliation`: a batch whose delivery the agent
-- refused is cancelled, and its members were offered to a new pending batch when it was refused.
-- A batch held for an uncertain delivery stays reserved and follows its message. The runner
-- turns foreign keys off and keeps references by name while the table is built again
-- (schema.rs, `rebuilding`).

UPDATE followup_batches SET state='cancelled', holds_slot=0
 WHERE state='reconciliation'
    OR (hold_reason='followup_reconciliation_pending' AND state NOT IN ('completed','cancelled'));
UPDATE followup_batches SET hold_reason=NULL WHERE hold_reason='followup_delivery_uncertain';

CREATE TABLE followup_batches_arrival (
    batch_id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES followup_monitors(review_id),
    run_id TEXT,
    lead_session_key TEXT,
    generation INTEGER NOT NULL CHECK (generation > 0),
    state TEXT NOT NULL CHECK (state IN (
        'pending', 'reserved', 'executing', 'completed', 'cancelled')),
    source_sha TEXT CHECK (length(source_sha) IN (40, 64)),
    target_sha TEXT CHECK (length(target_sha) IN (40, 64)),
    base_receipt_id TEXT,
    disposition_version INTEGER CHECK (disposition_version >= 0),
    private_manifest TEXT CHECK (json_valid(private_manifest)),
    authority_verified INTEGER NOT NULL CHECK (authority_verified IN (0, 1)),
    holds_slot INTEGER NOT NULL CHECK (holds_slot IN (0, 1)),
    manual_requested INTEGER NOT NULL DEFAULT 0 CHECK (manual_requested IN (0, 1)),
    hold_reason TEXT CHECK (length(CAST(hold_reason AS BLOB)) <= 1024),
    submission_id TEXT,
    agent_turn_id TEXT,
    continuation_turn_id TEXT,
    due_at_ms INTEGER,
    first_observed_at_ms INTEGER NOT NULL,
    latest_observed_at_ms INTEGER NOT NULL CHECK (latest_observed_at_ms >= first_observed_at_ms),
    completed_at_ms INTEGER,
    UNIQUE (review_id, batch_id),
    FOREIGN KEY (review_id, run_id) REFERENCES runs(review_id, run_id),
    FOREIGN KEY (run_id, lead_session_key) REFERENCES runs(run_id, lead_session_key),
    FOREIGN KEY (run_id, base_receipt_id) REFERENCES report_versions(run_id, receipt_id),
    CHECK (holds_slot=0 OR (authority_verified=1 AND state IN ('reserved','executing'))),
    CHECK (lead_session_key IS NULL OR run_id IS NOT NULL),
    CHECK (authority_verified=0 OR (run_id IS NOT NULL AND lead_session_key IS NOT NULL))
) STRICT;

INSERT INTO followup_batches_arrival (rowid, batch_id, review_id, run_id, lead_session_key,
    generation, state, source_sha, target_sha, base_receipt_id, disposition_version,
    private_manifest, authority_verified, holds_slot, manual_requested, hold_reason,
    submission_id, agent_turn_id, continuation_turn_id, due_at_ms, first_observed_at_ms,
    latest_observed_at_ms, completed_at_ms)
SELECT rowid, batch_id, review_id, run_id, lead_session_key, generation, state, source_sha,
    target_sha, base_receipt_id, disposition_version, private_manifest, authority_verified,
    holds_slot, manual_requested, hold_reason, submission_id, agent_turn_id, continuation_turn_id,
    due_at_ms, first_observed_at_ms, latest_observed_at_ms, completed_at_ms
FROM followup_batches;
DROP TABLE followup_batches;
ALTER TABLE followup_batches_arrival RENAME TO followup_batches;

CREATE UNIQUE INDEX followup_one_pending ON followup_batches(review_id)
    WHERE state='pending' AND authority_verified=1;
CREATE UNIQUE INDEX followup_one_active ON followup_batches(review_id)
    WHERE state IN ('reserved', 'executing') AND authority_verified=1;
CREATE INDEX followup_due ON followup_batches(due_at_ms, batch_id)
    WHERE state='pending' AND authority_verified=1;
CREATE INDEX followup_review_order ON followup_batches(review_id, latest_observed_at_ms DESC, batch_id DESC);
CREATE INDEX followup_run_owner ON followup_batches(run_id, base_receipt_id);
