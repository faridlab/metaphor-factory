CREATE TABLE IF NOT EXISTS fault_groups (
    tracker TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    summary TEXT NOT NULL CHECK(json_valid(summary)),
    issue_id TEXT,
    published INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(tracker, fingerprint),
    UNIQUE(tracker, issue_id)
) STRICT;

CREATE TABLE IF NOT EXISTS fault_receipts (
    tracker TEXT NOT NULL,
    event TEXT NOT NULL,
    PRIMARY KEY(tracker, event)
) STRICT;

CREATE TABLE IF NOT EXISTS fault_fixes (
    tracker TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    finished_at INTEGER NOT NULL DEFAULT (unixepoch()),
    FOREIGN KEY(tracker, fingerprint) REFERENCES fault_groups(tracker, fingerprint)
) STRICT;
