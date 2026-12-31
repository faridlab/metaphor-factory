"""Exercise a prepared schedule with a disposable tracker and fake Codex executable."""

import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import time

script = Path(__file__).resolve().parents[1] / "scripts" / "continue-local.py"

with tempfile.TemporaryDirectory(prefix="factory-continuation-") as directory:
    root = Path(directory)
    tracker = root / "metaphor-dit"
    factory = root / "metaphor-factory"
    state = root / "state"
    counter = root / "calls"
    for repo in (tracker, factory):
        repo.mkdir()
        subprocess.run(["git", "init", "-q", str(repo)], check=True)

    def commit(repo, title):
        subprocess.run(
            ["git", "-C", str(repo), "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
             "commit", "--allow-empty", "-qm", title], check=True,
        )

    (factory / "docs").mkdir()
    (factory / "docs/roadmap-assessments.md").write_text("Approved synthetic milestone\n")
    commit(factory, "Factory fixture")
    commit(tracker, "DIT fixture")
    codex = root / "codex-fixture"
    codex.write_text(
        f"#!{sys.executable}\n"
        "import os, pathlib, sys, time\n"
        "assert 'workspace-write' in sys.argv and 'never' in sys.argv\n"
        "assert 'DIT queue' in sys.stdin.read()\n"
        "with open(os.environ['COUNTER'], 'a') as out: out.write('checked\\n')\n"
        "time.sleep(0.5)\n"
        "pathlib.Path(sys.argv[sys.argv.index('--output-last-message') + 1]).write_text('Fixture checked')\n"
    )
    codex.chmod(0o700)
    env = {**os.environ, "COUNTER": str(counter)}
    command = [sys.executable, str(script)]
    options = ["--workspace", str(root), "--state-dir", str(state), "--codex", str(codex)]

    def call(mode):
        return json.loads(subprocess.check_output([*command, mode, *options], env=env, text=True, timeout=6))

    assert call("status") == {"outcome": "no_runs"} and not state.exists()
    prepared = call("prepare")
    with Path(prepared["plist"]).open("rb") as source:
        plist = plistlib.load(source)
    assert plist["StartInterval"] == 900
    assert plist["ProgramArguments"][2] == "tick"

    with subprocess.Popen(plist["ProgramArguments"], stdout=subprocess.PIPE, env=env, text=True) as worker:
        deadline = time.monotonic() + 4
        while not counter.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        assert counter.exists()
        assert call("tick") == {"outcome": "busy"}
        output, _ = worker.communicate(timeout=6)
        assert worker.returncode == 0 and json.loads(output)["outcome"] == "completed"

    assert call("tick") == {"outcome": "already_checked"}
    commit(tracker, "A new approved DIT checkpoint")
    assert call("tick")["outcome"] == "completed"
    assert counter.read_text().splitlines() == ["checked", "checked"]
    assert call("status")["outcome"] == "completed"
    print("Prepared schedule starts a bounded pass, prevents overlap, and wakes again after a new DIT revision.")
