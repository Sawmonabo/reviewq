-- What a queue refresh, a sprint load or an archive sprint filter has read so far, page by page,
-- before it is published or used. Each row belongs to one owner, and deleting the owner
-- deletes its rows. Nothing outside the queue reads these tables.

CREATE TABLE staging_owners (
    owner INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('refresh', 'sprint_load', 'archive_filter'))
) STRICT;

CREATE TABLE staged_board_projects (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    board_id TEXT NOT NULL, origin TEXT NOT NULL, project_id TEXT NOT NULL,
    PRIMARY KEY (owner, origin, project_id, board_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE staged_issues (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    board_id TEXT NOT NULL, ticket_key TEXT NOT NULL, title TEXT NOT NULL,
    project_key TEXT NOT NULL, status_id TEXT NOT NULL, status TEXT NOT NULL,
    assignee TEXT, priority TEXT, estimate REAL, estimate_warning TEXT,
    PRIMARY KEY (owner, board_id, ticket_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX staged_issues_by_key ON staged_issues(owner, ticket_key, board_id);

CREATE TABLE staged_issue_sprints (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    board_id TEXT NOT NULL, ticket_key TEXT NOT NULL, sprint_id TEXT NOT NULL,
    PRIMARY KEY (owner, board_id, ticket_key, sprint_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE staged_sprints (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    board_id TEXT NOT NULL, sprint_id TEXT NOT NULL, label TEXT NOT NULL,
    active INTEGER NOT NULL,
    PRIMARY KEY (owner, board_id, sprint_id)
) STRICT, WITHOUT ROWID;

-- The open lists' rows that name a ticket of the project's boards, by list: 0 for the open
-- list and 1 for the one being merged. A row with no head commit has a NULL `head_sha` until
-- it is read on its own.
CREATE TABLE staged_listed (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    origin TEXT NOT NULL, project_id TEXT NOT NULL, iid TEXT NOT NULL,
    list INTEGER NOT NULL CHECK (list IN (0, 1)),
    project_path TEXT NOT NULL, title TEXT NOT NULL, head_sha TEXT,
    updated_at_ms INTEGER NOT NULL, author_id TEXT, author_username TEXT,
    draft INTEGER NOT NULL,
    PRIMARY KEY (owner, origin, project_id, iid, list)
) STRICT, WITHOUT ROWID;

CREATE TABLE staged_listed_links (
    owner INTEGER NOT NULL, origin TEXT NOT NULL, project_id TEXT NOT NULL,
    iid TEXT NOT NULL, list INTEGER NOT NULL,
    board_id TEXT NOT NULL, ticket_key TEXT NOT NULL,
    PRIMARY KEY (owner, origin, project_id, iid, list, board_id, ticket_key),
    FOREIGN KEY (owner, origin, project_id, iid, list) REFERENCES staged_listed ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- The open merge requests a read of what changed found naming a watched ticket, with those
-- tickets as a JSON array, each as that read last listed it.
CREATE TABLE staged_changes (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    origin TEXT NOT NULL, project_id TEXT NOT NULL, iid TEXT NOT NULL,
    keys TEXT NOT NULL, updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (owner, origin, project_id, iid)
) STRICT, WITHOUT ROWID;

-- The merge requests to publish. `discovered` is 0 for one read only because the reviewer
-- keeps it. `newer` and `changed` are decided once, at the start of the publish.
CREATE TABLE staged_reviews (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    origin TEXT NOT NULL, project_id TEXT NOT NULL, iid TEXT NOT NULL,
    project_path TEXT NOT NULL, title TEXT NOT NULL, head_sha TEXT NOT NULL,
    state TEXT NOT NULL, updated_at_ms INTEGER NOT NULL, author_id TEXT,
    author_username TEXT, draft INTEGER NOT NULL, discovered INTEGER NOT NULL,
    newer INTEGER NOT NULL DEFAULT 0, changed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (owner, origin, project_id, iid)
) STRICT, WITHOUT ROWID;

-- The board tickets each staged merge request names, and whether the open pass found it.
CREATE TABLE staged_links (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    origin TEXT NOT NULL, project_id TEXT NOT NULL, iid TEXT NOT NULL,
    board_id TEXT NOT NULL, ticket_key TEXT NOT NULL, open_pass INTEGER NOT NULL,
    PRIMARY KEY (owner, origin, project_id, iid, board_id, ticket_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX staged_links_by_ticket ON staged_links(owner, board_id, ticket_key, open_pass);

CREATE TABLE staged_review_issues (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    review_id TEXT NOT NULL, board_id TEXT NOT NULL, ticket_key TEXT NOT NULL,
    PRIMARY KEY (owner, review_id, board_id, ticket_key)
) STRICT, WITHOUT ROWID;

-- The board tickets whose closed matches wait on a project's unread history.
CREATE TABLE staged_waiting (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    board_id TEXT NOT NULL, ticket_key TEXT NOT NULL,
    PRIMARY KEY (owner, board_id, ticket_key)
) STRICT, WITHOUT ROWID;

-- The loaded sprints a refresh read again or retired, or a sprint load read.
CREATE TABLE staged_loaded_sprints (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    board_id TEXT NOT NULL, sprint_id TEXT NOT NULL, label TEXT NOT NULL,
    retired INTEGER NOT NULL,
    PRIMARY KEY (owner, board_id, sprint_id)
) STRICT, WITHOUT ROWID;

-- The tickets of a sprint: a loaded sprint's, or one an archive sprint filter chose.
CREATE TABLE staged_sprint_tickets (
    owner INTEGER NOT NULL REFERENCES staging_owners ON DELETE CASCADE,
    board_id TEXT NOT NULL, sprint_id TEXT NOT NULL, ticket_key TEXT NOT NULL,
    PRIMARY KEY (owner, board_id, sprint_id, ticket_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX staged_sprint_tickets_by_key ON staged_sprint_tickets(owner, ticket_key);
