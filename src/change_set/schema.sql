CREATE TABLE IF NOT EXISTS change_sets (
    name TEXT PRIMARY KEY,
    plan TEXT NOT NULL,
    closed_by TEXT,
    closed_at INTEGER
) STRICT;

CREATE TABLE IF NOT EXISTS change_set_parts (
    name TEXT NOT NULL REFERENCES change_sets(name),
    project TEXT NOT NULL,
    run_id INTEGER REFERENCES runs(id),
    PRIMARY KEY(name,project)
) STRICT;

CREATE TABLE IF NOT EXISTS change_set_checks (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    project TEXT NOT NULL,
    label TEXT NOT NULL,
    inputs TEXT NOT NULL,
    outcome TEXT NOT NULL DEFAULT 'interrupted' CHECK(outcome IN ('interrupted','failed','passed')),
    exit_code INTEGER,
    changed TEXT,
    log_digest TEXT,
    started_at INTEGER NOT NULL DEFAULT (unixepoch()),
    finished_at INTEGER,
    FOREIGN KEY(name,project) REFERENCES change_set_parts(name,project)
) STRICT;

CREATE TABLE IF NOT EXISTS change_set_approvals (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL REFERENCES change_sets(name),
    digest TEXT NOT NULL,
    record TEXT NOT NULL,
    operator TEXT NOT NULL,
    proof TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS change_set_steps (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    project TEXT NOT NULL,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    revision TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'started' CHECK(state IN ('started','merged','not_merged','waiting_for_merge','unknown')),
    target_commit TEXT,
    published INTEGER NOT NULL DEFAULT 0 CHECK(published IN (0,1)),
    error TEXT,
    started_at INTEGER NOT NULL DEFAULT (unixepoch()),
    finished_at INTEGER,
    FOREIGN KEY(name,project) REFERENCES change_set_parts(name,project)
) STRICT;
