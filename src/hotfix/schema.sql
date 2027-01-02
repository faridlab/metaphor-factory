CREATE TABLE IF NOT EXISTS hotfixes (
    run INTEGER PRIMARY KEY REFERENCES runs(id),
    incident INTEGER NOT NULL REFERENCES incidents(id),
    target TEXT NOT NULL,
    repository TEXT NOT NULL,
    source TEXT NOT NULL,
    base TEXT NOT NULL,
    running TEXT NOT NULL,
    patch TEXT NOT NULL,
    policy TEXT NOT NULL,
    task TEXT NOT NULL,
    settings TEXT NOT NULL,
    release TEXT,
    main TEXT,
    cancelled TEXT,
    followup TEXT,
    completed INTEGER
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS hotfix_incident ON hotfixes(incident)
    WHERE cancelled IS NULL AND completed IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS hotfix_target ON hotfixes(target)
    WHERE cancelled IS NULL AND completed IS NULL;
CREATE VIEW IF NOT EXISTS hotfix_runs AS
    WITH RECURSIVE chain(root,id) AS (
        SELECT run,run FROM hotfixes
        UNION SELECT root,c.run_id FROM chain JOIN run_coordination c ON c.predecessor=chain.id
    ) SELECT root,id FROM chain;
CREATE TABLE IF NOT EXISTS hotfix_grants (
    id INTEGER PRIMARY KEY,
    run INTEGER NOT NULL REFERENCES hotfixes(run),
    target TEXT NOT NULL,
    release TEXT NOT NULL,
    statement TEXT,
    spent INTEGER,
    UNIQUE(run,statement)
) STRICT;
CREATE TABLE IF NOT EXISTS hotfix_events (
    id INTEGER PRIMARY KEY,
    run INTEGER NOT NULL REFERENCES hotfixes(run),
    at INTEGER NOT NULL DEFAULT (unixepoch()),
    stage TEXT NOT NULL,
    reason TEXT NOT NULL
) STRICT;
CREATE TRIGGER IF NOT EXISTS hotfix_events_no_update BEFORE UPDATE ON hotfix_events
BEGIN SELECT RAISE(ABORT,'immutable hotfix event'); END;
CREATE TRIGGER IF NOT EXISTS hotfix_events_no_delete BEFORE DELETE ON hotfix_events
BEGIN SELECT RAISE(ABORT,'immutable hotfix event'); END;
CREATE TRIGGER IF NOT EXISTS hotfix_grant_spend BEFORE UPDATE ON hotfix_grants
WHEN OLD.spent IS NOT NULL OR NEW.spent IS NULL OR OLD.id != NEW.id
  OR OLD.statement IS NOT NEW.statement OR OLD.target != NEW.target
  OR OLD.release != NEW.release OR OLD.run != NEW.run
BEGIN SELECT RAISE(ABORT,'immutable hotfix approval'); END;
CREATE TRIGGER IF NOT EXISTS hotfix_grant_no_delete BEFORE DELETE ON hotfix_grants
BEGIN SELECT RAISE(ABORT,'immutable hotfix approval'); END;
-- Signatures and enrolment metadata are not part of the signed bytes.
-- A second encoding of the same decision must never be spendable.
CREATE UNIQUE INDEX IF NOT EXISTS hotfix_signed_bytes
    ON hotfix_grants(run,json_extract(statement,'$.proof.statement'))
    WHERE statement IS NOT NULL AND json_valid(statement);
