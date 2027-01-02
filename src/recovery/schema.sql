CREATE TABLE IF NOT EXISTS recovery_rules (
    id INTEGER PRIMARY KEY,
    target TEXT NOT NULL,
    steps TEXT NOT NULL,
    configuration TEXT NOT NULL,
    expires INTEGER NOT NULL,
    proof TEXT NOT NULL,
    withdrawn INTEGER
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS active_recovery_rule ON recovery_rules(target) WHERE withdrawn IS NULL;

-- A shared lease can delay the first observation before there is a plan.
CREATE TABLE IF NOT EXISTS recovery_waits (
    incident INTEGER PRIMARY KEY REFERENCES incidents(id),
    deadline INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS recoveries (
    incident INTEGER PRIMARY KEY REFERENCES incidents(id),
    state TEXT NOT NULL CHECK(state IN ('proposed','approved','running','confirming','recovered','stopped')),
    reason TEXT NOT NULL,
    plan TEXT,
    digest TEXT NOT NULL,
    rule INTEGER REFERENCES recovery_rules(id),
    approval TEXT,
    authority TEXT,
    started INTEGER,
    finished INTEGER,
    deadline INTEGER,
    history TEXT,
    returns INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE IF NOT EXISTS recovery_events (
    id INTEGER PRIMARY KEY,
    incident INTEGER NOT NULL REFERENCES recoveries(incident),
    at INTEGER NOT NULL,
    state TEXT NOT NULL,
    reason TEXT NOT NULL,
    authority TEXT,
    measurements TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS recovery_started_once ON recovery_events(incident) WHERE state='running';
CREATE INDEX IF NOT EXISTS recovery_event_order ON recovery_events(incident,id);
CREATE TRIGGER IF NOT EXISTS recovery_no_update BEFORE UPDATE ON recovery_events
BEGIN SELECT RAISE(ABORT,'recovery events are append only'); END;
CREATE TRIGGER IF NOT EXISTS recovery_no_delete BEFORE DELETE ON recovery_events
BEGIN SELECT RAISE(ABORT,'recovery events are append only'); END;
CREATE TRIGGER IF NOT EXISTS recovery_no_replace BEFORE INSERT ON recovery_events
WHEN EXISTS(SELECT 1 FROM recovery_events WHERE id=NEW.id)
BEGIN SELECT RAISE(ABORT,'recovery events are append only'); END;
