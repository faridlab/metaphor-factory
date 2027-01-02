CREATE TABLE IF NOT EXISTS team_messages (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    attempt_id INTEGER REFERENCES attempts(id),
    kind TEXT NOT NULL CHECK(kind IN ('question','answer','objection','agreement','handover','promise')),
    sender TEXT NOT NULL,
    receiver TEXT NOT NULL,
    topic TEXT NOT NULL CHECK(topic='handover' OR topic GLOB 'finding:?*' OR topic GLOB 'criterion:?*'),
    reply_to INTEGER REFERENCES team_messages(id),
    reason TEXT NOT NULL CHECK(length(reason) BETWEEN 1 AND 2048),
    evidence TEXT NOT NULL CHECK(json_valid(evidence)),
    settled TEXT CHECK(settled IN ('evidence','topic_owner','strictest','owner')),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
) STRICT;
CREATE INDEX IF NOT EXISTS team_threads ON team_messages(run_id,topic,id);
CREATE TRIGGER IF NOT EXISTS team_links BEFORE INSERT ON team_messages
WHEN (NEW.reply_to IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM team_messages WHERE run_id=NEW.run_id AND id=NEW.reply_to
    AND (NEW.id=-1 OR id<NEW.id)))
 OR (NEW.attempt_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM attempts WHERE run_id=NEW.run_id AND id=NEW.attempt_id))
 OR EXISTS (SELECT 1 FROM team_messages WHERE id=NEW.id)
BEGIN SELECT RAISE(ABORT,'invalid team message link'); END;
CREATE TRIGGER IF NOT EXISTS team_no_update BEFORE UPDATE ON team_messages
BEGIN SELECT RAISE(ABORT,'team messages are append-only'); END;
CREATE TRIGGER IF NOT EXISTS team_no_delete BEFORE DELETE ON team_messages
BEGIN SELECT RAISE(ABORT,'team messages are append-only'); END;
