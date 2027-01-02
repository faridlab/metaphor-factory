CREATE TABLE IF NOT EXISTS integration_rechecks (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    approved_revision TEXT NOT NULL,
    approved_base TEXT NOT NULL,
    target_revision TEXT NOT NULL,
    final_revision TEXT,
    outcome TEXT NOT NULL CHECK(outcome IN
        ('unchanged','already_merged','rewritten','conflict','changed','gates_failed','kept')),
    patch_id TEXT,
    detail TEXT NOT NULL CHECK(json_valid(detail)),
    exception_operator TEXT,
    skipped_run INTEGER REFERENCES runs(id),
    merged_at TEXT,
    returned_at TEXT,
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE(attempt_id, target_revision),
    FOREIGN KEY (run_id, attempt_id) REFERENCES approvals(run_id, attempt_id)
) STRICT;
