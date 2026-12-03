-- One row once Codex's stop hook has reported on this installation.
CREATE TABLE codex_stop_hook_reported (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1)
) STRICT;
