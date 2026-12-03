-- An action no longer asks the reviewer about a retry whose delivery was uncertain: an open one
-- waits for its retry, which its message settles, with no check due meanwhile, as a retry does.
UPDATE actions SET
    state=CASE WHEN state='needs_input' THEN 'retry_wait' ELSE state END,
    due_at_ms=CASE WHEN state='needs_input' THEN NULL ELSE due_at_ms END,
    reason=NULL, revision=revision+1
 WHERE reason='publication_delivery_uncertain';
