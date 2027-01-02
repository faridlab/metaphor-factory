CREATE TABLE IF NOT EXISTS contract_checks (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    run_id INTEGER NOT NULL REFERENCES runs(id),
    checked_at INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS contract_warnings (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    attempt_id INTEGER NOT NULL REFERENCES contract_checks(attempt_id),
    workspace TEXT NOT NULL,
    user_space TEXT NOT NULL,
    user_identity TEXT NOT NULL,
    used_space TEXT NOT NULL,
    used_identity TEXT NOT NULL,
    revision TEXT NOT NULL,
    delivery TEXT NOT NULL CHECK(delivery IN ('local_branch','branch','pull_request','target')),
    reason TEXT NOT NULL,
    contracts TEXT NOT NULL CHECK(json_valid(contracts)),
    files TEXT NOT NULL CHECK(json_valid(files)),
    files_total INTEGER NOT NULL CHECK(files_total > 0),
    highest_attempt_id INTEGER NOT NULL,
    warned_at INTEGER NOT NULL,
    acknowledged_at INTEGER,
    acknowledged_by TEXT,
    workspace_removed INTEGER NOT NULL DEFAULT 0 CHECK(workspace_removed IN (0,1)),
    CHECK((acknowledged_at IS NULL) = (acknowledged_by IS NULL)),
    UNIQUE(attempt_id, user_identity)
) STRICT;
