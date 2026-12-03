-- Read by other features: reviews, review_discoveries (review_id), retained_reviews,
-- retained_review_tickets, scoped_issues, scoped_review_issues, review_reviewer_activity,
-- review_activity_evidence and queue_revision.

CREATE TABLE queue_revision (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)
) STRICT;

INSERT INTO queue_revision(singleton) VALUES (1);

CREATE TABLE reviews (
    review_id TEXT PRIMARY KEY,
    origin TEXT NOT NULL,
    project_id TEXT NOT NULL CHECK (length(project_id) BETWEEN 1 AND 255
        AND project_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    iid TEXT NOT NULL CHECK (length(iid) BETWEEN 1 AND 255
        AND iid NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    project_path TEXT NOT NULL,
    title TEXT NOT NULL,
    head_sha TEXT NOT NULL CHECK (length(head_sha) IN (40, 64)),
    state TEXT NOT NULL CHECK (state IN ('open', 'closed', 'merged')),
    updated_at_ms INTEGER NOT NULL,
    author_id TEXT CHECK (length(author_id) BETWEEN 1 AND 255
        AND author_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    author_username TEXT,
    draft INTEGER NOT NULL DEFAULT 0 CHECK (draft IN (0,1)),
    observation_cursor INTEGER NOT NULL DEFAULT 0 CHECK (observation_cursor >= 0),
    UNIQUE (origin, project_id, iid),
    CHECK ((author_id IS NULL) = (author_username IS NULL))
) STRICT;

CREATE INDEX reviews_queue_order ON reviews(updated_at_ms DESC, review_id DESC);
CREATE INDEX reviews_project_order ON reviews(origin, project_id, updated_at_ms DESC, review_id DESC);

CREATE TABLE review_discoveries (
    review_id TEXT PRIMARY KEY REFERENCES reviews(review_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE review_tracking (
    review_id TEXT PRIMARY KEY REFERENCES reviews(review_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE retained_review_tickets (
    review_id TEXT NOT NULL REFERENCES reviews(review_id) ON DELETE CASCADE,
    ticket_key TEXT NOT NULL,
    title TEXT NOT NULL,
    verified_cursor INTEGER NOT NULL CHECK (verified_cursor >= 0),
    PRIMARY KEY (review_id, ticket_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX retained_review_tickets_key ON retained_review_tickets(ticket_key, review_id);

CREATE VIEW retained_reviews AS
    SELECT review_id FROM review_tracking
    UNION ALL SELECT review_id FROM runs
    UNION ALL SELECT review_id FROM review_decisions
    UNION ALL SELECT review_id FROM notifications;

CREATE TABLE review_signals (
    review_id TEXT PRIMARY KEY REFERENCES reviews(review_id) ON DELETE CASCADE,
    settings_revision INTEGER NOT NULL CHECK (settings_revision >= 0),
    source_sha TEXT NOT NULL CHECK (length(source_sha) IN (40,64)),
    personal_approval INTEGER CHECK (personal_approval IN (0,1)),
    our_comments INTEGER NOT NULL CHECK (our_comments >= 0),
    observed_at_ms INTEGER NOT NULL,
    our_threads INTEGER CHECK (our_threads >= 0),
    open_threads INTEGER CHECK (open_threads BETWEEN 0 AND our_threads),
    CHECK (our_threads IS NOT NULL OR open_threads IS NULL)
) STRICT, WITHOUT ROWID;

CREATE TABLE review_reviewer_activity (
    review_id TEXT PRIMARY KEY REFERENCES reviews(review_id) ON DELETE CASCADE,
    settings_revision INTEGER NOT NULL CHECK (settings_revision >= 0),
    source_sha TEXT NOT NULL CHECK (length(source_sha) IN (40,64)),
    latest_comment_at_ms INTEGER,
    observed_at_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE scoped_issues (
    board_id TEXT NOT NULL CHECK (length(board_id) BETWEEN 1 AND 255
        AND board_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    ticket_key TEXT NOT NULL,
    title TEXT NOT NULL,
    project_key TEXT NOT NULL,
    status_id TEXT NOT NULL CHECK (length(status_id) BETWEEN 1 AND 255
        AND status_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    status TEXT NOT NULL,
    assignee TEXT,
    priority TEXT,
    estimate REAL CHECK (estimate >= 0),
    estimate_warning TEXT,
    PRIMARY KEY (board_id, ticket_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX scoped_issues_key ON scoped_issues(ticket_key, board_id);

CREATE TABLE scoped_sprints (
    board_id TEXT NOT NULL CHECK (length(board_id) BETWEEN 1 AND 255
        AND board_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    sprint_id TEXT NOT NULL CHECK (length(sprint_id) BETWEEN 1 AND 255
        AND sprint_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    label TEXT NOT NULL,
    active INTEGER NOT NULL CHECK (active IN (0,1)),
    PRIMARY KEY (board_id, sprint_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE scoped_issue_sprints (
    board_id TEXT NOT NULL,
    ticket_key TEXT NOT NULL,
    sprint_id TEXT NOT NULL,
    PRIMARY KEY (board_id, ticket_key, sprint_id),
    FOREIGN KEY (board_id, ticket_key) REFERENCES scoped_issues ON DELETE CASCADE,
    FOREIGN KEY (board_id, sprint_id) REFERENCES scoped_sprints ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE scoped_review_issues (
    review_id TEXT NOT NULL REFERENCES reviews ON DELETE CASCADE,
    board_id TEXT NOT NULL,
    ticket_key TEXT NOT NULL,
    PRIMARY KEY (review_id, board_id, ticket_key),
    FOREIGN KEY (board_id, ticket_key) REFERENCES scoped_issues ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX scoped_review_issues_key ON scoped_review_issues(ticket_key, board_id, review_id);

CREATE TABLE loaded_sprints (
    board_id TEXT NOT NULL REFERENCES settings_boards(board_id) ON DELETE CASCADE,
    sprint_id TEXT NOT NULL CHECK (length(sprint_id) BETWEEN 1 AND 255
        AND sprint_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    label TEXT NOT NULL,
    PRIMARY KEY (board_id,sprint_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE loaded_sprint_issues (
    board_id TEXT NOT NULL,
    sprint_id TEXT NOT NULL,
    ticket_key TEXT NOT NULL,
    PRIMARY KEY (board_id,sprint_id,ticket_key),
    FOREIGN KEY (board_id,sprint_id) REFERENCES loaded_sprints ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE queue_refresh_attempts (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    settings_revision INTEGER NOT NULL CHECK (settings_revision >= 0),
    state TEXT NOT NULL CHECK (state IN ('running', 'succeeded', 'failed', 'superseded')),
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    total_rows INTEGER CHECK (total_rows >= 0),
    error TEXT CHECK (error IN ('unavailable', 'too_large', 'interrupted', 'catching_up', 'refused',
        'wrong_address', 'gateway_page', 'bot_check', 'refused_page', 'wait')),
    error_provider TEXT
        CHECK (length(error_provider) BETWEEN 1 AND 32 AND error_provider NOT GLOB '*[^a-z0-9-]*'),
    CHECK ((finished_at_ms IS NULL) = (state = 'running')),
    CHECK ((total_rows IS NOT NULL) = (state = 'succeeded')),
    CHECK ((error IS NOT NULL) = (state = 'failed')),
    CHECK (error_provider IS NULL OR error IN ('refused', 'wrong_address', 'gateway_page',
        'bot_check', 'refused_page', 'wait'))
) STRICT;

CREATE UNIQUE INDEX queue_refresh_attempts_one_running ON queue_refresh_attempts(state)
    WHERE state='running';

CREATE TABLE project_history (
    origin TEXT NOT NULL,
    project_id TEXT NOT NULL,
    watermark_ms INTEGER NOT NULL,
    valid INTEGER NOT NULL CHECK(valid IN (0,1)),
    resume_ms INTEGER,
    PRIMARY KEY(origin, project_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE project_history_rows (
    origin TEXT NOT NULL,
    project_id TEXT NOT NULL,
    iid TEXT NOT NULL CHECK (length(iid) BETWEEN 1 AND 255
        AND iid NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    title TEXT NOT NULL,
    branch TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(origin, project_id, iid),
    FOREIGN KEY(origin, project_id) REFERENCES project_history ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE project_history_keys (
    origin TEXT NOT NULL,
    project_id TEXT NOT NULL,
    iid TEXT NOT NULL,
    ticket_key TEXT NOT NULL,
    PRIMARY KEY(origin, project_id, ticket_key, iid),
    FOREIGN KEY(origin, project_id, iid) REFERENCES project_history_rows ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX project_history_key_parent ON project_history_keys(origin,project_id,iid);

CREATE TABLE discussion_epochs (
    review_id TEXT PRIMARY KEY REFERENCES reviews(review_id) ON DELETE CASCADE,
    cursor INTEGER NOT NULL,
    denied_settings INTEGER,
    observed_cursor INTEGER,
    observed_settings INTEGER,
    observed_at_ms INTEGER,
    fingerprint BLOB CHECK (fingerprint IS NULL OR length(fingerprint) = 32),
    CHECK ((observed_cursor IS NULL) = (observed_settings IS NULL)
       AND (observed_cursor IS NULL) = (observed_at_ms IS NULL)
       AND (observed_cursor IS NULL) = (fingerprint IS NULL))
) STRICT;

CREATE VIEW review_activity_evidence AS
    SELECT r.review_id, r.state='open' AS is_open,
      x.run_id, x.lead_session_key, lead.state AS host_activity,
      coalesce(r.author_id=(SELECT identity_id FROM connections WHERE kind='git_hosting')
         OR EXISTS (SELECT 1 FROM settings_reviewers u WHERE u.reviewer_id=r.author_id),0) AS own,
      s.personal_approval, coalesce(s.our_comments,0) AS our_comments,
      (SELECT count(*) FROM notifications n WHERE n.review_id=r.review_id AND n.source='git_hosting'
         AND n.kind IN ('reply','edited_reply') AND n.read_at_ms IS NULL AND n.dismissed=0) AS unread_replies,
      (EXISTS (SELECT 1 FROM active_sessions n JOIN runs nr USING(run_id)
         WHERE nr.review_id=r.review_id AND n.questions_pending=1
          AND (nr.run_id=x.run_id OR EXISTS (SELECT 1 FROM notifications q
             WHERE q.session_key=n.session_key AND q.run_id=n.run_id AND q.kind='agent_question'
               AND q.occurred_at_ms>=x.started_at_ms)))
       OR EXISTS (SELECT 1 FROM agent_questions q
                  WHERE q.run_id=x.run_id AND q.state='pending')) AS has_questions,
      EXISTS (SELECT 1 FROM active_sessions n JOIN runs nr USING(run_id)
         WHERE nr.review_id=r.review_id AND n.questions_pending=1 AND n.state='blocked'
          AND (nr.run_id=x.run_id OR EXISTS (SELECT 1 FROM notifications q
             WHERE q.session_key=n.session_key AND q.run_id=n.run_id AND q.kind='agent_question'
               AND q.occurred_at_ms>=x.started_at_ms))) AS blocking_question,
      EXISTS (SELECT 1 FROM active_sessions n WHERE n.run_id=x.run_id
         AND n.state='working') AS family_working,
      EXISTS (SELECT 1 FROM active_sessions n WHERE n.run_id=x.run_id
         AND n.state='failed') AS family_failed,
      action.state AS action_state, action.intent AS action_intent,
      EXISTS (SELECT 1 FROM report_delivery_failures f WHERE f.run_id=x.run_id
         AND f.state='unresolved') AS report_failed,
      coalesce((SELECT batch.state FROM followup_batches batch JOIN followup_monitors monitor USING(review_id)
         WHERE batch.review_id=r.review_id AND batch.generation=monitor.generation AND monitor.state='enabled'
           AND batch.authority_verified=1 AND batch.state IN ('pending','reserved','executing','reconciliation')
         ORDER BY CASE batch.state WHEN 'reconciliation' THEN 0 WHEN 'executing' THEN 1 ELSE 2 END,
                  batch.latest_observed_at_ms DESC,batch.batch_id DESC LIMIT 1),
        (SELECT 'ready' FROM pending_followup_results pending
         WHERE pending.review_id=r.review_id LIMIT 1)) AS followup_state,
      EXISTS (SELECT 1 FROM messages m WHERE m.run_id=x.run_id AND m.state='uncertain') AS uncertain_delivery,
      (SELECT state FROM recovery_episodes k WHERE k.run_id=x.run_id AND k.lead_session_key=x.lead_session_key
          AND k.head_sha=r.head_sha AND k.settings_revision=(SELECT revision FROM settings_revision WHERE singleton=1)
          ORDER BY k.observed_at_ms DESC,k.episode_id DESC LIMIT 1) AS recovery_state,
      EXISTS (SELECT 1 FROM notifications n WHERE n.review_id=r.review_id AND n.kind='approval_withdrawn'
         AND n.ordinal > coalesce(handled.source_ordinal,0)) AS approval_withdrawn,
      EXISTS (SELECT 1 FROM notifications n WHERE n.review_id=r.review_id AND n.source='git_hosting'
         AND n.kind IN ('reply','edited_reply','reopened','resolved','approval_withdrawn')
         AND n.ordinal > coalesce(handled.source_ordinal,0)) AS pending_source,
      EXISTS (SELECT 1 FROM report_heads h JOIN report_versions v USING(run_id,receipt_id)
         WHERE h.run_id=x.run_id
           AND (v.verdict<>'request_changes' OR ra.latest_comment_at_ms IS NULL OR ra.latest_comment_at_ms<x.started_at_ms)
           AND NOT EXISTS (SELECT 1 FROM review_handled_reports k
            WHERE k.review_id=r.review_id AND k.run_id=h.run_id AND k.attention_receipt_id=v.attention_receipt_id)) AS pending_report,
      CASE WHEN d.reviewed_sha=r.head_sha THEN d.disposition END AS current_decision,
      d.disposition, d.reviewed_sha,
      report.full_mr_reviewed_sha, report.coverage,
      coalesce(d.reviewed_at_ms IS NOT NULL OR report.full_mr_reviewed_sha IS NOT NULL,0) AS hide_reviewed,
      coalesce(d.reviewed_sha<>r.head_sha OR report.full_mr_reviewed_sha<>r.head_sha,
         d.reviewed_sha<>r.head_sha,report.full_mr_reviewed_sha<>r.head_sha,0) AS changed_after_handoff,
      coalesce((SELECT s.session_key FROM active_sessions s JOIN runs z USING(run_id)
          WHERE z.review_id=r.review_id
          AND (s.run_id=x.run_id OR (s.questions_pending=1 AND EXISTS (
             SELECT 1 FROM notifications q WHERE q.run_id=s.run_id AND q.session_key=s.session_key
                AND q.kind='agent_question' AND q.occurred_at_ms>=x.started_at_ms)))
          AND (s.questions_pending=1 OR s.state IN ('blocked','working','failed')
               OR EXISTS (SELECT 1 FROM agent_questions q WHERE q.run_id=x.run_id
                   AND q.session_key=s.session_key AND q.state='pending'))
          ORDER BY CASE WHEN s.state='blocked' AND s.questions_pending=1 THEN 0
                        WHEN s.state='blocked' THEN 1
                        WHEN s.session_key=x.lead_session_key AND s.state='working' THEN 2
                        WHEN s.state='working' THEN 3 WHEN s.questions_pending=1 THEN 4
                        WHEN EXISTS (SELECT 1 FROM agent_questions q WHERE q.run_id=x.run_id
                            AND q.session_key=s.session_key AND q.state='pending') THEN 5 ELSE 6 END,
                   s.session_key LIMIT 1), x.lead_session_key) AS focus_session,
      max(coalesce(x.started_at_ms,0),coalesce(action.updated_at_ms,0),coalesce(report.published_at_ms,0),
          coalesce((SELECT n.occurred_at_ms FROM notifications n WHERE n.review_id=r.review_id
             ORDER BY n.occurred_at_ms DESC LIMIT 1),0)) AS last_activity
    FROM reviews r
    LEFT JOIN runs x ON x.run_id=(SELECT run_id FROM runs WHERE review_id=r.review_id
         ORDER BY started_at_ms DESC,run_id DESC LIMIT 1)
    LEFT JOIN active_sessions lead ON lead.session_key=x.lead_session_key
    LEFT JOIN review_decisions d ON d.review_id=r.review_id
    LEFT JOIN review_handled_frontiers handled ON handled.review_id=r.review_id
    LEFT JOIN review_signals s ON s.review_id=r.review_id AND s.source_sha=r.head_sha
       AND s.settings_revision=(SELECT revision FROM settings_revision WHERE singleton=1)
    LEFT JOIN review_reviewer_activity ra ON ra.review_id=r.review_id AND ra.source_sha=r.head_sha
       AND ra.settings_revision=(SELECT revision FROM settings_revision WHERE singleton=1)
    LEFT JOIN report_heads h ON h.run_id=x.run_id
    LEFT JOIN report_versions report ON (report.run_id,report.receipt_id)=(h.run_id,h.receipt_id)
    LEFT JOIN action_heads ah ON ah.run_id=x.run_id
    LEFT JOIN actions action ON action.action_id=ah.action_id AND action.reviewed_sha=r.head_sha;

CREATE VIEW review_activity AS
    SELECT e.*, (SELECT run_id FROM sessions s WHERE s.session_key=e.focus_session) AS focus_run, reviewq_stage(
        is_open,run_id IS NOT NULL,host_activity,blocking_question,has_questions,family_working,family_failed,
        action_state,action_intent,report_failed,followup_state,uncertain_delivery,personal_approval,
        approval_withdrawn,pending_source,pending_report,current_decision,our_comments>0,recovery_state
    ) AS stage_reason,
    reviewq_queue_state(is_open,personal_approval,pending_source,changed_after_handoff,current_decision,our_comments>0) AS queue_state
    FROM review_activity_evidence e;
