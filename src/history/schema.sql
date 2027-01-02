CREATE TABLE IF NOT EXISTS history_entries(
    seq INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    decision TEXT NOT NULL,
    reason TEXT NOT NULL,
    policy TEXT,
    details TEXT,
    previous TEXT NOT NULL,
    hash TEXT NOT NULL UNIQUE
) STRICT;
CREATE INDEX IF NOT EXISTS history_subject ON history_entries(action,target,seq);
CREATE INDEX IF NOT EXISTS history_errors ON history_entries(action,at)
    WHERE decision IN ('refused','failed') AND reason!='effect-result';

CREATE TRIGGER IF NOT EXISTS history_no_update BEFORE UPDATE ON history_entries
BEGIN SELECT RAISE(ABORT,'history is append only'); END;
CREATE TRIGGER IF NOT EXISTS history_no_delete BEFORE DELETE ON history_entries
BEGIN SELECT RAISE(ABORT,'history is append only'); END;
-- REPLACE can also collide on the unique hash, even with a fresh sequence.
CREATE TRIGGER IF NOT EXISTS history_append BEFORE INSERT ON history_entries
WHEN NEW.seq IS NOT (SELECT coalesce(max(seq),0)+1 FROM history_entries)
  OR NEW.previous IS NOT coalesce((SELECT hash FROM history_entries ORDER BY seq DESC LIMIT 1),
                                  printf('%064d',0))
  OR EXISTS(SELECT 1 FROM history_entries WHERE hash=NEW.hash)
BEGIN SELECT RAISE(ABORT,'invalid history link'); END;

CREATE TABLE IF NOT EXISTS history_details(
    seq INTEGER PRIMARY KEY REFERENCES history_entries(seq),
    project TEXT,
    document TEXT,
    removed_by INTEGER REFERENCES history_entries(seq)
) STRICT;
CREATE INDEX IF NOT EXISTS history_removals ON history_details(removed_by) WHERE removed_by IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS details_insert BEFORE INSERT ON history_details
WHEN NEW.document IS NULL OR NEW.removed_by IS NOT NULL
  OR EXISTS(SELECT 1 FROM history_details WHERE seq=NEW.seq)
  OR NOT EXISTS(SELECT 1 FROM history_entries WHERE seq=NEW.seq AND details IS NOT NULL AND action!='details-removed')
BEGIN SELECT RAISE(ABORT,'invalid history details'); END;
CREATE TRIGGER IF NOT EXISTS details_no_delete BEFORE DELETE ON history_details
BEGIN SELECT RAISE(ABORT,'history details cannot be deleted'); END;
CREATE TRIGGER IF NOT EXISTS details_update BEFORE UPDATE ON history_details
WHEN OLD.seq IS NOT NEW.seq OR OLD.project IS NOT NEW.project
  OR OLD.document IS NULL OR NEW.document IS NOT NULL OR OLD.removed_by IS NOT NULL
  OR NOT EXISTS(SELECT 1 FROM history_entries WHERE seq=NEW.removed_by
                AND seq>OLD.seq AND action='details-removed')
BEGIN SELECT RAISE(ABORT,'invalid history removal'); END;

CREATE TABLE IF NOT EXISTS history_refusals(
    action TEXT PRIMARY KEY,
    count INTEGER NOT NULL,
    since INTEGER NOT NULL
) STRICT;
