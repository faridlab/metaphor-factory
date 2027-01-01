CREATE TABLE IF NOT EXISTS local_reports (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    source TEXT NOT NULL,
    document TEXT NOT NULL CHECK(json_valid(document)),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
) STRICT;
