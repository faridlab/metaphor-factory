"""Exercise one console command against a disposable state directory."""
import os
import pathlib
import pty
import select
import shlex
import sqlite3
import subprocess
import sys

args = shlex.split(sys.argv[2])
db = sqlite3.connect("state/factory.sqlite3")


def one(sql, *values):
    return db.execute(sql, values).fetchone()[0]


def identity(path):
    info = path.stat()
    return f"{info.st_dev}:{info.st_ino}"


def checkout(run):
    source = pathlib.Path("source").resolve()
    subprocess.run(["git", "clone", "-q", "--local", sys.argv[3], source], check=True)
    path = pathlib.Path(f"state/worktrees/run-{run}").resolve()
    artifacts = pathlib.Path(f"state/artifacts/run-{run}").resolve()
    artifacts.mkdir(parents=True)
    subprocess.run(["git", "-C", source, "worktree", "add", "-q", "--detach", path], check=True)
    admin = (path / ".git").read_text().strip().removeprefix("gitdir: ")
    db.execute("""INSERT OR REPLACE INTO run_retention
        (run_id,worktree,git_dir,worktree_identity,artifacts_identity)
        VALUES(?,?,?,?,?)""", (run, str(path), admin, identity(path) + ":" +
                              identity(path / ".git"), identity(artifacts)))
    db.execute("UPDATE reviews SET worktree=? WHERE run_id=?", (str(path), run))
    db.execute("""UPDATE dependency_holds SET worktree=? WHERE attempt_id IN
        (SELECT id FROM attempts WHERE run_id=?)""", (str(path), run))
    db.execute("""UPDATE run_checkpoints SET inputs=json_set(inputs,'$."source worktree"',?)
        WHERE run_id=?""", (str(source), run))
    db.commit()


def flag(key):
    return args[args.index(key) + 1]


last_run = one("SELECT max(id) FROM runs")
action = args[1]
run = args[3] if action in ("finding", "report") else next(iter(args[2:]), None)
if action in ("approve", "finding", "answer"):
    checkout(run)
if action == "finding":
    summary = one("""SELECT summary FROM review_findings WHERE id=? AND
        attempt_id=(SELECT max(id) FROM attempts WHERE run_id=?)""", args[4], run)
else:
    summary = ""
variables = {"$OPERATOR": "owner", "$REASON": "Reviewed evidence", "$FINDING_SUMMARY": summary}
cmd = [sys.argv[1], "--config", "factory.json", *(variables.get(a, a) for a in args)]
if action == "follow":
    with subprocess.Popen(cmd, stdout=subprocess.PIPE) as child:
        try:
            assert select.select([child.stdout], [], [], 10)[0]
            assert ("Run " + run + " ").encode() in child.stdout.readline()
        finally:
            child.kill()
elif action == "approve":
    proof = flag("--plan" if "--plan" in args else "--revision")
    subprocess.run(cmd, input=proof + "\n", text=True, timeout=10, check=True)
elif action in ("release-limit", "raise-limit", "answer") or args[1:3] == ["report", "approve"]:
    for key in ("CODEX_THREAD_ID", "CODEX_SANDBOX", "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CI"):
        os.environ.pop(key, None)
    master, slave = pty.openpty()
    os.write(master, (run + "\n").encode())
    subprocess.run(cmd, stdin=slave, stderr=slave, check=True, timeout=10)
else:
    subprocess.run(cmd, check=True, timeout=10)

if action == "approve":
    if "--plan" in args:
        expected = "cancelled" if "--reject" in args else "registered"
        assert one("SELECT status FROM runs WHERE id=?", run) == expected
    else:
        assert one("SELECT revision FROM approvals WHERE run_id=?", run) == flag("--revision")
elif action == "finding":
    assert one("""SELECT disposition FROM finding_decisions WHERE finding_id=? AND
        attempt_id=(SELECT max(id) FROM attempts WHERE run_id=?)""", args[4], run) == args[2] + "ed"
elif action == "answer":
    assert one("SELECT status FROM runs WHERE id=?", run) == "registered"
    assert one("SELECT answer FROM run_questions WHERE run_id=?", run).startswith("Option " + flag("--option"))
elif action == "decide-instruction":
    assert one("SELECT action FROM instruction_decisions WHERE conflict=?", flag("--conflict")) == "ignore"
elif action == "report" and args[2] != "show":
    status = "approved" if args[2] == "approve" else ("accepted" if "--accept" in args else "rejected")
    assert one("SELECT json_extract(document,'$.decision.status') FROM local_reports WHERE run_id=?", run) == status
elif action in ("release-limit", "raise-limit"):
    assert one("SELECT released FROM limit_holds WHERE run_id=?", run)
    assert one("SELECT status FROM runs WHERE id=?", run) == "registered"
    if action == "raise-limit":
        assert one("SELECT value FROM limit_raises WHERE run_id=? ORDER BY id DESC", run) == flag("--value")
elif action == "resume":
    assert one("SELECT hold_reason FROM queue_entries WHERE run_id=?", run) is None
elif action == "register":
    latest = one("SELECT max(id) FROM runs")
    assert latest > last_run
    assert one("SELECT issue FROM runs WHERE id=?", latest) == int(flag("--issue"))
    if "--supersedes" in args:
        assert one("SELECT predecessor FROM run_coordination WHERE run_id=?", latest) == int(flag("--supersedes"))
elif action == "cancel":
    assert one("SELECT requested_at FROM run_controls WHERE run_id=?", run)
