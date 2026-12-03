CREATE TABLE connections (
    kind TEXT PRIMARY KEY CHECK (kind IN ('git_hosting', 'issue_tracker')),
    provider TEXT NOT NULL
        CHECK (length(provider) BETWEEN 1 AND 32 AND provider NOT GLOB '*[^a-z0-9-]*'),
    origin TEXT NOT NULL CHECK (length(CAST(origin AS BLOB)) BETWEEN 1 AND 512),
    identity_id TEXT NOT NULL CHECK (length(CAST(identity_id AS BLOB)) BETWEEN 1 AND 512),
    identity_label TEXT NOT NULL CHECK (length(CAST(identity_label AS BLOB)) BETWEEN 1 AND 512),
    tenant TEXT CHECK (length(tenant) = 36),
    fields TEXT NOT NULL CHECK (json_valid(fields) AND json_type(fields) = 'object')
) STRICT, WITHOUT ROWID;

CREATE TABLE credentials (
    kind TEXT PRIMARY KEY REFERENCES connections(kind),
    token TEXT NOT NULL CHECK (length(CAST(token AS BLOB)) BETWEEN 1 AND 8192)
) STRICT, WITHOUT ROWID;

CREATE TABLE settings_repositories (
    project_id TEXT NOT NULL PRIMARY KEY CHECK (length(project_id) BETWEEN 1 AND 255
        AND project_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    path TEXT NOT NULL,
    checkout BLOB,
    common_dir BLOB,
    board_selection TEXT NOT NULL CHECK (board_selection IN ('selected', 'any')),
    CHECK ((checkout IS NULL) = (common_dir IS NULL))
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX settings_repositories_checkout
    ON settings_repositories(common_dir) WHERE common_dir IS NOT NULL;

CREATE TABLE settings_repository_skills (
    project_id TEXT NOT NULL REFERENCES settings_repositories(project_id) ON DELETE CASCADE,
    provider TEXT NOT NULL
        CHECK (length(provider) BETWEEN 1 AND 32 AND provider NOT GLOB '*[^a-z0-9-]*'),
    skill TEXT NOT NULL,
    skill_path BLOB NOT NULL,
    PRIMARY KEY (project_id, provider)
) STRICT, WITHOUT ROWID;

CREATE TABLE settings_boards (
    scope_id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL UNIQUE CHECK (length(board_id) BETWEEN 1 AND 255
        AND board_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    label TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('scrum', 'kanban')),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    projects TEXT NOT NULL CHECK (json_valid(projects)),
    statuses TEXT NOT NULL CHECK (json_valid(statuses)),
    issue_tracker_projects TEXT NOT NULL CHECK (json_valid(issue_tracker_projects)),
    filter_id TEXT CHECK (length(filter_id) BETWEEN 1 AND 255
        AND filter_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    estimate_field TEXT
) STRICT, WITHOUT ROWID;

CREATE TABLE settings_reviewers (
    reviewer_id TEXT NOT NULL PRIMARY KEY CHECK (length(reviewer_id) BETWEEN 1 AND 255
        AND reviewer_id NOT GLOB '*[^-.0-9A-Z_a-z~]*')
) STRICT, WITHOUT ROWID;

CREATE TABLE settings_projects (
    origin TEXT NOT NULL,
    project_id TEXT NOT NULL CHECK (length(project_id) BETWEEN 1 AND 255
        AND project_id NOT GLOB '*[^-.0-9A-Z_a-z~]*'),
    PRIMARY KEY (origin, project_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE settings_revision (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)
) STRICT;

INSERT INTO settings_revision(singleton) VALUES (1);
