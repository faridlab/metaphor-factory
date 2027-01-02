CREATE TABLE IF NOT EXISTS initial_steps (
    run_id INTEGER NOT NULL,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    result TEXT,
    duration_ms INTEGER,
    PRIMARY KEY(run_id, position),
    FOREIGN KEY(run_id, position) REFERENCES initial_waits(run_id, position) ON DELETE CASCADE
) STRICT;
CREATE TABLE IF NOT EXISTS event_results (
    event_id INTEGER PRIMARY KEY REFERENCES attempt_events(id) ON DELETE CASCADE,
    result TEXT,
    duration_ms INTEGER
) STRICT;
