CREATE TABLE IF NOT EXISTS instruction_reports (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    project TEXT NOT NULL,
    report TEXT NOT NULL CHECK(json_valid(report)),
    question TEXT,
    posted INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE IF NOT EXISTS instruction_decisions (
    project TEXT NOT NULL,
    conflict TEXT NOT NULL,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    operator TEXT NOT NULL,
    reason TEXT NOT NULL,
    action TEXT NOT NULL CHECK(action IN ('local','keep_restriction','ignore')),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY(project,conflict)
) STRICT;
