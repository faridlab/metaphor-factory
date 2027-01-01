#!/usr/bin/env python3
"""Run one bounded pass of the approved Factory queue or prepare its local schedule."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import signal
import subprocess
import sys
import tempfile
from datetime import datetime, timezone

LABEL = "com.metaphor.factory-continuation"
ACTOR = "factory-continuation"


def positive(value):
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("expected a positive number")
    return number


def locations(args):
    workspace = args.workspace.resolve()
    factory = workspace / "metaphor-factory"
    tracker = workspace / "metaphor-dit"
    state = (args.state_dir or factory / ".metaphor-factory" / "continuation").resolve()
    return factory, tracker, state


def revision(path, reference):
    result = subprocess.run(
        ["git", "rev-parse", "--verify", reference],
        cwd=path,
        text=True,
        capture_output=True,
        timeout=10,
        check=reference == "HEAD",
    )
    return result.stdout.strip() if result.returncode == 0 else None


def snapshot(args, factory, tracker):
    roadmap = "docs/roadmap-assessments.md"
    integrated = revision(factory, "refs/remotes/origin/main")
    try:
        roadmap_revision = hashlib.sha256((factory / roadmap).read_bytes()).hexdigest()
    except FileNotFoundError:
        if integrated is None:
            raise
        roadmap_revision = revision(factory, f"{integrated}:{roadmap}")
        if roadmap_revision is None:
            raise
    revision(tracker, "HEAD")
    external = subprocess.run(
        ["git", "log", "-1", "--first-parent", "--format=%H",
         "--invert-grep", f"--grep=^Dit-Author: {ACTOR}$"],
        cwd=tracker, check=True, capture_output=True, text=True, timeout=10,
    ).stdout.strip()
    inputs = [external, revision(factory, "HEAD"), integrated, roadmap_revision]
    inputs.extend(hashlib.sha256(path.read_bytes()).hexdigest() for path in (args.config, args.catalog))
    return hashlib.sha256(json.dumps(inputs).encode()).hexdigest()


def latest(state):
    path = state / "latest.json"
    return json.loads(path.read_text()) if path.exists() else {}


def write_json(path, value):
    pending = path.with_suffix(".pending")
    pending.write_text(json.dumps(value) + "\n")
    pending.replace(path)


def reserve_pass(state, daily_limit):
    path = state / "budget.json"
    today = datetime.now(timezone.utc).date().isoformat()
    budget = json.loads(path.read_text()) if path.exists() else {}
    used = budget.get("passes", 0) if budget.get("date") == today else 0
    if used >= daily_limit:
        return False
    write_json(path, {"date": today, "passes": used + 1})
    return True


def release_pass(state):
    path = state / "budget.json"
    budget = json.loads(path.read_text())
    write_json(path, {**budget, "passes": budget["passes"] - 1})


def started_no_task(output):
    """Recognize successful imports and queue holds that leave work deferred."""
    no_task_statuses = (
        "dit_not_ready", "dit_unavailable", "repository_busy", "inputs_changed",
        "inputs_unavailable", "operator_paused", "dit_claim_lost",
    )
    try:
        events = [json.loads(line) for line in output.splitlines()]
    except ValueError:
        return False
    return all(
        isinstance(event, dict)
        and "error" not in event
        and (
            (event.get("source") == "intake" and isinstance(event.get("enqueued"), bool))
            or event.get("status") in no_task_statuses
        )
        for event in events
    )


def wait_for_pass(process, timeout):
    try:
        process.wait(timeout=timeout)
        return "completed" if process.returncode == 0 else "failed"
    except subprocess.TimeoutExpired:
        # Let Factory stop its own provider groups and record cancellation.
        process.send_signal(signal.SIGINT)
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        return "timed_out"


def queue_pass(args, factory, state, lease):
    response = state / "last-response.txt"
    response.unlink(missing_ok=True)
    log_path = state / "last-run.log"
    command = [args.factory, "--config", str(args.config), "queue"]
    environment = dict(os.environ, DIT_ME=ACTOR)
    with tempfile.TemporaryDirectory(dir=state, prefix=".handoff-") as staging, log_path.open("w") as log:
        candidate = Path(staging) / response.name
        with candidate.open("w") as output:
            process = subprocess.Popen(
                [*command, "work", "--scheduled", "--jobs", "1", "--intake", str(args.catalog)],
                cwd=factory, env=environment, stdin=subprocess.DEVNULL, stdout=output,
                stderr=log, start_new_session=True, pass_fds=(lease.fileno(),),
            )
            outcome = wait_for_pass(process, args.timeout)
        if outcome != "completed":
            return outcome
        output = candidate.read_bytes()
        if not output.strip():
            # A healthy idle queue has no work output. Confirm its structured status.
            summary = subprocess.run(
                [*command, "status"], cwd=factory, env=environment, capture_output=True,
                timeout=10, check=False,
            )
            try:
                queue_status = json.loads(summary.stdout)
            except (ValueError, UnicodeError):
                queue_status = None
            if summary.returncode != 0 or not isinstance(queue_status, dict) or "pending" not in queue_status:
                print("Factory did not return an idle queue status.", file=log)
                return "failed"
            candidate.write_bytes(summary.stdout)
        candidate.replace(response)
    if not output.strip() or started_no_task(output):
        release_pass(state)
    return "completed"


def notify(outcome):
    message = {
        "completed": "Sesi penerus selesai. Lihat hasil terakhir di state Factory.",
        "failed": "Sesi penerus gagal. Lihat log terakhir di state Factory.",
        "timed_out": "Sesi penerus mencapai batas waktu. Progres yang tercatat tetap tersedia.",
    }[outcome]
    if sys.platform == "darwin":
        subprocess.run(
            ["/usr/bin/osascript", "-e",
             f'display notification "{message}" with title "Metaphor Factory"'],
            timeout=10, check=False, stdout=subprocess.DEVNULL,
        )


def stop_reason(args, factory):
    # Ask the same reader as dispatch before touching Git, a snapshot or the pass budget.
    try:
        if not args.config or not json.loads(args.config.read_text()).get("state_dir"):
            return None
        status = subprocess.run(
            [args.factory, "--config", str(args.config.resolve()), "queue", "status"],
            cwd=factory, check=True, capture_output=True, timeout=10,
        )
        return json.loads(status.stdout).get("stop_reason")
    except (OSError, ValueError, AttributeError, subprocess.SubprocessError):
        return "cannot read Factory stop state"


def stopped(state, reason):
    # Drop the previous snapshot so the next tick can publish held results.
    result = {"outcome": "stopped", "stop_reason": reason}
    write_json(state / "latest.json", result)
    return result


def tick(args, factory, tracker, state):
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (state / "worker.lock").open("a") as lease:
        try:
            fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return {"outcome": "busy"}
        reason = stop_reason(args, factory)
        if reason:
            return stopped(state, reason)
        try:
            current = snapshot(args, factory, tracker)
        except (OSError, subprocess.SubprocessError) as error:
            current = None
            (state / "last-response.txt").unlink(missing_ok=True)
            (state / "last-run.log").write_text(f"Could not read continuation snapshot: {error}\n")
            outcome = "failed"
        else:
            if latest(state).get("snapshot") == current and not args.retry:
                return {"outcome": "already_checked"}
            if not reserve_pass(state, args.daily_limit):
                return {"outcome": "daily_limit"}
            try:
                outcome = queue_pass(args, factory, state, lease)
            except (OSError, subprocess.SubprocessError) as error:
                (state / "last-run.log").write_text(str(error) + "\n")
                outcome = "failed"
        reason = stop_reason(args, factory)
        if reason:
            return stopped(state, reason)
        result = {"snapshot": current, "outcome": outcome,
                  "completed_at": datetime.now(timezone.utc).isoformat()}
        write_json(state / "latest.json", result)
        if args.notify:
            notify(outcome)
        return result


def prepare(args, state):
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    installed = state / "continue-local.py"
    if Path(__file__).resolve() != installed.resolve():
        shutil.copyfile(Path(__file__), installed)
    executable = shutil.which(args.factory)
    if executable is None:
        raise SystemExit("Factory executable was not found")
    argv = [
        sys.executable, str(installed), "tick", "--workspace", str(args.workspace.resolve()),
        "--state-dir", str(state), "--factory", executable, "--timeout", str(args.timeout),
        "--config", str(args.config), "--catalog", str(args.catalog),
        "--daily-limit", str(args.daily_limit),
    ]
    if args.notify:
        argv.append("--notify")
    plist = state / f"{LABEL}.plist"
    with plist.open("wb") as output:
        plistlib.dump({
            "Label": LABEL, "ProgramArguments": argv, "StartInterval": args.interval,
            "EnvironmentVariables": {"PATH": os.environ.get("PATH", os.defpath)},
            "StandardOutPath": str(state / "scheduler.log"),
            "StandardErrorPath": str(state / "scheduler.log"),
        }, output)
    return {"plist": str(plist), "interval_seconds": args.interval}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("tick", "prepare", "status"))
    parser.add_argument("--workspace", type=Path, required=True)
    parser.add_argument("--state-dir", type=Path)
    parser.add_argument("--factory", default="metaphor-factory")
    parser.add_argument("--config", type=Path)
    parser.add_argument("--catalog", type=Path)
    parser.add_argument("--daily-limit", type=positive, default=6)
    parser.add_argument("--timeout", type=positive, default=1800)
    parser.add_argument("--interval", type=positive, default=900)
    parser.add_argument("--notify", action="store_true")
    parser.add_argument("--retry", action="store_true")
    args = parser.parse_args()
    if args.mode != "status":
        if args.config is None or args.catalog is None:
            parser.error("prepare and tick require --config and --catalog")
        args.config = args.config.resolve()
        args.catalog = args.catalog.resolve()
    os.umask(0o077)
    factory, tracker, state = locations(args)
    if args.mode == "prepare":
        result = prepare(args, state)
    elif args.mode == "status":
        reason = stop_reason(args, factory)
        result = ({"outcome": "stopped", "stop_reason": reason} if reason
                  else latest(state) or {"outcome": "no_runs"})
    else:
        result = tick(args, factory, tracker, state)
    print(json.dumps(result))
    return int(result.get("outcome") in ("failed", "timed_out"))


if __name__ == "__main__":
    sys.exit(main())
