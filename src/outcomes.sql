CREATE TABLE IF NOT EXISTS finding_outcomes (
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    finding_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('open', 'fixed', 'dismissed')),
    sensitive INTEGER NOT NULL CHECK(sensitive IN (0, 1)),
    document TEXT NOT NULL CHECK(json_valid(document)),
    PRIMARY KEY(attempt_id, finding_id)
) STRICT;
