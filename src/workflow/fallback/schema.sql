CREATE TABLE IF NOT EXISTS provider_switches (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    role TEXT NOT NULL CHECK(role IN ('implement','review')),
    from_provider TEXT NOT NULL,
    to_provider TEXT NOT NULL,
    reason TEXT NOT NULL CHECK(reason IN ('not_installed','signed_out','unavailable','rate_limited','review_independence')),
    wait_seconds INTEGER CHECK(wait_seconds >= 0),
    revision TEXT,
    attempt_id INTEGER REFERENCES attempts(id),
    started_attempt INTEGER REFERENCES attempts(id),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE(run_id,role,from_provider),
    UNIQUE(run_id,role,to_provider)
) STRICT;
