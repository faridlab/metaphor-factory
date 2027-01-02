CREATE TABLE IF NOT EXISTS approval_proofs (
    run_id INTEGER NOT NULL,
    attempt_id INTEGER NOT NULL,
    method TEXT NOT NULL CHECK(method IN ('terminal','touch-id')),
    statement TEXT NOT NULL,
    signature BLOB,
    key TEXT,
    enrolment TEXT CHECK(enrolment IN ('account','administrator')),
    PRIMARY KEY (run_id, attempt_id),
    FOREIGN KEY (run_id, attempt_id) REFERENCES approvals(run_id, attempt_id)
) STRICT;
