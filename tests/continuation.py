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
    release = root / "release"
    response = state / "last-response.txt"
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
        "pathlib.Path(sys.argv[sys.argv.index('--output-last-message') + 1]).write_text('Fixture checked')\n"
        "with open(os.environ['COUNTER'], 'a') as out: out.write('checked\\n')\n"
        "if 'FIXTURE_RELEASE' in os.environ:\n"
        "    deadline = time.monotonic() + 10\n"
        "    while not pathlib.Path(os.environ['FIXTURE_RELEASE']).exists():\n"
        "        assert time.monotonic() < deadline\n"
        "        time.sleep(0.01)\n"
    )
    codex.chmod(0o700)
    env = {**os.environ, "COUNTER": str(counter)}
    command = [sys.executable, str(script)]
    options = ["--workspace", str(root), "--state-dir", str(state)]

    def run(mode, *flags, executable=codex):
        return subprocess.run(
            [*command, mode, *options, "--codex", str(executable), *flags],
            env=env, text=True, capture_output=True, timeout=6,
        )

    def call(mode, *flags):
        result = run(mode, *flags)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    assert call("status") == {"outcome": "no_runs"} and not state.exists()
    prepared = call("prepare")
    with Path(prepared["plist"]).open("rb") as source:
        plist = plistlib.load(source)
    assert plist["StartInterval"] == 900
    assert plist["ProgramArguments"][2] == "tick"

    with subprocess.Popen(
        plist["ProgramArguments"], stdout=subprocess.PIPE,
        env={**env, "FIXTURE_RELEASE": str(release)}, text=True,
    ) as worker:
        try:
            deadline = time.monotonic() + 4
            while not counter.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            assert counter.exists()
            assert call("tick") == {"outcome": "busy"}
            published_early = response.exists()
        finally:
            release.touch()
        output, _ = worker.communicate(timeout=6)
        assert worker.returncode == 0 and json.loads(output)["outcome"] == "completed"
        assert not published_early, "an active pass published its handoff early"

    assert call("tick") == {"outcome": "already_checked"}
    assert response.read_text() == "Fixture checked"
    commit(tracker, "A new approved DIT checkpoint")
    assert call("tick")["outcome"] == "completed"
    assert call("status")["outcome"] == "completed"
    assert response.read_text() == "Fixture checked"
    assert counter.read_text().splitlines() == ["checked", "checked"]

    failed = run("tick", "--retry", executable=root / "missing-codex")
    assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == "failed"
    status = run("status")
    assert status.returncode == 1 and json.loads(status.stdout)["outcome"] == "failed"
    assert not response.exists(), "failed launch left the previous pass's response"

    for handoff in (None, " \n"):
        empty_codex = root / "empty-codex"
        empty_codex.write_text(
            f"#!{sys.executable}\n"
            "import pathlib, sys\n"
            "sys.stdin.read()\n"
            f"handoff = {handoff!r}\n"
            "if handoff is not None:\n"
            "    pathlib.Path(sys.argv[sys.argv.index('--output-last-message') + 1]).write_text(handoff)\n"
        )
        empty_codex.chmod(0o700)
        failed = run("tick", "--retry", executable=empty_codex)
        assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == "failed"
        status = run("status")
        assert status.returncode == 1 and json.loads(status.stdout)["outcome"] == "failed"
        assert "without a handoff" in (state / "last-run.log").read_text()
        assert not response.exists()

    interrupted_codex = root / "interrupted-codex"
    for outcome, ending in (("failed", "sys.exit(7)"), ("timed_out", "time.sleep(10)")):
        interrupted_codex.write_text(
            f"#!{sys.executable}\n"
            "import pathlib, sys, time\n"
            "sys.stdin.read()\n"
            "pathlib.Path(sys.argv[sys.argv.index('--output-last-message') + 1]).write_text('Unverified')\n"
            "print('Wrote the candidate handoff', flush=True)\n"
            f"{ending}\n"
        )
        interrupted_codex.chmod(0o700)
        failed = run("tick", "--retry", "--timeout", "1", executable=interrupted_codex)
        assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == outcome
        status = run("status")
        assert status.returncode == 1 and json.loads(status.stdout)["outcome"] == outcome
        assert "Wrote the candidate handoff" in (state / "last-run.log").read_text()
        assert not response.exists(), f"{outcome} pass published an unverified handoff"
        assert not list(state.glob(".handoff-*")), f"{outcome} pass left a staged handoff"

    assert call("tick", "--retry")["outcome"] == "completed"
    assert call("status")["outcome"] == "completed"
    assert response.read_text() == "Fixture checked"
    assert counter.read_text().splitlines() == ["checked", "checked", "checked"]

    roadmap = factory / "docs/roadmap-assessments.md"
    roadmap.write_text("Edited local roadmap\n")
    assert call("tick")["outcome"] == "completed"
    assert call("tick") == {"outcome": "already_checked"}

    roadmap.unlink()
    failed = run("tick")
    assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == "failed"
    status = run("status")
    assert status.returncode == 1 and json.loads(status.stdout) == json.loads(failed.stdout)
    assert not response.exists(), "failed snapshot left the previous pass's response"
    assert "snapshot" in (state / "last-run.log").read_text()
    assert "roadmap-assessments.md" in (state / "last-run.log").read_text()
    assert counter.read_text().splitlines() == ["checked"] * 4

    roadmap.write_text("Edited local roadmap\n")
    assert call("tick")["outcome"] == "completed"
    assert response.read_text() == "Fixture checked"
    assert call("tick") == {"outcome": "already_checked"}

    subprocess.run(["git", "-C", str(factory), "add", str(roadmap)], check=True)
    commit(factory, "Integrated roadmap")
    subprocess.run(
        ["git", "-C", str(factory), "update-ref", "refs/remotes/origin/main", "HEAD"], check=True,
    )
    subprocess.run(["git", "-C", str(factory), "checkout", "-q", "--detach", "HEAD^"], check=True)
    assert not roadmap.exists()
    assert call("tick")["outcome"] == "completed"
    assert call("tick") == {"outcome": "already_checked"}
    assert counter.read_text().splitlines() == ["checked"] * 6
    print("Continuation fixture passed overlap, wakeup, retry, fresh handoff, snapshot recovery, and integrated roadmap checks.")
