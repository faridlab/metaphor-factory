CREATE TABLE IF NOT EXISTS rewrite_runs (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    report_id INTEGER NOT NULL REFERENCES local_reports(run_id),
    hash TEXT NOT NULL,
    base TEXT NOT NULL,
    policy TEXT,
    ids TEXT NOT NULL CHECK(json_valid(ids)),
    old_gate TEXT,
    operator TEXT,
    receipts TEXT CHECK(json_valid(receipts) OR receipts IS NULL),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK((operator IS NULL AND old_gate IS NOT NULL AND policy IS NOT NULL)
        OR (operator IS NOT NULL AND old_gate IS NULL AND ids='[]'))
) STRICT;
CREATE INDEX IF NOT EXISTS rewrite_inventory ON rewrite_runs(report_id, run_id);
