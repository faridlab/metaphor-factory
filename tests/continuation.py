"""Exercise a prepared schedule with a disposable tracker and fake Factory executable."""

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
    queue_runner = root / "queue_runner-fixture"
    queue_runner.write_text(
        f"#!{sys.executable}\n"
        "import os, pathlib, sys, time\n"
        "assert sys.argv[1::2][:1] == ['--config']\n"
        "if sys.argv[-1] == 'status':\n"
        "    import json\n"
        "    flag = pathlib.Path(sys.argv[2]).parent / 'worker' / 'stop-all'\n"
        "    print(json.dumps({'stop_reason': flag.read_text() if flag.exists() else None}))\n"
        "    sys.exit(0)\n"
        "assert sys.argv[3:9] == ['queue', 'work', '--scheduled', '--jobs', '1', '--intake']\n"
        "assert os.environ['DIT_ME'] == 'factory-continuation'\n"
        "print('Fixture checked', end='', flush=True)\n"
        "with open(os.environ['COUNTER'], 'a') as out: out.write('checked\\n')\n"
        "if 'FIXTURE_RELEASE' in os.environ:\n"
        "    deadline = time.monotonic() + 10\n"
        "    while not pathlib.Path(os.environ['FIXTURE_RELEASE']).exists():\n"
        "        assert time.monotonic() < deadline\n"
        "        time.sleep(0.01)\n"
    )
    queue_runner.chmod(0o700)
    env = {**os.environ, "COUNTER": str(counter)}
    command = [sys.executable, str(script)]
    options = ["--workspace", str(root), "--state-dir", str(state)]

    def run(mode, *flags, executable=queue_runner):
        # Stopping a timed-out pass can take ten seconds by itself on a busy host.
        return subprocess.run(
            [*command, mode, *options, "--factory", str(executable), *flags],
            env=env, text=True, capture_output=True, timeout=30,
        )

    def call(mode, *flags):
        result = run(mode, *flags)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    assert call("status") == {"outcome": "no_runs"} and not state.exists()
    config = root / "factory.json"
    catalog = root / "approved.json"
    config.write_text("{}")
    catalog.write_text("{}")
    options.extend(["--config", str(config), "--catalog", str(catalog), "--daily-limit", "20"])
    config.write_text(json.dumps({"version": 1, "state_dir": "worker"}))
    (root / "worker").mkdir()
    flag = root / "worker" / "stop-all"
    flag.write_text("owner drill")
    assert call("tick") == {"outcome": "stopped", "stop_reason": "owner drill"}
    assert json.loads((state / "latest.json").read_text()) == call("status")
    unknown = run("tick", executable=root / "absent")
    assert json.loads(unknown.stdout)["outcome"] == "stopped"
    assert not counter.exists() and not (state / "budget.json").exists()
    flag.unlink()
    config.write_text("{}")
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
            assert json.loads((state / "budget.json").read_text())["passes"] == 1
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
    commit(tracker, "Queue receipt\n\nDit-Author: factory-continuation")
    assert call("tick") == {"outcome": "already_checked"}

    failed = run("tick", "--retry", executable=root / "missing-queue_runner")
    assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == "failed"
    status = run("status")
    assert status.returncode == 1 and json.loads(status.stdout)["outcome"] == "failed"
    assert not response.exists(), "failed launch left the previous pass's response"

    for handoff in (None, " \n"):
        empty_queue_runner = root / "empty-queue_runner"
        empty_queue_runner.write_text(
            f"#!{sys.executable}\n"
            "import sys\n"
            f"handoff = {handoff!r}\n"
            "if handoff is not None:\n"
            "    print(handoff)\n"
        )
        empty_queue_runner.chmod(0o700)
        failed = run("tick", "--retry", executable=empty_queue_runner)
        assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == "failed"
        status = run("status")
        assert status.returncode == 1 and json.loads(status.stdout)["outcome"] == "failed"
        assert "did not return an idle queue status" in (state / "last-run.log").read_text()
        assert not response.exists()

    interrupted_queue_runner = root / "interrupted-queue_runner"
    for outcome, ending in (("failed", "sys.exit(7)"), ("timed_out", "time.sleep(10)")):
        passes = json.loads((state / "budget.json").read_text())["passes"]
        interrupted_queue_runner.write_text(
            f"#!{sys.executable}\n"
            "import sys, time\n"
            "print('{\"run_id\": 1, \"status\": \"dit_not_ready\"}', flush=True)\n"
            "print('Wrote the candidate handoff', file=sys.stderr, flush=True)\n"
            f"{ending}\n"
        )
        interrupted_queue_runner.chmod(0o700)
        failed = run("tick", "--retry", "--timeout", "1", executable=interrupted_queue_runner)
        assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == outcome
        status = run("status")
        assert status.returncode == 1 and json.loads(status.stdout)["outcome"] == outcome
        assert "Wrote the candidate handoff" in (state / "last-run.log").read_text()
        assert json.loads((state / "budget.json").read_text())["passes"] == passes + 1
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
    assert call("tick", "--retry", "--daily-limit", "1") == {"outcome": "daily_limit"}
    assert counter.read_text().splitlines() == ["checked"] * 6
    # Waiting for a task to become ready must leave the daily limit for real work.
    (state / "budget.json").unlink()
    waiting_queue = root / "waiting-queue"
    events = root / "queue-events"
    waiting_queue.write_text(
        f"#!{sys.executable}\n"
        "import pathlib, sys\n"
        f"print('{{\"pending\": 1}}' if sys.argv[-1] == 'status' else pathlib.Path({str(events)!r}).read_text(), end='')\n"
    )
    waiting_queue.chmod(0o700)
    waiting = json.dumps({"run_id": 1, "status": "dit_not_ready"}) + "\n"
    imported = json.dumps({"source": "intake", "run_id": 1, "issue": 1, "enqueued": True}) + "\n"
    started = json.dumps({"run_id": 1, "status": "awaiting_approval"}) + "\n"

    def limited(output):
        events.write_text(output)
        result = run("tick", "--retry", "--daily-limit", "1", executable=waiting_queue)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)["outcome"]

    for output in ("", waiting, imported + waiting):
        assert limited(output) == "completed", output
    assert limited(waiting + started) == "completed"
    assert limited(waiting) == "daily_limit"

    # A successful queue result is free only after its response is published.
    (state / "budget.json").unlink()
    blocked_queue = root / "blocked-queue"
    blocked_queue.write_text(
        f"#!{sys.executable}\n"
        "from pathlib import Path\n"
        f"Path({str(response)!r}).mkdir()\n"
        f"print({waiting!r}, end='')\n"
    )
    blocked_queue.chmod(0o700)
    failed = run("tick", "--retry", "--daily-limit", "1", executable=blocked_queue)
    assert failed.returncode == 1 and json.loads(failed.stdout)["outcome"] == "failed"
    response.rmdir()
    assert limited(waiting) == "daily_limit", "failed response publication was refunded"

    (state / "budget.json").unlink()
    for status in (
        "dit_not_ready", "dit_unavailable", "repository_busy", "inputs_changed",
        "inputs_unavailable", "operator_paused", "dit_claim_lost",
    ):
        held = json.dumps({"run_id": 1, "status": status}) + "\n"
        assert limited(imported + held) == "completed", status
        assert json.loads((state / "budget.json").read_text())["passes"] == 0, status

    for event in (
        {"run_id": 1, "status": "future_event"},
        {"run_id": 1, "status": "isolation_required"},
        {"run_id": 1, "status": "dit_not_ready", "error": True},
        {"source": "intake", "event": "future_event"},
        {"run_id": 1, "status": "changes_required", "resumed_review": True},
    ):
        (state / "budget.json").unlink()
        assert limited(waiting + json.dumps(event) + "\n") == "completed"
        assert limited(waiting) == "daily_limit", event
    print("Continuation fixture passed overlap, wakeup, retry, fresh handoff, snapshot recovery, and integrated roadmap checks.")
