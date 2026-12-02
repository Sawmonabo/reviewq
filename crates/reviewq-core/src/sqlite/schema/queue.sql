CREATE VIEW review_active_sessions AS
    SELECT s.*, c.seen_at_ms AS companion_at_ms FROM sessions s
    JOIN runs r ON r.run_id=s.run_id
    LEFT JOIN claude_companions c ON c.session_key=r.lead_session_key
    LEFT JOIN claude_children child ON child.session_key=s.session_key
    WHERE s.provider <> 'claude'
       OR (NOT reviewq_companion_gone(c.seen_at_ms) AND
           (s.parent_session_key IS NULL OR child.companion_generation=c.generation));
