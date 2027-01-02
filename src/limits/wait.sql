CREATE TABLE IF NOT EXISTS provider_waits (
    provider TEXT PRIMARY KEY,
    since INTEGER NOT NULL,
    selection TEXT NOT NULL CHECK(json_valid(selection)),
    reset_at INTEGER,
    next_check INTEGER NOT NULL,
    seconds INTEGER NOT NULL,
    ended_at INTEGER,
    granted INTEGER NOT NULL DEFAULT 0 CHECK(granted IN (0,1)),
    last_outcome TEXT
) STRICT;

CREATE TABLE IF NOT EXISTS provider_wait_checks (
    id INTEGER PRIMARY KEY,
    provider TEXT NOT NULL REFERENCES provider_waits(provider),
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    outcome TEXT NOT NULL DEFAULT 'running',
    input_tokens INTEGER,
    output_tokens INTEGER,
    cost_usd REAL
) STRICT;
CREATE INDEX IF NOT EXISTS checks_today ON provider_wait_checks(provider,started_at);

CREATE TABLE IF NOT EXISTS limit_waits (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    -- A short pause can hold a queued run without ever opening an account wait.
    provider TEXT NOT NULL,
    selection TEXT CHECK(selection IS NULL OR json_valid(selection)),
    reason TEXT,
    CHECK(reason IS NOT NULL OR selection IS NOT NULL)
) STRICT;
