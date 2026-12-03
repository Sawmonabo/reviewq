-- A desktop popup whose helper gave no answer within its wait, or whose claim a stop cut off,
-- is delivered with its reason: it may have been shown, so it is never shown again, as before,
-- and its members are marked sent. The receipts are built again without "uncertain"; the runner
-- turns foreign keys off and keeps references by name while it does (schema.rs, `rebuilding`).
UPDATE notifications SET notified_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE notified_at_ms IS NULL AND notification_id IN (
    SELECT m.notification_id FROM desktop_members m JOIN desktop_receipts d USING(receipt_id)
    WHERE d.state='uncertain');
UPDATE desktop_receipts SET state='delivered', due_at_ms=NULL WHERE state='uncertain';

CREATE TABLE desktop_receipts_answered (
    receipt_id TEXT PRIMARY KEY,
    episode_key TEXT NOT NULL UNIQUE CHECK (length(CAST(episode_key AS BLOB)) BETWEEN 1 AND 512),
    notification_id TEXT NOT NULL REFERENCES notifications(notification_id),
    state TEXT NOT NULL CHECK (state IN ('claimed', 'delivered', 'failed')),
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

INSERT INTO desktop_receipts_answered (rowid, receipt_id, episode_key, notification_id, state,
    fence, due_at_ms, reason)
SELECT rowid, receipt_id, episode_key, notification_id, state, fence, due_at_ms, reason
FROM desktop_receipts;
DROP TABLE desktop_receipts;
ALTER TABLE desktop_receipts_answered RENAME TO desktop_receipts;

CREATE INDEX desktop_receipt_notification ON desktop_receipts(notification_id);
CREATE INDEX desktop_receipt_due ON desktop_receipts(due_at_ms, receipt_id) WHERE state='failed';
