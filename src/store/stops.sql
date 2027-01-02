CREATE TABLE IF NOT EXISTS run_stops (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    code TEXT NOT NULL,
    reason TEXT NOT NULL CHECK(length(CAST(reason AS BLOB)) BETWEEN 1 AND 300),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
) STRICT;

-- Recovery and finding decisions also update runs directly.
CREATE TRIGGER IF NOT EXISTS clear_run_stop AFTER UPDATE OF status ON runs
WHEN NEW.status NOT IN ('failed','gate_held','tracker_held','interrupted','cancelled','not_reproduced','needs_input')
BEGIN
    DELETE FROM run_stops WHERE run_id=NEW.id;
END;
