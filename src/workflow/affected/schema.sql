CREATE TABLE IF NOT EXISTS gate_decisions (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    artifact TEXT NOT NULL,
    revision TEXT NOT NULL,
    gate TEXT NOT NULL,
    outcome TEXT NOT NULL,
    reason TEXT,
    cache_key TEXT,
    receipt_sha256 TEXT NOT NULL,
    tests TEXT,
    held INTEGER NOT NULL DEFAULT 0 CHECK(held IN (0,1)),
    UNIQUE(run_id, artifact)
) STRICT;
CREATE INDEX IF NOT EXISTS gate_cache ON gate_decisions(cache_key) WHERE cache_key IS NOT NULL;
