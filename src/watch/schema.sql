CREATE TABLE IF NOT EXISTS watcher (
    singleton INTEGER PRIMARY KEY DEFAULT 1 CHECK(singleton=1),
    session INTEGER NOT NULL,
    started INTEGER NOT NULL,
    beat INTEGER NOT NULL,
    stale_after INTEGER NOT NULL,
    ready INTEGER NOT NULL DEFAULT 0,
    off_at INTEGER,
    reason TEXT
) STRICT;
CREATE TABLE IF NOT EXISTS watch_targets (
    name TEXT PRIMARY KEY,
    production INTEGER NOT NULL,
    state TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS incidents (
    id INTEGER PRIMARY KEY,
    target TEXT NOT NULL,
    production INTEGER NOT NULL,
    tracker TEXT NOT NULL,
    marker TEXT NOT NULL UNIQUE,
    details TEXT NOT NULL,
    deployment TEXT NOT NULL,
    closed_at INTEGER,
    reason TEXT,
    work TEXT NOT NULL DEFAULT '{}',
    finished INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS current_incident ON incidents(target) WHERE closed_at IS NULL;
CREATE TABLE IF NOT EXISTS watch_evidence (
    incident INTEGER NOT NULL REFERENCES incidents(id),
    source TEXT NOT NULL,
    excerpt TEXT NOT NULL,
    PRIMARY KEY(incident,source)
) STRICT;
CREATE TABLE IF NOT EXISTS watch_gaps (
    id INTEGER PRIMARY KEY,
    started INTEGER NOT NULL UNIQUE,
    ended INTEGER NOT NULL
) STRICT;
