CREATE TABLE IF NOT EXISTS client_workspaces (
    name TEXT PRIMARY KEY,
    client TEXT,
    added_at INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS spaces (
    workspace TEXT NOT NULL REFERENCES client_workspaces(name),
    name TEXT NOT NULL,
    target_workspace TEXT NOT NULL,
    target_project TEXT NOT NULL,
    root TEXT NOT NULL UNIQUE,
    identity TEXT NOT NULL UNIQUE,
    repository TEXT,
    definition TEXT CHECK (definition IS NULL OR json_valid(definition)),
    tracker TEXT,
    tracker_path TEXT,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (workspace, name),
    UNIQUE (target_workspace, target_project)
) STRICT;

CREATE TABLE IF NOT EXISTS space_connections (
    workspace TEXT NOT NULL,
    user_space TEXT NOT NULL,
    used_space TEXT NOT NULL,
    reason TEXT NOT NULL,
    share_memory INTEGER NOT NULL CHECK (share_memory IN (0, 1)),
    added_at INTEGER NOT NULL,
    PRIMARY KEY (workspace, user_space, used_space),
    CHECK (user_space <> used_space),
    FOREIGN KEY (workspace, user_space) REFERENCES spaces(workspace, name) ON DELETE CASCADE,
    FOREIGN KEY (workspace, used_space) REFERENCES spaces(workspace, name) ON DELETE CASCADE
) STRICT;
