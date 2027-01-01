CREATE TABLE IF NOT EXISTS solutions (
    id INTEGER PRIMARY KEY,
    project TEXT NOT NULL,
    revision TEXT NOT NULL,
    source_run INTEGER REFERENCES runs(id),
    created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    draft TEXT NOT NULL,
    level TEXT NOT NULL DEFAULT 'project' CHECK(level IN ('project','named','own')),
    recipients TEXT NOT NULL DEFAULT '[]',
    preview TEXT,
    withdrawn INTEGER NOT NULL DEFAULT 0 CHECK(withdrawn IN (0,1))
) STRICT;

CREATE TABLE IF NOT EXISTS solution_uses (
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    solution_id INTEGER NOT NULL REFERENCES solutions(id),
    digest TEXT NOT NULL,
    PRIMARY KEY(attempt_id, solution_id)
) STRICT;
