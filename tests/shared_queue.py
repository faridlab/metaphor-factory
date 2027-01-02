"""Exercise shared queues with disposable DIT remotes and offline providers."""

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import contextmanager
from datetime import datetime, timedelta
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sqlite3
import sys
import tempfile
import time


def run(args, *, cwd=None, input=None, expected=0):
    output = subprocess.run(args, cwd=cwd, env=env, input=input, capture_output=True, text=True, timeout=60)
    assert (output.returncode == 0) == (expected == 0), (args, output.stdout, output.stderr)
    return output


def script(name, contents):
    path = bin_dir / name
    path.write_text("#!/bin/sh\nset -e\n" + contents)
    path.chmod(0o700)


def install_tools():
    script("dit", f'''printf '%s %s\\n' "$PWD" "$*" >> {shlex.quote(str(root / 'dit-debug'))}
exec {shlex.quote(real_dit)} "$@" 2>> {shlex.quote(str(root / 'dit-debug'))}
''')
    probe_mode.write_text("denied")
    installed_codex.parent.mkdir()
    (bin_dir / "codex").symlink_to(installed_codex)
    script(installed_codex, f'''if test "$1" = --version && test ! -e "$CODEX_HOME/fixture-login"; then
    test "$0" = {shlex.quote(str(installed_codex))}
    test "$(cat {shlex.quote(str(probe_mode))})" != binary-blocked || exit 71
    echo "codex-cli 0.0.1"
    exit 0
fi
if test "$1" = sandbox; then
    test "$0" = {shlex.quote(str(installed_codex))}
    test -z "$CLAUDE_CONFIG_DIR"
    test ! -e "$CODEX_HOME/fixture-login"
    case "$*" in
        *'default_permissions="factory"'*'":minimal"="read"'*'":slash_tmp"="deny"'*'"'"$0"'"="read"'*'permissions.factory.network.enabled=false'*) ;;
        *) exit 12;;
    esac
    while test "$1" != --; do shift; done
    shift
    test "$1" = /bin/sh
    test "$#" -ge 10
    test "$6" = "$0"
    test "$(dirname "$7")" -ef /tmp
    test "$(dirname "$8")" = "$(dirname "$(dirname "$PWD")")"
    test -f "$(dirname "$9")/.dit/config.yaml"
    (shift 6; for marker do test -f "$marker" || exit 13; done)
    for last do :; done
    test "$(dirname "$last")" = {shlex.quote(env["CLAUDE_CONFIG_DIR"])}
    case "$(cat {shlex.quote(str(probe_mode))})" in
        binary-blocked|tmp-readable) exec "$@";;
        tmp-writable) printf tmp-write; exit 9;;
        unavailable) exit 71;;
        empty) exit 0;;
        readable) exec "$1" "$2" "$3" "$4" "$5" "$6" /dev/null/hidden "$8" "$9" "$last";;
        writable) printf write; exit 6;;
        denied) "$6" --version >/dev/null; printf denied; exit 0;;
        *) exit 14;;
    esac
fi
echo "$0" >> {shlex.quote(str(provider_calls))}
test "$(cat "$CODEX_HOME/fixture-login")" = CODEX_HOME
test -z "$CLAUDE_CONFIG_DIR"
case "$1" in
  --version) echo "codex-cli 0.0.1"; exit 0;;
  login) exit 0;;
esac
if test -f ../../../factory.json && grep -q unattended_worker ../../../factory.json; then
    case "$*" in
        *--sandbox*) exit 15;;
        *'default_permissions="factory"'*'":minimal"="read"'*'":slash_tmp"="deny"'*'"'"$0"'"="read"'*'permissions.factory.network.enabled=false'*) ;;
        *) exit 16;;
    esac
fi
if test -e {shlex.quote(str(root / 'limit'))}; then
  prompt=$(cat)
  echo '{{"type":"thread.started","thread_id":"fixture"}}'
  case "$prompt" in
    *"synthetic model compatibility check"*)
      case "$*" in
        *features.shell_tool=false*features.unified_exec=false*read-only*) ;;
        *) exit 14;;
      esac
      echo "$$" >> {shlex.quote(str(root / 'checks'))}
      case "$(cat {shlex.quote(str(root / 'limit'))})" in
        block) sleep 30;;
        ok)
          echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"yes"}}}}'
          echo '{{"type":"turn.completed","usage":{{"input_tokens":6,"output_tokens":1}}}}'
          exit 0;;
      esac;;
    *) if test "$(cat {shlex.quote(str(root / 'limit'))})" = ok; then
         echo changed >answer.txt
         echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"done"}}}}'
         echo '{{"type":"turn.completed"}}'
         exit 0
       fi;;
  esac
  if test -f {shlex.quote(str(root / 'rejection'))}; then
    cat {shlex.quote(str(root / 'rejection'))}
  else
    echo '{{"type":"error","message":"You’ve hit your usage limit. Try again later."}}'
  fi
  exit 1
fi
cat >/dev/null
echo '{{"type":"thread.started","thread_id":"fixture"}}'
if test ! -e {shlex.quote(str(root / 'measure'))} &&
   test -e {shlex.quote(str(root / 'pause'))} &&
   {{ test ! -e {shlex.quote(str(root / 'pause-run'))} ||
      test "$(basename "$PWD")" = "$(cat {shlex.quote(str(root / 'pause-run'))})"; }}; then
  touch {shlex.quote(str(root / 'started'))}
  while test -e {shlex.quote(str(root / 'pause'))}; do sleep 0.1; done
fi
if test -e {shlex.quote(str(root / 'measure'))}; then
  python3 - {shlex.quote(str(root))} <<'PY'
from pathlib import Path
import sys
import time

root = Path(sys.argv[1])
timeline = root / "timeline"
run = Path.cwd().name
with timeline.open("a") as log:
    print(run, "start", time.monotonic_ns(), file=log)
if (root / "require-overlap").exists():
    # Keep both providers active until each has recorded its start.
    deadline = time.monotonic() + 30
    while timeline.read_text().count(" start ") < 2:
        if time.monotonic() >= deadline:
            raise SystemExit("the second measured provider did not start")
        time.sleep(0.05)
elif (root / "pause").exists():
    # The parent checks the second run while the first provider is active.
    (root / "started").touch()
    while (root / "pause").exists():
        time.sleep(0.05)
with timeline.open("a") as log:
    print(run, "finish", time.monotonic_ns(), file=log)
PY
fi
if test -x {shlex.quote(str(root / 'try-self-approval'))}; then
    {shlex.quote(str(root / 'try-self-approval'))}
fi
printf 'changed\\n' > answer.txt
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"fixture changed"}}}}'
echo '{{"type":"turn.completed"}}'
''')
    script("claude", f'''echo claude >> {shlex.quote(str(provider_calls))}
test "$(cat "$CLAUDE_CONFIG_DIR/fixture-login")" = CLAUDE_CONFIG_DIR
test -z "$CODEX_HOME"
case "$1" in
  --version) echo "0.0.1 (Claude Code)"; exit 0;;
  --help) echo "--restricted --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json"; exit 0;;
  auth) echo '{{"loggedIn":true}}'; exit 0;;
esac
prompt=$(cat)
echo '{{"type":"system","subtype":"init","session_id":"fixture"}}'
if test -f {shlex.quote(str(root / 'claude-limit'))}; then
  case "$prompt" in
    *"synthetic model compatibility check"*)
      while test "$1" != --tools; do shift; done
      test "$2" = ""
      echo "$$" >> {shlex.quote(str(root / 'checks'))};;
  esac
  if test "$(cat {shlex.quote(str(root / 'claude-limit'))})" = limited; then
    cat {shlex.quote(str(root / 'rejection'))}
    exit 1
  fi
fi
if test -e {shlex.quote(str(root / 'findings'))}; then
  echo '{{"type":"result","subtype":"success","is_error":false,"structured_output":{{"summary":"fixture review","findings":[{{"severity":"minor","category":"fixture","file":null,"line":null,"summary":"Fixture note","failure_scenario":"Fixture failure","suggested_fix":"Adjust the fixture"}}]}}}}'
else
  echo '{{"type":"result","subtype":"success","is_error":false,"structured_output":{{"summary":"fixture review","findings":[]}}}}'
fi
''')
    # The unattended fixtures check real queue and approval behavior with an offline
    # command spy. The real container denial integration test lives in isolation_tests.rs.
    containers.mkdir()
    engine_mode.write_text("normal")
    runtime.write_text(f"""#!{sys.executable}
import json, os, sys, time
from pathlib import Path
args = sys.argv[5:]
containers = Path({str(containers)!r})
mode = Path({str(engine_mode)!r}).read_text()
if mode == "hang-" + args[0]:
    # Factory must time out and kill this fake. Bound its lifetime if left behind.
    time.sleep(30)
if args[0] == "info":
    if mode == "no-engine":
        sys.exit(1)
    print(json.dumps({{"OSType": "linux", "SecurityOptions": ["name=rootless"],
                      "MemTotal": 4096 * 1024**2 - 1 if mode == "small-vm" else 8192 * 1024**2,
                      "MemoryLimit": False, "CpuCfsQuota": False, "PidsLimit": False}}))
elif args[0] == "inspect":
    assert ".State.OOMKilled" in args[args.index("--format") + 1]
    print("false")
elif args[0] == "image":
    if mode == "no-image":
        sys.exit(1)
    print("sha256:" + "0" * 64 if mode == "wrong-image" else args[-1])
    print("AWS_SECRET_ACCESS_KEY" if args[-1].endswith("2" * 64) else "PATH")
elif args[0] == "ps":
    selector = args[args.index("--filter") + 1]
    if mode in ("fail", "fail-cleanup") and (containers.parent / selector).exists():
        sys.exit(1)
    assert selector.startswith("label=metaphor.factory.worker=")
    for path in containers.iterdir():
        if selector == "label=" + path.read_text():
            print(path.name)
elif args[0] == "rm":
    assert args[1] == "-f"
    for container in args[2:]:
        (containers / container).unlink()
elif args[0] == "run":
    assert "--network=none" in args and "--cap-drop=ALL" in args and "--read-only" in args
    assert "--pull=never" in args
    assert "--pids-limit=1024" in args and "--cpus=4" in args
    assert "--memory=4096m" in args and "--memory-swap=4096m" in args
    assert int(args[args.index("--user") + 1].split(":")[0]) > 0
    for key in ("OPENAI_API_KEY", "AWS_SECRET_ACCESS_KEY", "SSH_AUTH_SOCK", "CODEX_HOME", "CLAUDE_CONFIG_DIR"):
        assert key not in os.environ
    mounts = [args[i+1] for i, arg in enumerate(args) if arg == "--mount"]
    label = args[args.index("--label") + 1]
    if not mounts:
        assert args[args.index("--entrypoint") + 1] == "/bin/sh"
        assert "--tmpfs" not in args and label.startswith("metaphor.factory.worker=")
        print(4294967296)
        print(0)
        print("400000 100000")
        print("max" if mode == "unlimited-pids" else 1024)
        sys.exit(0)
    assert "--rm" not in args
    if mode in ("fail", "fail-cleanup"):
        (containers.parent / ("label=" + label)).touch()
    assert all("dst=/work" in item and "bind-recursive=disabled" in item for item in mounts)
    assert len(mounts) == 2 and mounts[0].endswith(",dst=/work")
    assert mounts[1].endswith("/.git,dst=/work/.git,readonly")
    if mounts:
        os.chdir(next(field.removeprefix("src=") for field in mounts[0].split(",") if field.startswith("src=")))
    index = args.index("--entrypoint")
    program = args[index+1]
    assert program not in ("codex", "claude")
    with open({str(gate_log)!r}, "a") as log:
        print(os.getcwd(), program, file=log)
    if mode in ("pause", "fail"):
        container = containers / ("a" * 64)
        container.write_text(args[args.index("--label") + 1])
        if mode == "fail":
            sys.exit(1)
        while container.exists() and Path({str(engine_mode)!r}).read_text() == "pause":
            time.sleep(0.05)
        sys.exit(0)
    environment = {{"PATH": {env['PATH']!r}, "XDG_CONFIG_HOME": {env['XDG_CONFIG_HOME']!r}}}
    os.execvpe(program, [program, *args[index+3:]], environment)
else:
    raise AssertionError(args[0])
""")
    runtime.chmod(0o700)


def isolate(member, image_digit="1"):
    member_path, _ = member
    settings = json.loads((member_path / "factory.json").read_text())
    settings["unattended_worker"] = {
        "runtime": str(runtime), "socket": str(root / "fake.sock"), "image": "sha256:" + image_digit * 64,
    }
    (member_path / "factory.json").write_text(json.dumps(settings))


def initialize(path):
    path.mkdir(exist_ok=True)
    run(["git", "init", "-q"], cwd=path)
    (path / "answer.txt").write_text("original\n")
    run(["git", "add", "answer.txt"], cwd=path)
    run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
         "commit", "-qm", "Create fixture"], cwd=path)
    return run(["git", "rev-parse", "HEAD"], cwd=path).stdout.strip()


def seed_trackers(sizes):
    run(["git", "init", "--initial-branch=main"], cwd=tracker)
    run([real_dit, "init"], cwd=tracker)
    titles = ["One shared claim", "Independent issue", "Expired claim",
              *[f"Capacity task {i}" for i in range(4, 31)], "Unreleased fixture",
              "Failed compatibility", "Probe timeout", "Probe cancellation",
              "Lost during implementation", "Interrupted completion", "Lost during preflight",
              "Old failure", "Old review", "Legacy failure", "Legacy review",
              *[f"Queue control {i}" for i in range(42, 60)],
              "Broken build", "Fix the test", "Dirty check", "Reuse checks", "Changed effort",
              "New CLI", "Replaced executable", "Expired checks", "Retry failed check"]
    for number, title in enumerate(titles[:max(sizes)], 1):
        flags = ["--status", "backlog"] if number == 31 else []
        if 42 <= number <= 59:
            flags = ["--priority", "p0" if number == 52 else "p2"]
        run([real_dit, "issue", "new", *flags, title], cwd=tracker)
        if number in sizes:
            # Freeze a packed snapshot before creating the next batch of issues.
            run(["git", "clone", "--bare", "--no-local", str(tracker), str(root / str(number))])


def member(name):
    path = root / name
    path.mkdir()
    checkout = path / "source"
    base = initialize(checkout)
    ditpath = path / f"dit-{name}"
    # Pushes can leave Git maintenance packing loose objects in the bare tracker.
    # Use the Git transport so cloning does not hard-link or copy those files.
    run(["git", "clone", "--no-local", str(remote), str(ditpath)])
    run([real_dit, "workspace", "add", str(ditpath)])
    config = path / "factory.json"
    config.write_text(json.dumps({"version": 1, "state_dir": "state",
        "shared_dit": {"remote": str(remote), "branch": "main"},
        "workspaces": {"example": {"root": "source", "source": "git", "environments": {"local": {}}}}}))
    return (path, base)


def write_policies():
    policy.write_text(json.dumps({"version": 1, "write_paths": ["answer.txt"],
        "commit_subject": "Update fixture evidence", "attempts": 1, "timeout_seconds": 40,
        "gates": [{"name": "Check the fixture", "operation": {"kind": "native", "program": "grep",
            "args": ["-qx", "changed", "answer.txt"]}}]}))
    task.write_text("Write changed to answer.txt in the fixture.")
    # A policy with explicit models would spend compatibility calls before the first attempt.
    model_policy.write_text(json.dumps({**json.loads(policy.read_text()), "providers": {"current": {
        "implement": {"provider": "codex", "model": "fixture", "accepted_tool_version": "0.0.1"},
        "review": {"provider": "claude", "model": "fixture", "accepted_tool_version": "0.0.1"},
    }}}))
    done_policy.write_text(json.dumps({**json.loads(policy.read_text()), "metaphor_done": True}))


def cli(member, *args):
    path, _ = member
    return [str(factory), "--config", str(path / "factory.json"), *args]


def output(member, *args, **kwargs):
    return run(cli(member, *args), **kwargs)


def obj(member, *args):
    return json.loads(output(member, *args).stdout)


def enqueue(member, issue, workspace="example", execution_policy=None, task_file=None):
    path, base = member
    id = str(obj(member, "run", "register", "--tracker", f"dit-{path.name}", "--issue", str(issue))["id"])
    if workspace != "example":
        base = run(["git", "rev-parse", "HEAD"], cwd=path / workspace).stdout.strip()
    assert obj(member, "queue", "enqueue", id, "--workspace", workspace, "--project", ".",
        "--environment", "local", "--base", base, "--policy", str(execution_policy or policy),
        "--task", str(task_file or task))["enqueued"]
    return id


def status(member, id):
    return obj(member, "run", "show", id)["status"]


def remote_issue(issue):
    run(["git", "fetch", str(remote), "main"], cwd=tracker)
    run(["git", "checkout", "--detach", "FETCH_HEAD"], cwd=tracker)
    return json.loads(run([real_dit, "ai", "page", f"#{issue}", "--format", "json", "--budget", "0"], cwd=tracker).stdout)["issue"]


def check_gate(member, run_id, program="grep"):
    checkout = member[0] / "state" / "worktrees" / f"run-{run_id}"
    assert f"{checkout} {program}" in gate_log.read_text().splitlines()


@contextmanager
def paused_queue(member, paused_run, jobs=1, expect_success=True):
    marker = root / "started"
    pause = root / "pause"
    selected_run = root / "pause-run"
    marker.unlink(missing_ok=True)
    selected_run.write_text(f"run-{paused_run}")
    pause.touch()
    with subprocess.Popen(cli(member, "queue", "work", "--jobs", str(jobs)),
                          env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as worker:
        try:
            wait_for(marker.exists, "selected provider never started", worker)
            yield worker
        finally:
            pause.unlink(missing_ok=True)
            stdout, stderr = worker.communicate(timeout=35)
            selected_run.unlink(missing_ok=True)
            assert (worker.returncode == 0) == expect_success, (stdout, stderr)


def wait_for(condition, label, worker=None):
    deadline = time.monotonic() + 30
    while not (result := condition()):
        if worker is not None and worker.poll() is not None:
            raise AssertionError(label, *worker.communicate())
        if time.monotonic() >= deadline:
            raise AssertionError(label)
        time.sleep(0.1)
    return result


def approved_entry(member_info, issue):
    directory, base = member_info
    return {
        "tracker": f"dit-{directory.name}",
        "issue": issue,
        "issue_id": remote_issue(issue)["id"],
        "policy_sha256": hashlib.sha256(policy.read_bytes()).hexdigest(),
        "task_sha256": hashlib.sha256(task.read_bytes()).hexdigest(),
        "execution": {
            "target": {"workspace": "example", "project": ".", "environment": "local"},
            "base": base, "policy": policy.name, "task": task.name,
        },
    }


def catalog(path, *entries):
    path.write_text(json.dumps({"version": 1, "entries": entries}))
    return path


def configure_queue(group, **changes):
    path = group[0] / "factory.json"
    config = json.loads(path.read_text())
    config.update(changes)
    path.write_text(json.dumps(config))


def second_project(group):
    initialize(group[0] / "second")
    configure_queue(group, workspaces={
        name: {"root": path, "source": "git", "environments": {"local": {}}}
        for name, path in (("example", "source"), ("second", "second"))})


def install_spies():
    env["PATH"] = f"{spies}:{env['PATH']}"
    provider_calls.touch()
    paid.touch()
    mode.write_text("normal")
    # These probes are deliberately stalled until Factory cancels or times them out.
    for tool in ("codex", "claude"):
        script(spies / tool, f'''mode=$(cat {shlex.quote(str(mode))})
case "$mode:{tool}:$1" in
    timeout:codex:--version|cancel:claude:auth)
        touch {shlex.quote(str(marker))}
        exec sleep 20;;
esac
case "$1" in
    --version|--help|login|auth) ;;
    *)
        echo {tool} >> {shlex.quote(str(paid))}
        if test "$mode" = fail; then
            mv {shlex.quote(str(remote))} {shlex.quote(str(disconnected))}
            exit 1
        fi
        if test "$mode" = review-outage && test {tool} = claude; then
            mv {shlex.quote(str(remote))} {shlex.quote(str(disconnected))}
        fi;;
esac
exec {shlex.quote(str(bin_dir / tool))} "$@"
''')


def isolation():
    direct = member("direct")
    direct_config = direct[0] / "factory.json"
    local_settings = json.loads(direct_config.read_text())
    del local_settings["shared_dit"]
    direct_config.write_text(json.dumps(local_settings))
    isolate(direct)
    direct_id = str(obj(direct, "run", "register", "--tracker", "dit-direct", "--issue", "1")["id"])
    execute = ("run", "execute", direct_id, "--workspace", "example", "--project", ".",
               "--environment", "local", "--base", direct[1], "--policy", str(policy), "--task", str(task))
    for mode in ("binary-blocked", "tmp-readable", "tmp-writable", "unavailable", "empty", "readable", "writable"):
        probe_mode.write_text(mode)
        refused = output(direct, *execute, expected=1)
        assert "Codex sandbox" in refused.stderr, refused.stderr
        if mode == "binary-blocked":
            assert "cannot start" in refused.stderr, refused.stderr
        if mode.startswith("tmp-"):
            assert "/tmp marker" in refused.stderr, refused.stderr
        assert status(direct, direct_id) == "registered"
        assert obj(direct, "run", "attempts", direct_id) == []
        assert not provider_calls.exists()

    probe_mode.write_text("denied")
    access = obj(direct, "access-check", "--policy", str(policy), "--tracker", "dit-direct")
    assert access["gates"]["location"] == "offline container"
    assert access["codex"]["sandbox_probe"] == "passed" and access["claude"]["tools"] == []
    assert "/tmp" in access["codex"]["blocked"]
    assert not provider_calls.exists()
    output(direct, *execute)
    assert status(direct, direct_id) == "awaiting_approval"

    check_gate(direct, direct_id)
    container_policy = root / "container-policy.json"
    container_policy.write_text(json.dumps({**json.loads(model_policy.read_text()), "gate_isolation": "container"}))
    local_id = enqueue(direct, 2, execution_policy=container_policy)
    probe_mode.write_text("readable")
    before_calls = provider_calls.read_text()
    worker_settings = direct_config.read_text()
    custom = json.loads(worker_settings)
    custom["unattended_worker"]["limits"] = {"memory_mib": 7168, "cpus": 6, "processes": 1536}
    direct_config.write_text(json.dumps(custom))
    preview = obj(direct, "plan", "--policy", str(container_policy))
    assert all(value in preview["gate_guarantee"] for value in ("7168 MiB", "6 CPUs", "1536 processes"))
    for mode in ("no-config", "no-engine", "no-image", "wrong-image", "unlimited-pids", "small-vm"):
        direct_config.write_text(json.dumps(local_settings) if mode == "no-config" else worker_settings)
        engine_mode.write_text(mode)
        refused = output(direct, "queue", "work", expected=1)
        assert "Codex sandbox" not in refused.stderr
        if mode == "unlimited-pids":
            assert "pids.max" in refused.stderr and "max" in refused.stderr, refused.stderr
        if mode == "small-vm":
            assert "4096 MiB" in refused.stderr and "4095 MiB" in refused.stderr, refused.stderr
        assert status(direct, local_id) == "registered"
        assert obj(direct, "queue", "list")[0]["hold_reason"] == "isolation_required"
        output(direct, "check-providers", "--policy", str(container_policy), expected=1)
        assert provider_calls.read_text() == before_calls
    engine_mode.write_text("normal")
    assert "Codex sandbox" in output(direct, "queue", "work", expected=1).stderr
    assert provider_calls.read_text() == before_calls
    assert obj(direct, "run", "attempts", local_id) == []
    assert obj(direct, "queue", "list")[0]["hold_reason"] == "isolation_required"
    probe_mode.write_text("denied")
    output(direct, "queue", "work")
    assert status(direct, local_id) == "awaiting_approval"
    check_gate(direct, local_id)
    for run_id in (direct_id, local_id):
        evidence = direct[0] / "state" / "artifacts" / f"run-{run_id}"
        assert json.loads((evidence / "plan.json").read_text())["gate_isolation"] == "container"
        receipt = json.loads((evidence / "gate-0.json").read_text())
        assert receipt["image_digest"] == "sha256:" + "1" * 64
        assert receipt["limits"] == {"memory_mib": 4096, "cpus": 4, "processes": 1024}
    assert set(provider_calls.read_text().splitlines()) == {str(installed_codex), "claude"}
    print("Direct and queued runs held unsafe sandboxes before any calls, then used host sign-in and offline gates.")

    check_worker_recovery(direct, direct_id, direct_config)
    print("Recovery after a killed gate retried a stalled removal and spared the other worker.")


def check_worker_recovery(direct, direct_id, direct_config):
    other = containers / ("b" * 64)
    other.write_text("metaphor.factory.worker=" + "b" * 32)
    ours = containers / ("a" * 64)
    run_id = enqueue(direct, 3)
    recover = ("run", "recover", run_id, "--confirmed-stopped")
    engine_mode.write_text("pause")
    with subprocess.Popen(cli(direct, "queue", "work"), env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as runner:
        try:
            for _ in range(200):
                if ours.exists() and ours.read_text():
                    break
                assert runner.poll() is None, runner.communicate()
                time.sleep(0.05)
            else:
                raise AssertionError("gate never started")
            output(direct, *recover, expected=1)
            assert ours.exists()
        finally:
            runner.kill()
            runner.wait(timeout=5)
            engine_mode.write_text("normal")
    assert status(direct, run_id) == "checking"
    obj(direct, "run", "recover", direct_id, "--confirmed-stopped")
    assert ours.exists()
    original = direct_config.read_text()
    settings = json.loads(original)
    settings["unattended_worker"]["socket"] += ".other"
    try:
        direct_config.write_text(json.dumps(settings))
        assert "original engine socket" in output(direct, *recover, expected=1).stderr
        assert status(direct, run_id) == "checking" and ours.exists()
    finally:
        direct_config.write_text(original)
    engine_mode.write_text("hang-rm")
    started = time.monotonic()
    error = output(direct, *recover, expected=1).stderr
    assert time.monotonic() - started < 10 and "timeout" in error and "rm" in error, error
    assert status(direct, run_id) == "checking" and ours.exists()
    engine_mode.write_text("normal")
    assert obj(direct, *recover)["recovered"] == 1
    assert not ours.exists() and other.exists()
    assert obj(direct, *recover)["recovered"] == 0
    assert status(direct, run_id) == "recovered"
    failed = enqueue(direct, 4)
    engine_mode.write_text("fail")
    error = output(direct, "queue", "work", expected=1).stderr
    assert "Check the fixture" in error and "cleanup" in error, error
    assert status(direct, failed) == "gate_held" and ours.exists()
    engine_mode.write_text("normal")
    obj(direct, "run", "recover", failed, "--confirmed-stopped")
    assert not ours.exists() and other.exists()
    reviewed = enqueue(direct, 5)
    engine_mode.write_text("fail-cleanup")
    error = output(direct, "queue", "work", expected=1).stderr
    assert "awaiting_approval" in error and "cleanup" in error, error
    engine_mode.write_text("normal")
    obj(direct, "run", "recover", reviewed, "--confirmed-stopped")
    assert status(direct, reviewed) == "awaiting_approval" and other.exists()
    other.unlink()


def contention():
    first, second, third = [member(name) for name in ("first", "second", "third")]
    first_id, second_id, third_id = enqueue(first, 1), enqueue(second, 1), enqueue(third, 2)
    remote.rename(disconnected)
    try:
        outage = obj(first, "queue", "work")
        assert outage == {"run_id": int(first_id), "status": "dit_unavailable"}
        assert len(obj(first, "run", "attempts", first_id)) == 0
        assert obj(first, "queue", "list")[0]["dispatched"] is False
    finally:
        disconnected.rename(remote)

    with subprocess.Popen(cli(first, "queue", "work"), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as a:
        b = subprocess.run(cli(second, "queue", "work"), env=env, capture_output=True, text=True, timeout=30)
        a_out, a_error = a.communicate(timeout=30)
    assert status(first, first_id) == "awaiting_approval" or status(second, second_id) == "awaiting_approval", (a_out, a_error, b.stdout, b.stderr)
    assert sum(status(member, id) == "awaiting_approval" for member, id in ((first, first_id), (second, second_id))) == 1
    winner, winner_id, loser, loser_id = ((first, first_id, second, second_id)
        if status(first, first_id) == "awaiting_approval" else (second, second_id, first, first_id))
    assert len(obj(loser, "run", "attempts", loser_id)) == 0
    assert remote_issue(1)["status"] == "review"
    output(third, "queue", "work")
    assert status(third, third_id) == "awaiting_approval" and remote_issue(2)["status"] == "review"
    revision = obj(winner, "queue", "decisions")[0]["tested_revision"]
    approval = ("run", "approve", winner_id, "--revision", revision, "--operator", "Pilot Operator", "--complete-issue")
    output(winner, *approval)
    output(winner, *approval)
    assert remote_issue(1)["status"] == "done" and remote_issue(2)["status"] == "review"
    assert run([real_dit, "issue", "show", "#1"], cwd=tracker).stdout.count("Factory receipt:") == 1
    print("Shared pilot: one dispatch under contention; the third runner progressed; retry published one approval.")


def expiry():
    third, winner = member("expired"), member("replacement")
    expired_id = enqueue(third, 3)
    replacement_id = enqueue(winner, 3)
    (root / "pause").touch()
    try:
        with subprocess.Popen(cli(third, "queue", "work"), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as old:
            try:
                wait_for((root / "started").exists, "old worker never started", old)
            except AssertionError:
                old.terminate()
                raise
            claim = remote_issue(3)
            issue_file = next(p for p in (tracker / "issues").rglob("*.md") if claim["id"] in p.read_text())
            before = issue_file.read_text()
            issue_file.write_text(before.replace(claim["claim"]["at"], "2000-01-01T00:00:00Z"))
            run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "commit", "-am", "Simulate lease expiry"], cwd=tracker)
            run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
            assert remote_issue(3)["claim"]["state"] == "stale"
            # Let both providers return. The old worker can no longer publish.
            (root / "pause").unlink()
            output(winner, "queue", "work")
            _, stderr = old.communicate(timeout=20)
            assert "claim or result is no longer current" in stderr, stderr
    finally:
        (root / "pause").unlink(missing_ok=True)
    assert status(third, expired_id) == "tracker_held"
    assert status(winner, replacement_id) == "awaiting_approval"
    assert remote_issue(3)["status"] == "review"
    assert obj(third, "queue", "work")["status"] == "dit_claim_lost"
    assert output(third, "queue", "work").stdout == ""
    print("Shared pilot: expired worker was fenced out; another runner took over and published review.")


def parallel_member(name):
    winner = member(name)
    parallel_path, _ = winner
    initialize(parallel_path / "alternate")
    parallel_config = parallel_path / "factory.json"
    settings = json.loads(parallel_config.read_text())
    settings["decision_limits"] = {"total": 30, "per_project": 30}
    settings["workspaces"]["alternate"] = {"root": "alternate", "source": "git", "environments": {"local": {}}}
    parallel_config.write_text(json.dumps(settings))
    return winner, parallel_config, settings


def capacity():
    winner, parallel_config, settings = parallel_member("capacity")
    parallel_path, _ = winner
    (root / "measure").touch()

    def measured_pair(issues, jobs, second_workspace, must_overlap):
        timeline = root / "timeline"
        timeline.write_text("")
        first_id, second_id = enqueue(winner, issues[0]), enqueue(winner, issues[1], second_workspace)
        require_overlap = root / "require-overlap"
        if must_overlap:
            require_overlap.touch()
        start = time.monotonic()
        try:
            if must_overlap:
                output(winner, "queue", "work", "--jobs", str(jobs))
            else:
                with paused_queue(winner, first_id, jobs):
                    assert status(winner, first_id) == "implementing"
                    assert status(winner, second_id) == "registered"
                    queued = obj(winner, "queue", "list")
                    second = next(item for item in queued if item["run"]["id"] == int(second_id))
                    assert not second["dispatched"]
        finally:
            require_overlap.unlink(missing_ok=True)
        elapsed = time.monotonic() - start
        assert all(status(winner, id) == "awaiting_approval" for id in (first_id, second_id))
        events = [line.split() for line in timeline.read_text().splitlines()]
        assert len(events) == 4, events
        assert all([event for job, event, _ in events if job == f"run-{id}"] == ["start", "finish"]
            for id in (first_id, second_id)), events
        assert (events[1][1] == "start") == must_overlap, events
        return elapsed

    serial = measured_pair((4, 5), 1, "alternate", False)
    parallel = measured_pair((6, 7), 2, "alternate", True)
    same_repository = measured_pair((8, 9), 2, "example", False)
    for workspace in ("example", "alternate"):
        (parallel_path / settings["workspaces"][workspace]["root"] / "orcargo.yml").write_text("{}")
        settings["workspaces"][workspace]["environments"]["local"] = {"orcargo": {"config": "orcargo.yml", "environment": "local"}}
    parallel_config.write_text(json.dumps(settings))
    orcargo = measured_pair((10, 11), 2, "alternate", False)
    print(f"Capacity pilot: serial {serial:.2f}s; independent {parallel:.2f}s; same repo {same_repository:.2f}s; Orcargo {orcargo:.2f}s.")


def outage():
    third = member("outage")
    original_policy = policy.read_text()
    policy.write_text(json.dumps({**json.loads(original_policy), "metaphor_done": True}))
    real_metaphor = env.get("FACTORY_TEST_METAPHOR")
    if real_metaphor:
        source = third[0] / "source"
        run(["git", "remote", "add", "origin", "https://example.invalid/factory-pilot.git"], cwd=source)
        (source / "metaphor.yaml").write_text("version: 1\nprojects: []\n")
        (source / "metaphor.done.json").write_text(json.dumps({
            "repos": {"factory-pilot": {"run": [["true"]]}},
            "phone_max_width": 500,
            "desktop_min_width": 1000,
        }))
        script("metaphor", f'''{shlex.quote(str(Path(real_metaphor).resolve()))} "$@"
printf '%s\\n' "$2" >> {shlex.quote(str(root / "completion-checks"))}
''')
    else:
        script("metaphor", f'''test "$1" = "done"
    reference="$2"
    shift 2
    while test "$#" -gt 1; do
      if test "$1" = "--dit"; then
        cd "$2"
        {shlex.quote(real_dit)} issue show "$reference" | grep -q "status: review"
        printf '%s\\n' "$reference" >> {shlex.quote(str(root / "completion-checks"))}
        exit 0
      fi
      shift
    done
    exit 2
    ''')
    outage_id = enqueue(third, 12)
    (root / "pause").touch()
    with subprocess.Popen(cli(third, "queue", "work"), env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as worker:
        try:
            wait_for((root / "started").exists, "outage worker never started", worker)
            assert remote_issue(12)["status"] == "in_progress"
            remote.rename(disconnected)
            (root / "pause").unlink()
            _, stderr = worker.communicate(timeout=25)
            assert "shared DIT Git operation failed: fetch" in stderr, stderr
        finally:
            (root / "pause").unlink(missing_ok=True)
            if disconnected.exists():
                disconnected.rename(remote)
    held = obj(third, "run", "audit", outage_id)
    assert held["run"]["status"] == "tracker_held" and len(held["attempts"]) == 2
    dirty = third[0] / "state" / "worktrees" / f"run-{outage_id}" / "dirty-marker"
    dirty.touch()
    assert obj(third, "queue", "work")["status"] == "inputs_changed"
    assert remote_issue(12)["status"] == "in_progress"
    dirty.unlink()
    resumed = obj(third, "queue", "work")
    assert resumed["resumed_review"] and resumed["status"] == "awaiting_approval"
    assert resumed["tested_revision"] == held["review"]["revision"]
    assert obj(third, "run", "audit", outage_id)["attempts"] == held["attempts"]
    assert remote_issue(12)["status"] == "review"
    completion = third[0] / "state" / "artifacts" / f"run-{outage_id}" / "completion.json"
    assert json.loads(completion.read_text())["outcome"] == "passed"
    assert output(third, "queue", "work").stdout == ""
    assert (root / "completion-checks").read_text().splitlines() == ["#12"]
    policy.write_text(original_policy)
    print("A reviewed run republished after the remote returned, verified its checkout and completion gate, and retained both original attempts.")


def writer():
    winner = member("writer")
    parallel_path, _ = winner
    contender_path, _ = member("contender")
    contender = (contender_path, winner[1])
    contender_config = contender_path / "factory.json"
    contender_settings = json.loads(contender_config.read_text())
    contender_settings["workspaces"]["example"]["root"] = str(parallel_path / "source")
    contender_config.write_text(json.dumps(contender_settings))
    writer_id = enqueue(winner, 13)
    contender_id = enqueue(contender, 14)
    with paused_queue(winner, writer_id):
        held = obj(contender, "queue", "work")
        assert held == {"run_id": int(contender_id), "status": "repository_busy"}
        assert obj(contender, "queue", "list")[0]["dispatched"] is False
        assert obj(contender, "run", "attempts", contender_id) == []
        assert remote_issue(14)["status"] == "todo"
    output(contender, "queue", "work")
    assert status(contender, contender_id) == "awaiting_approval"
    assert len(obj(contender, "run", "attempts", contender_id)) == 2
    print("Different Factory state directories deferred a shared repository writer, then retried the queued task once.")


def slots():
    winner, parallel_config, settings = parallel_member("slots")
    parallel_path, _ = winner
    initialize(parallel_path / "another")
    settings["workspaces"]["another"] = {"root": "another", "source": "git", "environments": {"local": {}}}
    parallel_config.write_text(json.dumps(settings))
    paused_id = enqueue(winner, 15)
    fast_id = enqueue(winner, 16, "alternate")
    third_id = enqueue(winner, 17, "another")
    with paused_queue(winner, paused_id, jobs=2) as worker:
        wait_for(lambda: status(winner, third_id) == "awaiting_approval",
                 "the third task did not use the free slot", worker)
        assert status(winner, paused_id) == "implementing"
        overview = obj(winner, "queue", "status")
        assert overview["worker_active"] and overview["running"] == 1
        assert status(winner, fast_id) == "awaiting_approval"
        assert len(obj(winner, "run", "attempts", third_id)) == 2
    print("The third independent run reached review while the first still occupied its slot.")


def publish_claim_edit():
    # A renewal can advance main while the fixture edits a claim. Only a
    # competing write warrants refreshing the checkout and making the edit again.
    push = subprocess.run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker,
                          env=env, capture_output=True, text=True, timeout=60)
    if push.returncode == 0:
        return True
    base = run(["git", "rev-parse", "FETCH_HEAD"], cwd=tracker).stdout
    if run(["git", "rev-parse", "refs/heads/main"], cwd=remote).stdout == base:
        raise AssertionError((push.stdout, push.stderr))
    return False


def take_over(issue):
    def publish():
        remote_issue(issue)
        run([real_dit, "claim", f"#{issue}", "--takeover", "--me", "peer-fixture"], cwd=tracker)
        return publish_claim_edit()

    wait_for(publish, "the peer could not take over the claim")


def renewal():
    winner = member("renewal")
    parallel_config = winner[0] / "factory.json"
    settings = json.loads(parallel_config.read_text())
    settings["shared_dit"]["renew_interval_seconds"] = 1
    parallel_config.write_text(json.dumps(settings))
    long_run = enqueue(winner, 18)

    def age_claim():
        claim = remote_issue(18)
        original = claim["claim"]
        aged_at = (datetime.fromisoformat(original["at"].replace("Z", "+00:00")) - timedelta(minutes=12)).isoformat().replace("+00:00", "Z")
        issue_file = next(path for path in (tracker / "issues").rglob("*.md") if claim["id"] in path.read_text())
        before = issue_file.read_text()
        issue_file.write_text(before.replace(f"claimed_at: {original['at']}", f"claimed_at: {aged_at}"))
        run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "commit", "-am", "Simulate an aging live claim"], cwd=tracker)
        if publish_claim_edit():
            return original, aged_at

    with paused_queue(winner, long_run):
        original, aged_at = wait_for(age_claim, "could not age the live claim")
        for _ in range(60):
            renewed = remote_issue(18)["claim"]
            if renewed["at"] != aged_at:
                assert renewed["by"] == original["by"] and renewed["state"] == "live"
                assert renewed["expires_at"] >= original["expires_at"]
                break
            time.sleep(0.1)
        else:
            raise AssertionError("the live lease was not renewed")
    assert status(winner, long_run) == "awaiting_approval"
    completed = remote_issue(18)
    assert completed["status"] == "review"
    assert (completed.get("claim") or {}).get("state") != "live"

    losing_run = enqueue(winner, 19)
    with paused_queue(winner, losing_run, expect_success=False) as worker:
        take_over(19)
        peer = remote_issue(19)["claim"]
        wait_for(lambda: worker.poll() is not None, "worker did not stop after takeover")
        assert remote_issue(19)["claim"] == peer
    assert status(winner, losing_run) == "tracker_held"
    assert remote_issue(19)["claim"]["by"] == "peer-fixture"
    print("The worker renewed an aging live lease, stopped at review, and left a replacement owner's claim untouched.")


def watch():
    watcher = member("watcher")
    failing_policy = root / "failing-policy.json"
    failing = json.loads(policy.read_text())
    failing["gates"][0]["operation"] = {"kind": "native", "program": "false", "args": []}
    failing_policy.write_text(json.dumps(failing))
    blocked_task = root / "watch-task.md"
    original_brief = task.read_text()
    blocked_task.write_text(original_brief)
    bad_id = enqueue(watcher, 20, execution_policy=failing_policy)
    isolate(watcher, image_digit="2")
    refusal = output(watcher, "queue", "work", expected=1)
    assert "isolated worker image declares credential-like environment variable AWS_SECRET_ACCESS_KEY" in refusal.stderr
    assert obj(watcher, "run", "attempts", bad_id) == []
    assert obj(watcher, "queue", "list")[0]["hold_reason"] == "isolation_required"
    isolate(watcher)
    held_id = enqueue(watcher, 22, task_file=blocked_task)
    blocked_task.write_text("Changed after enqueue")
    shutting_down = False
    with subprocess.Popen(cli(watcher, "queue", "work", "--watch", "--every", "1"), env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as worker:
        try:
            wait_for(lambda: status(watcher, bad_id) == "gate_held", "watcher did not process failed gate")
            wait_for(lambda: any(item["run"]["id"] == int(held_id) and item["hold_reason"] == "inputs_changed"
                                 for item in obj(watcher, "queue", "list")), "watcher did not report held input")
            assert worker.poll() is None
            assert "could not acquire the execution lock" in output(watcher, "queue", "work", expected=1).stderr
            ready_id = enqueue(watcher, 21)
            blocked_task.write_text(original_brief)
            wait_for(lambda: status(watcher, ready_id) == status(watcher, held_id) == "awaiting_approval",
                     "watcher did not pick up new work and retry the restored input")
            assert len(obj(watcher, "run", "attempts", ready_id)) == 2
            assert len(obj(watcher, "run", "attempts", held_id)) == 2
            check_gate(watcher, bad_id, "false")
            check_gate(watcher, ready_id)
            check_gate(watcher, held_id)
            shutting_down = True
        finally:
            if worker.poll() is None:
                worker.send_signal(signal.SIGINT)
            stdout, stderr = worker.communicate(timeout=3)
            if shutting_down:
                assert worker.returncode == 0, stderr
    assert len([event for event in map(json.loads, stdout.splitlines())
                if event.get("status") == "awaiting_approval"]) == 2
    print("Watch mode continued past a failed gate, picked up newly queued work, retried a restored input, and stopped on SIGINT.")


def intake():
    intake_worker = member("intake")
    intake_peer = member("intake-peer")
    approved = approved_entry(intake_worker, 23)
    initial = catalog(root / "approved.json", approved)
    with ThreadPoolExecutor(max_workers=2) as workers:
        imports = [workers.submit(obj, intake_worker, "queue", "import", str(initial)) for _ in range(2)]
        imported = [job.result() for job in imports]
    assert sorted(entry["enqueued"] for entry in imported) == [False, True]
    assert imported[0]["run_id"] == imported[1]["run_id"]
    assert len(obj(intake_worker, "queue", "list")) == 1

    mismatch = approved_entry(intake_worker, 24)
    mismatch["task_sha256"] = "0" * 64
    wrong_identity = approved_entry(intake_worker, 25)
    wrong_identity["issue_id"] = approved["issue_id"]
    valid = approved_entry(intake_worker, 26)
    mixed = catalog(root / "mixed.json", mismatch, wrong_identity, valid)
    mixed_result = output(intake_worker, "queue", "import", str(mixed), expected=1)
    assert "catalog checksums" in mixed_result.stderr and "different DIT issue identity" in mixed_result.stderr
    assert json.loads(mixed_result.stdout)["issue"] == 26
    assert {entry["run"]["task"]["issue"] for entry in obj(intake_worker, "queue", "list")} == {23, 26}
    assert remote_issue(24)["status"] == remote_issue(25)["status"] == "todo"

    peer_catalog = catalog(root / "peer-catalog.json", approved_entry(intake_peer, 23))
    peer_run = obj(intake_peer, "queue", "import", str(peer_catalog))["run_id"]
    with ThreadPoolExecutor(max_workers=2) as workers:
        a = workers.submit(output, intake_worker, "queue", "work")
        b = workers.submit(output, intake_peer, "queue", "work")
        a.result()
        b.result()
    assert remote_issue(23)["status"] == "review"
    assert sorted((len(obj(intake_worker, "run", "attempts", str(imported[0]["run_id"]))),
                   len(obj(intake_peer, "run", "attempts", str(peer_run))))) == [0, 2]

    isolate(intake_worker)
    waiting_catalog = catalog(root / "watch-intake.json")
    with subprocess.Popen(cli(intake_worker, "queue", "work", "--watch", "--every", "1", "--intake", str(waiting_catalog)),
                          env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as worker:
        try:
            def watcher_has_lease():
                probe = subprocess.run(cli(intake_worker, "queue", "work"), env=env,
                                       capture_output=True, text=True, timeout=5)
                return probe.returncode != 0 and "execution lock" in probe.stderr

            # A competing worker can win the lease if it probes before watch starts.
            wait_for(lambda: obj(intake_worker, "queue", "status")["worker_active"],
                     "catalog watcher did not start", worker)
            wait_for(watcher_has_lease, "catalog watcher did not acquire the worker lease", worker)
            replacement = root / "catalog-next.json"
            catalog(replacement, approved_entry(intake_worker, 27)).replace(waiting_catalog)
            wait_for(lambda: any(item["run"]["task"]["issue"] == 27
                                 and item["run"]["status"] == "awaiting_approval"
                                 for item in obj(intake_worker, "queue", "decisions")),
                     "watcher never picked up the catalog entry")
        finally:
            if worker.poll() is None:
                worker.send_signal(signal.SIGINT)
            stdout, stderr = worker.communicate(timeout=5)
            assert worker.returncode == 0, stderr
    events = [json.loads(line) for line in stdout.splitlines()]
    assert len([event for event in events if event.get("source") == "intake"]) == 1
    assert events[-1]["status"] == "awaiting_approval"
    assert obj(intake_worker, "queue", "import", str(waiting_catalog))["enqueued"] is False
    print("Catalog intake rejected wrong bytes and issue identity, imported once per store, used the shared DIT claim, and picked up new catalog entries while watching.")


def draft():
    author = member("catalog-author")
    author_path, author_base = author
    draft_task = root / "draft-task.md"
    original_content = task.read_text()
    draft_task.write_text(original_content)
    draft = obj(author, "queue", "draft", "--tracker", "dit-catalog-author", "--issue", "28",
                "--workspace", "example", "--project", ".", "--environment", "local",
                "--base", author_base, "--policy", str(policy), "--task", str(draft_task))
    assert draft["entries"][0]["issue_id"] == remote_issue(28)["id"]
    assert draft["entries"][0]["task_sha256"] == hashlib.sha256(draft_task.read_bytes()).hexdigest()
    assert draft["entries"][0]["policy_sha256"] == hashlib.sha256(policy.read_bytes()).hexdigest()
    assert remote_issue(28)["status"] == "todo"
    assert not (author_path / "state" / "factory.sqlite3").exists()
    saved_draft = root / "draft-approved.json"
    saved_draft.write_text(json.dumps(draft))
    draft_task.write_text("The content changed after the draft.")
    assert "catalog checksums" in output(author, "queue", "import", str(saved_draft), expected=1).stderr
    assert obj(author, "queue", "list") == []
    draft_task.write_text(original_content)
    admitted = obj(author, "queue", "import", str(saved_draft))
    assert admitted["enqueued"] and admitted["issue"] == 28
    remote_issue(30)
    run([real_dit, "issue", "new", "--status", "backlog", "Unreleased fixture"], cwd=tracker)
    run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
    run(["git", "pull", "--ff-only"], cwd=author_path / "dit-catalog-author")
    scheduled_catalog = catalog(root / "scheduled-approval.json", draft["entries"][0], approved_entry(author, 31))
    schedule_root = root / "scheduled"
    schedule_root.mkdir()
    schedule_factory = schedule_root / "metaphor-factory"
    initialize(schedule_factory)
    (schedule_factory / "docs").mkdir()
    (schedule_factory / "docs" / "roadmap-assessments.md").write_text("Fixture roadmap")
    (schedule_root / "metaphor-dit").symlink_to(tracker, target_is_directory=True)
    resolution = str(admitted["run_id"])
    self_approval = root / "try-self-approval"
    approval_args = " ".join(shlex.quote(arg) for arg in cli(
        author, "run", "approve", resolution, "--revision", author_base,
        "--operator", "fixture", "--complete-issue",
    ))
    self_approval.write_text(
        "#!/bin/sh\nset -e\n"
        f"if {approval_args} >/dev/null 2>&1; then exit 1; fi\n"
        f"touch {shlex.quote(str(root / 'self-approval-denied'))}\n"
    )
    self_approval.chmod(0o700)
    isolate(author)
    supervisor = Path(__file__).resolve().parents[1] / "scripts" / "continue-local.py"
    scheduled = subprocess.run([sys.executable, str(supervisor), "tick", "--workspace", str(schedule_root),
        "--factory", str(factory), "--config", str(author_path / "factory.json"),
        "--catalog", str(scheduled_catalog)], env=env, text=True, capture_output=True, timeout=60)
    if scheduled.returncode != 0:
        log = schedule_factory / ".metaphor-factory" / "continuation" / "last-run.log"
        raise AssertionError((scheduled.stdout, scheduled.stderr, log.read_text() if log.exists() else ""))
    assert json.loads(scheduled.stdout)["outcome"] == "completed"
    self_approval.unlink()
    assert (root / "self-approval-denied").is_file()
    assert status(author, resolution) == "awaiting_approval"
    check_gate(author, resolution)
    assert remote_issue(28)["status"] == "review"
    assert remote_issue(31)["status"] == "backlog"
    backlog = next(item for item in obj(author, "queue", "list") if item["run"]["task"]["issue"] == 31)
    assert obj(author, "run", "attempts", str(backlog["run"]["id"])) == []
    overview = obj(author, "queue", "status")
    assert overview["decisions"] == 1
    audit = obj(author, "run", "audit", resolution)
    assert len(audit["attempts"]) == 2 and audit["approvals"] == []
    review = run([real_dit, "issue", "show", "#28"], cwd=tracker).stdout
    assert f'tested revision {audit["review"]["revision"]}' in review
    approval = obj(author, "run", "approve", resolution, "--revision", audit["review"]["revision"],
                   "--operator", "fixture-owner", "--complete-issue")
    assert approval["tested"] == audit["review"]["revision"]
    assert remote_issue(28)["status"] == "done"
    print("Scheduled queue held a backlog task and rejected a provider child approval; owner approval closed the reviewed revision.")
    print("Catalog draft created no run, rejected changed content, and executed the reviewed inputs after import.")


def pause():
    operator = member("queue-operator")
    isolate(operator)
    operator_catalog = catalog(root / "pause-catalog.json", approved_entry(operator, 29), approved_entry(operator, 30))
    entries = [json.loads(line) for line in output(operator, "queue", "import", str(operator_catalog)).stdout.splitlines()]
    paused_id, other_id = [str(entry["run_id"]) for entry in entries]
    assert obj(operator, "queue", "pause", paused_id)["paused"]
    with subprocess.Popen(cli(operator, "queue", "work", "--watch", "--every", "1", "--intake", str(operator_catalog)),
                          env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as worker:
        try:
            wait_for(lambda: status(operator, other_id) == "awaiting_approval", "independent queued work did not progress")
            assert obj(operator, "run", "attempts", paused_id) == []
            item = next(item for item in obj(operator, "queue", "list") if str(item["run"]["id"]) == paused_id)
            assert item["hold_reason"] == "operator_paused" and item["dispatched"] is False
            overview = obj(operator, "queue", "status")
            assert overview["worker_active"] and overview["paused"] == 1
            assert remote_issue(29)["status"] == "todo"
            assert obj(operator, "queue", "resume", paused_id)["paused"] is False
            wait_for(lambda: status(operator, paused_id) == "awaiting_approval", "resumed run did not execute")
            assert len(obj(operator, "run", "attempts", paused_id)) == 2
            # The run lease outlives the final status while its worker is removed.
            wait_for(lambda: "undispatched queue entry" in output(operator, "queue", "pause", paused_id, expected=1).stderr,
                     "a dispatched run was not refused")
        finally:
            worker.send_signal(signal.SIGINT)
            _, stderr = worker.communicate(timeout=4)
            assert worker.returncode == 0, stderr
    assert obj(operator, "queue", "status")["worker_active"] is False
    print("Operator pause survived catalog reimports; independent work advanced and the resumed run executed exactly once.")


def recovery():
    install_spies()
    recovery = member("recovery")
    mode.write_text("fail")
    failed = enqueue(recovery, 32, execution_policy=model_policy)
    remote.rename(disconnected)
    try:
        assert obj(recovery, "queue", "work")["status"] == "dit_unavailable"
        assert paid.read_text() == ""
    finally:
        disconnected.rename(remote)
    try:
        assert "compatibility check failed" in output(recovery, "queue", "work", expected=1).stderr
        assert paid.read_text().splitlines() == ["codex"]
        assert obj(recovery, "run", "attempts", failed) == []
        assert obj(recovery, "queue", "list")[0]["pending_failure"]
        assert obj(recovery, "run", "recover", failed, "--confirmed-stopped")["pending_failure"]
        assert obj(recovery, "queue", "work")["status"] == "dit_unavailable"
    finally:
        disconnected.rename(remote)
    calls = provider_calls.read_text()
    assert obj(recovery, "queue", "work") == {
        "run_id": int(failed), "status": "failed", "published_failure": True,
    }
    assert remote_issue(32)["status"] == "todo"
    stop = obj(recovery, "run", "show", failed)["stop"]
    assert stop["code"] == "provider"
    assert obj(recovery, "run", "audit", failed)["stop"] == stop
    assert obj(recovery, "queue", "list")[0]["stop"] == stop
    for view in ["show", "follow"]:
        assert output(recovery, "console", view, failed).stdout.count(stop["reason"]) == 1
    history = run([real_dit, "issue", "show", "#32"], cwd=tracker).stdout
    assert history.count(f'[{stop["code"]}] {stop["reason"]}') == 1
    assert run([real_dit, "issue", "show", "#32"], cwd=tracker).stdout.count("did not pass") == 1
    assert output(recovery, "queue", "work").stdout == ""
    assert provider_calls.read_text() == calls and paid.read_text().splitlines() == ["codex"]

    mode.write_text("timeout")
    short_policy = root / "short-policy.json"
    short_policy.write_text(json.dumps({**json.loads(model_policy.read_text()), "timeout_seconds": 1}))
    timed = enqueue(recovery, 33, execution_policy=short_policy)
    assert "timeout" in output(recovery, "queue", "work", expected=1).stderr
    assert status(recovery, timed) == "failed" and remote_issue(33)["status"] == "todo"
    marker.unlink()
    mode.write_text("cancel")
    cancelled = enqueue(recovery, 34, execution_policy=model_policy)
    with subprocess.Popen(cli(recovery, "queue", "work"), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as worker:
        wait_for(marker.exists, "Claude sign-in probe never started")
        worker.send_signal(signal.SIGINT)
        worker.communicate(timeout=6)
    assert status(recovery, cancelled) == "cancelled" and remote_issue(34)["status"] == "todo"
    assert paid.read_text().splitlines() == ["codex"]

    mode.write_text("normal")
    owner = member("lease-owner")
    owner_config = owner[0] / "factory.json"
    config = json.loads(owner_config.read_text())
    config["shared_dit"]["renew_interval_seconds"] = 1
    owner_config.write_text(json.dumps(config))
    for issue, profile in ((35, policy), (37, model_policy)):
        lost = enqueue(owner, issue, execution_policy=profile)
        paid.write_text("")
        (root / "started").unlink(missing_ok=True)
        (root / "pause").touch()
        try:
            with subprocess.Popen(cli(owner, "queue", "work"), env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as worker:
                wait_for((root / "started").exists, "Codex never started", worker)
                take_over(issue)
                _, stderr = worker.communicate(timeout=10)
                assert "claim or result is no longer current" in stderr, stderr
        finally:
            (root / "pause").unlink(missing_ok=True)
        assert status(owner, lost) == "tracker_held"
        assert paid.read_text().splitlines() == ["codex"]
        assert obj(owner, "queue", "work")["status"] == "dit_claim_lost"
        assert output(owner, "queue", "work").stdout == ""
        assert remote_issue(issue)["claim"]["by"] == "peer-fixture"

    mode.write_text("review-outage")
    resuming = enqueue(recovery, 36, execution_policy=done_policy)
    try:
        output(recovery, "queue", "work", expected=1)
        assert status(recovery, resuming) == "tracker_held"
    finally:
        disconnected.rename(remote)
    marker.unlink()
    script(spies / "metaphor", f'touch {shlex.quote(str(marker))}\nexec sleep 20\n')
    with subprocess.Popen(cli(recovery, "queue", "work"), env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as worker:
        wait_for(marker.exists, "resumed completion never started")
        worker.send_signal(signal.SIGINT)
        worker.communicate(timeout=6)
    assert status(recovery, resuming) == "cancelled"
    receipt = recovery[0] / "state" / "artifacts" / f"run-{resuming}" / "completion.json"
    evidence = receipt.read_bytes()
    assert json.loads(evidence)["failure_reason"] == "cancelled"
    assert output(recovery, "queue", "work").stdout == "" and receipt.read_bytes() == evidence
    print("Shared failures published once, lost claims stopped providers, and cancelled checks retained evidence.")

    # Separate stores keep the earlier publication eligible even after a second run starts.
    prior = member("prior-owner")
    for issue, review, legacy in ((38, False, False), (39, True, False),
                                  (40, False, True), (41, True, True)):
        mode.write_text("review-outage" if review else "fail")
        earlier = enqueue(prior, issue, execution_policy=policy if review else model_policy)
        try:
            output(prior, "queue", "work", expected=1)
            assert status(prior, earlier) == "tracker_held"
        finally:
            disconnected.rename(remote)
        held_issue = remote_issue(issue)
        actor = held_issue["claim"]["by"]
        receipt_path = tracker / ".dit" / "factory" / f"{held_issue['id']}.json"
        original = json.loads(receipt_path.read_text())
        assert original["run_id"] == int(earlier)
        mode.write_text("normal")
        if legacy:
            del original["run_id"]
            receipt_path.write_text(json.dumps(original))
            run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-am", "Simulate a receipt without a run ID"], cwd=tracker)
            run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
            calls = provider_calls.read_text()
            event = obj(prior, "queue", "work")
            assert event["status"] == ("awaiting_approval" if review else "dit_claim_lost")
            assert remote_issue(issue)["status"] == ("review" if review else "in_progress")
            assert provider_calls.read_text() == calls
            continue

        run([real_dit, f"--me={actor}", "issue", "set", held_issue["id"], "status=todo"], cwd=tracker)
        run([real_dit, f"--me={actor}", "claim", held_issue["id"], "--release"], cwd=tracker)
        run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
        later = enqueue(recovery, issue)
        assert int(later) > int(earlier)
        # Reuse the actor deliberately. Normal queue registration generates a fresh one.
        with sqlite3.connect(recovery[0] / "state" / "factory.sqlite3") as db:
            db.execute("UPDATE queue_entries SET request = json_set(request, '$.shared.actor', ?) "
                       "WHERE run_id = ?", (actor, later))
        with paused_queue(recovery, later):
            current = remote_issue(issue)
            assert current["status"] == "in_progress" and current["claim"]["by"] == actor
            assert json.loads(receipt_path.read_text())["run_id"] == int(later)
            claimed = run(["git", "rev-parse", "HEAD"], cwd=tracker).stdout
            calls = provider_calls.read_text()
            assert obj(prior, "queue", "work")["status"] == "dit_claim_lost"
            assert output(prior, "queue", "work").stdout == ""
            assert provider_calls.read_text() == calls
            assert run(["git", "rev-parse", "refs/heads/main"], cwd=remote).stdout == claimed
        assert status(recovery, later) == "awaiting_approval"
    print("Earlier failures and reviews left a newer run's claim intact even when the actor matched.")


# Stop a direct provider and an isolated gate in a concurrent scheduled pass.
def recorded_groups(state):
    groups = set()
    for record in (state / "groups").glob("group-*"):
        try:
            fields = record.read_text().split()
        except FileNotFoundError:
            continue
        if fields:
            groups.add(int(fields[0]))
    return groups


def group_alive(group):
    try:
        os.killpg(group, 0)
        return True
    except PermissionError:
        return True  # macOS: the group has exited and its parent has not collected it yet
    except ProcessLookupError:
        return False


def stop_all():
    drill = member("emergency")
    second_project(drill)
    configure_queue(drill, shared_dit=None)
    isolate(drill)
    implementing = str(obj(drill, "run", "register", "--tracker", "dit-emergency", "--issue", "42")["id"])
    checking = enqueue(drill, 43, "second")
    direct_work = cli(drill, "run", "execute", implementing, "--workspace", "example", "--project", ".",
                      "--environment", "local", "--base", drill[1], "--policy", str(policy), "--task", str(task))
    intake_file = catalog(root / "drill.json")
    pass_args = ("queue", "work", "--scheduled", "--intake", str(intake_file))
    engine_mode.write_text("pause")
    (root / "started").unlink(missing_ok=True)
    (root / "pause-run").write_text(f"run-{implementing}")
    (root / "pause").touch()
    try:
        with subprocess.Popen(direct_work, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as provider, \
                subprocess.Popen(cli(drill, *pass_args), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as scheduled:
            try:
                container = containers / ("a" * 64)
                wait_for((root / "started").exists, "direct provider never started")
                wait_for(container.exists, "scheduled gate never started")
                state = drill[0] / "state"
                wait_for(lambda: len(recorded_groups(state)) >= 2, "missing provider or gate group")
                groups = recorded_groups(state)
                assert len(groups) >= 2 and all(map(group_alive, groups))
                start = time.monotonic()
                obj(drill, "stop", "--all", "--reason", "drill")
                response, errors = scheduled.communicate(timeout=10)
                assert scheduled.returncode == 0 and b"drill" in response, errors
                provider.communicate(timeout=10)
                while any(map(group_alive, groups)) and time.monotonic() - start < 10:
                    time.sleep(0.01)
                assert not any(map(group_alive, groups)), groups
                assert time.monotonic() - start < 10 and not container.exists()
                assert obj(drill, "queue", "work", "--scheduled", "--intake", "missing.json")["stop_reason"] == "drill"
                assert obj(drill, "run", "attempts", implementing)[-1]["status"] == "cancelled"
                for job in (implementing, checking):
                    assert status(drill, job) == "cancelled"
                    assert (drill[0] / "state" / "worktrees" / f"run-{job}").is_dir()
            finally:
                (root / "pause").unlink(missing_ok=True)
                engine_mode.write_text("normal")
    finally:
        (root / "pause-run").unlink(missing_ok=True)


def deferred():
    env["PATH"] = f"{spies}:{env['PATH']}"
    # Stop between writing the review comment and changing status. Retrying the
    # publication must neither duplicate the comment nor spend another attempt.
    deferred = member("deferred")
    configure_queue(deferred, shared_dit=None)
    review_id = enqueue(deferred, 44)
    stop_command = shlex.join(cli(deferred, "stop", "--all", "--reason", "wait"))
    script(spies / "dit", f"""
{shlex.quote(real_dit)} "$@"
case "$*" in
    *"issue comment "*"is ready for review"*) {stop_command} >/dev/null ;;
esac
""")
    try:
        output(deferred, "queue", "work")
        assert status(deferred, review_id) == "tracker_held"
        assert obj(deferred, "queue", "status")["stop_reason"] == "wait"
    finally:
        (spies / "dit").unlink()
    before = provider_calls.read_text()
    (deferred[0] / "state" / "stop-all").unlink()
    assert obj(deferred, "queue", "work")["resumed_review"]
    assert status(deferred, review_id) == "awaiting_approval" and provider_calls.read_text() == before
    history = run([real_dit, "issue", "show", "#44"], cwd=deferred[0] / "dit-deferred").stdout
    assert history.count(f"Factory run {review_id} is ready for review") == 1


def control():
    control = member("control")
    second_project(control)
    target = enqueue(control, 42)
    peer = enqueue(control, 43, "second")
    with paused_queue(control, target, jobs=2, expect_success=False):
        assert obj(control, "run", "cancel", target)["status"] == "cancelling"
        wait_for(lambda: status(control, target) == "cancelled", "external cancellation failed")
    assert status(control, peer) == "awaiting_approval"
    released = remote_issue(42)
    assert released["status"] == "todo" and not (released.get("claim") or {}).get("by")

    draining = enqueue(control, 44)
    pending = enqueue(control, 45)
    with paused_queue(control, draining):
        obj(control, "queue", "stop")
    assert status(control, draining) == "awaiting_approval"
    output(control, "queue", "work")
    assert status(control, pending) == "registered"
    obj(control, "queue", "start")
    with paused_queue(control, pending, expect_success=False):
        obj(control, "queue", "stop", "--now")
        wait_for(lambda: status(control, pending) == "cancelled", "immediate stop failed")
    assert remote_issue(45)["status"] == "todo"

    local = member("local-cancel")
    configure_queue(local, shared_dit=None)
    local_run = enqueue(local, 46)
    with paused_queue(local, local_run, expect_success=False):
        obj(local, "run", "cancel", local_run)
        wait_for(lambda: status(local, local_run) == "cancelled", "local cancellation failed")
    released = json.loads(run([real_dit, "ai", "page", "#46", "--format", "json", "--budget", "0"],
                              cwd=local[0] / "dit-local-cancel").stdout)["issue"]
    assert released["status"] == "todo" and not (released.get("claim") or {}).get("by")


def plain_limit():
    (root / "rejection").write_text('{"type":"error","status_code":429}\n')
    provider_wait("plain")


def plan_clock():
    env.pop("TZ", None)
    future = datetime.now() + timedelta(days=3)
    day = future.day
    suffix = "th" if 11 <= day <= 13 else {1: "st", 2: "nd", 3: "rd"}.get(day % 10, "th")
    message = f"You’ve hit your usage limit. Try again at {future:%b} {day}{suffix}, {future.year} 2:53 PM."
    (root / "rejection").write_text(json.dumps({"type": "error", "message": message}) + "\n")
    provider_wait("clock")


def claude_reset():
    notice = {"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": int(time.time()) + 18000}}
    failure = {"type": "result", "subtype": "success", "is_error": True, "api_error_status": 429}
    (root / "rejection").write_text(json.dumps(notice) + "\n" + json.dumps(failure) + "\n")
    provider_wait("claude")


def provider_wait(kind="plan"):
    group = member("waiting")
    configure_queue(group, decision_limits={"total": 10, "per_project": 10})
    jobs = [enqueue(group, issue) for issue in range(1, 6)]
    assert "provider_waits" not in obj(group, "queue", "status")
    mode = root / ("claude-limit" if kind == "claude" else "limit")
    mode.write_text("limited")
    output(group, "queue", "work")
    assert [status(group, job) for job in jobs] == ["gate_held"] + ["registered"] * 4
    assert obj(group, "queue", "decisions") == []
    wait, = obj(group, "queue", "status")["provider_waits"]
    if kind in ("clock", "claude"):
        assert wait["reported_reset"] > wait["since"]
        assert wait["next_check"] == min(wait["reported_reset"], wait["since"] + 21600)
    else:
        assert wait["reported_reset"] is None
        assert wait["next_check"] - wait["since"] == (60 if kind == "plain" else 300)
    assert wait["waiting_runs"] == 5 and wait["held_runs"] == [int(jobs[0])]
    assert "queue status" in obj(group, "run", "audit", jobs[0])["stop"]["next_step"]
    database = group[0] / "state" / "factory.sqlite3"

    def due():
        with sqlite3.connect(database) as db:
            db.execute("UPDATE provider_pauses SET until_time=unixepoch()-1")
            db.execute("UPDATE provider_waits SET next_check=unixepoch()-1")

    with sqlite3.connect(database) as db:
        assert db.execute("SELECT count(*) FROM queue_entries WHERE dispatched=0 AND hold_reason='rate_limited'").fetchone() == (4,)
        db.execute("UPDATE provider_pauses SET until_time=unixepoch()-1")
    calls = provider_calls.read_bytes()
    for _ in range(3):
        output(group, "queue", "work")
    assert provider_calls.read_bytes() == calls
    due()
    output(group, "queue", "work")
    later, = obj(group, "queue", "status")["provider_waits"]
    assert later["since"] == wait["since"] and later["checks_used"] == 1
    with sqlite3.connect(database) as db:
        attempts = 2 if kind == "claude" else 1
        assert db.execute("SELECT count(*) FROM attempts").fetchone() == (attempts,)
        seconds = 600 if kind in ("plan", "clock") else 120
        assert db.execute("SELECT seconds FROM provider_waits").fetchone() == (seconds,)
    due()
    mode.write_text("ok")
    output(group, "queue", "work")
    assert [status(group, job) for job in jobs] == ["awaiting_approval"] * 5
    assert len((root / "checks").read_text().splitlines()) == 2
    assert "provider_waits" not in obj(group, "queue", "status")
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT outcome FROM provider_wait_checks ORDER BY id").fetchall() == [("limited",), ("passed",)]
        assert db.execute("SELECT actor FROM history_entries WHERE action='limit-release'").fetchall() == [("factory",)]
        assert db.execute("SELECT count(*) FROM limit_waits").fetchone() == (0,)


def stopped_check():
    group = member("stopping")
    configure_queue(group, shared_dit=None)
    enqueue(group, 1)
    direct = str(obj(group, "run", "register", "--tracker", "dit-stopping", "--issue", "2")["id"])
    mode = root / "limit"
    mode.write_text("limited")
    output(group, "queue", "work")
    with sqlite3.connect(group[0] / "state" / "factory.sqlite3") as db:
        db.execute("UPDATE provider_pauses SET until_time=0")
        db.execute("UPDATE provider_waits SET next_check=0")
    mode.write_text("block")
    for number, command in enumerate([("queue", "stop"), ("stop", "--all", "--reason", "fixture")], 1):
        with subprocess.Popen(cli(group, "queue", "work"), env=env) as worker:
            checks = root / "checks"
            wait_for(lambda: checks.exists() and len(checks.read_text().splitlines()) == number,
                     "missing check", worker)
            # Force a due deadline to exercise the account lease across processes.
            with sqlite3.connect(group[0] / "state" / "factory.sqlite3") as db:
                db.execute("UPDATE provider_waits SET next_check=0")
            rejected = output(group, "run", "execute", direct, "--workspace", "example",
                              "--project", ".", "--environment", "local", "--base", group[1],
                              "--policy", str(policy), "--task", str(task), expected=1)
            assert "rate limited" in rejected.stderr, rejected.stderr
            assert "successful check" in rejected.stderr and "queue status" in rejected.stderr
            assert "deferred until" not in rejected.stderr
            assert status(group, direct) == "registered"
            output(group, *command)
            worker.wait(timeout=10)
            pid = int(checks.read_text().splitlines()[-1])
            wait_for(lambda: not group_alive(pid), "check survived stop")
        output(group, "queue", "work")
        assert len(checks.read_text().splitlines()) == number
        if number == 1:
            output(group, "queue", "start")


def limits():
    limits = member("limits")
    second_project(limits)
    waiting = [enqueue(limits, issue) for issue in range(47, 51)]
    output(limits, "queue", "work")
    assert [status(limits, job) for job in waiting] == ["awaiting_approval"] * 3 + ["registered"]
    overview = obj(limits, "queue", "status")
    assert overview["decisions"] == 3
    assert overview["decision_limit"]["total"] == 3
    assert overview["decision_limit"]["blocking_runs"] == list(map(int, waiting[:3]))
    decisions = obj(limits, "queue", "decisions")
    assert all(entry["estimated_review_minutes"] > 0 and entry["risk"] for entry in decisions)
    assert [entry["run"]["id"] for entry in decisions] == list(map(int, waiting[:3]))
    other = enqueue(limits, 51, "second")
    output(limits, "queue", "work")
    assert status(limits, other) == status(limits, waiting[3]) == "registered"
    obj(limits, "run", "approve", waiting[0], "--revision", decisions[0]["tested_revision"],
        "--operator", "owner", "--complete-issue")
    output(limits, "queue", "work")
    assert status(limits, waiting[3]) == "awaiting_approval" and status(limits, other) == "registered"
    urgent = enqueue(limits, 52)
    output(limits, "queue", "work")
    assert status(limits, urgent) == "registered"
    output(limits, "queue", "work", "--allow-p0", other, "--operator", "owner", expected=1)
    assert status(limits, other) == "registered"
    output(limits, "queue", "work", "--allow-p0", urgent, "--operator", "owner")
    assert status(limits, urgent) == "awaiting_approval" and status(limits, other) == "registered"
    with sqlite3.connect(limits[0] / "state" / "factory.sqlite3") as db:
        assert db.execute("SELECT override_operator, override_at IS NOT NULL FROM run_controls "
                          "WHERE run_id = ?", (urgent,)).fetchone() == ("owner", 1)
    configure_queue(limits, decision_limits={"total": 8, "per_project": 3})
    blocked = enqueue(limits, 53)
    output(limits, "queue", "work")
    assert status(limits, other) == "awaiting_approval" and status(limits, blocked) == "registered"
    assert int(other) not in obj(limits, "queue", "status")["decision_limit"]["blocking_runs"]


def publication():
    clean_path = env["PATH"]
    install_spies()
    # A held publication must finish even when further dispatch would be blocked.
    publish = member("publish")
    mode.write_text("review-outage")
    held_review = enqueue(publish, 54)
    try:
        output(publish, "queue", "work", expected=1)
        assert status(publish, held_review) == "tracker_held"
    finally:
        disconnected.rename(remote)
        mode.write_text("normal")
    question = enqueue(publish, 55)
    obj(publish, "queue", "wait", question, "question")
    configure_queue(publish, decision_limits={"total": 1})
    fresh = enqueue(publish, 56)
    before_retry = provider_calls.read_text()
    obj(publish, "stop", "--all", "--reason", "publication drill")
    assert obj(publish, "queue", "work")["stopped"]
    assert status(publish, held_review) == "tracker_held"
    # Simulate the owner clearing the stop in this disposable state directory.
    (publish[0] / "state" / "stop-all").unlink()
    output(publish, "queue", "work")
    assert status(publish, held_review) == "awaiting_approval"
    assert provider_calls.read_text() == before_retry and status(publish, fresh) == "registered"
    assert obj(publish, "queue", "status")["decisions"] == 2
    obj(publish, "queue", "resume", question)
    assert obj(publish, "queue", "status")["decisions"] == 1
    isolate(publish)
    empty_catalog = catalog(root / "limited.json")
    output(publish, "queue", "work", "--scheduled", "--intake", str(empty_catalog))
    assert status(publish, fresh) == status(publish, question) == "registered"
    # The scheduled pass sees both provider calls from the earlier manual pass.
    obj(publish, "queue", "pause", question)
    configure_queue(publish, decision_limits={"total": 8}, limits={"day": {"attempts": 2}})
    spied_path, env["PATH"] = env["PATH"], clean_path
    output(publish, "queue", "work", "--scheduled", "--intake", str(empty_catalog))
    env["PATH"] = spied_path
    assert status(publish, fresh) == "gate_held"
    assert obj(publish, "run", "attempts", fresh) == []
    assert "day" in obj(publish, "run", "audit", fresh)["limit_hold"]
    assert any(item["reason"] == "limit" for item in obj(publish, "queue", "decisions"))


def repair():
    # Repairing a reviewed task is allowed even with another decision outstanding.
    repairs = member("repairs")
    (root / "findings").touch()
    previous = enqueue(repairs, 57)
    try:
        shutil.copyfile(repairs[0] / "factory.json", repairs[0] / "operator config.json")
        run([str(factory), "--config", "operator config.json", "queue", "work"], cwd=repairs[0])
    finally:
        (root / "findings").unlink()
    assert status(repairs, previous) == "changes_required"
    unanswered = enqueue(repairs, 58)
    obj(repairs, "queue", "wait", unanswered, "exception")
    assert [item["reason"] for item in obj(repairs, "queue", "decisions")] == ["exception", "changes_required"]
    assert remote_issue(57)["status"] == "review"
    note = run([real_dit, "issue", "show", "#57"], cwd=tracker).stdout
    assert "blocking finding" in note and "is ready for review" not in note
    assert "--supersedes" in note and "--config 'operator config.json'" in note
    assert obj(repairs, "queue", "decisions")[1]["stop"] == obj(repairs, "run", "show", previous)["stop"]
    run([real_dit, "issue", "set", "#57", "status=todo"], cwd=tracker)
    run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
    replacement = str(obj(repairs, "run", "register", "--tracker", "dit-repairs", "--issue", "57",
                          "--supersedes", previous)["id"])
    obj(repairs, "queue", "enqueue", replacement, "--workspace", "example", "--project", ".",
        "--environment", "local", "--base", repairs[1], "--policy", str(policy), "--task", str(task))
    configure_queue(repairs, decision_limits={"total": 1})
    output(repairs, "queue", "work")
    assert status(repairs, replacement) == "awaiting_approval"


def completion_cancel():
    env["PATH"] = f"{spies}:{env['PATH']}"
    script(spies / "metaphor", f'touch {shlex.quote(str(marker))}\nexec sleep 20\n')
    # A completion gate runs after DIT has already released the claim for review.
    marker.unlink(missing_ok=True)
    completion = member("cancel-completion")
    checking = enqueue(completion, 59, execution_policy=done_policy)
    with subprocess.Popen(cli(completion, "queue", "work"), env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as worker:
        wait_for(marker.exists, "completion gate never started")
        obj(completion, "run", "cancel", checking)
        worker.communicate(timeout=10)
    assert status(completion, checking) == "cancelled"
    assert remote_issue(59)["status"] == "todo"


def checks():
    install_spies()
    # Baseline gates and provider compatibility checks share the same dispatch boundary.
    checks = member("checks")
    configure_queue(checks, decision_limits={"total": 20, "per_project": 20})
    mode.write_text("normal")
    profile = root / "checks.json"
    settings = json.loads(model_policy.read_text())
    settings["remediation"] = {"gate_attempts": 1}
    gate = settings["gates"][0]
    gate["baseline"] = "must_pass"
    profile.write_text(json.dumps(settings))
    before_calls = provider_calls.read_text()
    blocked = enqueue(checks, 60, execution_policy=profile)
    assert "baseline" in output(checks, "queue", "work", expected=1).stderr
    assert status(checks, blocked) == "gate_held"
    assert obj(checks, "run", "attempts", blocked) == []
    assert provider_calls.read_text() == before_calls
    assert obj(checks, "run", "audit", blocked)["baseline"][0]["outcome"] == "failed"

    gate["baseline"] = "observe"
    settings["gates"].append({"name": "Readable fixture", "baseline": "must_pass",
        "operation": {"kind": "native", "program": "test", "args": ["-r", "answer.txt"]}})
    settings["gates"].append({"name": "After implementation only",
        "operation": {"kind": "native", "program": "true", "args": []}})
    profile.write_text(json.dumps(settings))
    paid.write_text("")
    for tool in ("codex", "claude"):
        script(spies / tool, f'''mode=$(cat {shlex.quote(str(mode))})
case "$mode:{tool}:$1" in
    upgraded:codex:--version) echo "codex-cli 0.0.2"; exit 0;;
    signed-out:claude:auth) echo '{{"loggedIn":false}}'; exit 1;;
esac
case "$1" in
    --version|--help|login|auth) ;;
    *) echo {tool} >> {shlex.quote(str(paid))}
       cat > {shlex.quote(str(root / (tool + '-prompt')))}
       if test "$mode" = reject && test {tool} = claude; then
           echo 'unknown model private-detail' >&2
           exit 1
       fi;;
esac
exec {shlex.quote(str(bin_dir / tool))} "$@"
''')
    fixed = enqueue(checks, 61, execution_policy=profile)
    assert obj(checks, "queue", "work")["status"] == "awaiting_approval"
    assert paid.read_text().splitlines() == ["codex", "claude", "codex", "claude"]
    artifacts = checks[0] / "state" / "artifacts" / f"run-{fixed}"
    base_receipt = json.loads((artifacts / "baseline/gate-0.json").read_text())
    assert base_receipt["revision"] == checks[1] and base_receipt["outcome"] == "failed"
    assert base_receipt["policy"] == hashlib.sha256(profile.read_bytes()).hexdigest()
    assert json.loads((artifacts / "baseline/gate-1.json").read_text())["outcome"] == "passed"
    assert not (artifacts / "baseline/gate-2.json").exists()
    assert json.loads((artifacts / "round-1/gate-0.json").read_text())["outcome"] == "passed"
    assert "baseline" not in (artifacts / "handoff.json").read_text()
    for tool in ("codex", "claude"):
        prompt = (root / (tool + "-prompt")).read_text()
        assert "baseline" in prompt.lower() and "Check the fixture" in prompt and "failed" in prompt
    audit = obj(checks, "run", "audit", fixed)
    assert audit["baseline"][0]["fixed"] and audit["baseline"][0]["tested"] == audit["review"]["revision"]
    assert "failed (fixed)" in output(checks, "console", "show", fixed).stdout

    gate["baseline"] = "must_pass"
    gate["operation"] = {"kind": "native", "program": "sh", "args": ["-c",
        "echo dirty > answer.txt; touch leftover; exit 1"]}
    profile.write_text(json.dumps(settings))
    dirty = enqueue(checks, 62, execution_policy=profile)
    before_calls = provider_calls.read_text()
    output(checks, "queue", "work", expected=1)
    assert status(checks, dirty) == "gate_held" and provider_calls.read_text() == before_calls
    checkout = checks[0] / "state" / "worktrees" / f"run-{dirty}"
    assert run(["git", "status", "--porcelain"], cwd=checkout).stdout == ""
    assert (checkout / "answer.txt").read_text() == "original\n"
    assert (checks[0] / "source/answer.txt").read_text() == "original\n"
    print("Baseline holds preceded all provider calls and the audit distinguished fixed tests.")

    settings = json.loads(model_policy.read_text())
    current = settings["providers"]["current"]

    def check_calls(issue, extra):
        profile.write_text(json.dumps(settings))
        paid.write_text("")
        enqueue(checks, issue, execution_policy=profile)
        assert obj(checks, "queue", "work")["status"] == "awaiting_approval"
        assert paid.read_text().splitlines() == extra + ["codex", "claude"]

    mode.write_text("signed-out")
    paid.write_text("")
    signed_out = enqueue(checks, 63, execution_policy=model_policy)
    error = output(checks, "queue", "work", expected=1).stderr
    assert "sign-in" in error and paid.read_text() == ""
    assert obj(checks, "run", "attempts", signed_out) == []
    mode.write_text("normal")
    check_calls(63, [])
    current["implement"]["effort"] = "low"
    check_calls(64, ["codex"])
    mode.write_text("upgraded")
    current["implement"]["accepted_tool_version"] = "0.0.2"
    check_calls(65, ["codex"])
    replacement = root / "replacement"
    replacement.mkdir()
    shutil.copy2(spies / "claude", replacement / "claude")
    env["PATH"] = f"{replacement}:{env['PATH']}"
    check_calls(66, ["claude"])
    with sqlite3.connect(checks[0] / "state" / "factory.sqlite3") as db:
        db.execute("UPDATE provider_checks SET checked_at = 0")
    check_calls(67, ["codex", "claude"])
    current["implement"]["accepted_tool_version"] = "0.0.1"
    current["implement"]["model"] = "new-model"
    current["review"]["model"] = "new-reviewer"
    profile.write_text(json.dumps(settings))
    mode.write_text("reject")
    paid.write_text("")
    enqueue(checks, 68, execution_policy=profile)
    error = output(checks, "queue", "work", expected=1).stderr
    assert "unknown model" in error and "private-detail" not in error
    assert paid.read_text().splitlines() == ["codex", "claude"]
    with sqlite3.connect(checks[0] / "state" / "factory.sqlite3") as db:
        assert db.execute("SELECT COUNT(*) FROM provider_checks").fetchone() == (2,)
    mode.write_text("normal")
    check_calls(68, ["codex", "claude"])
    print("Compatibility checks expired, followed each executable and model profile, and skipped failed pairs.")


def secrets():
    provider_calls.touch()
    # A normal source change must stop before any repair evidence or reviewer request.
    remote_issue(31)
    guarded_issue = int(re.search(r"#(\d+)", run([real_dit, "issue", "new", "Check credential handling"], cwd=tracker).stdout)[1])
    run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
    guarded = member("secret-check")
    isolate(guarded)
    sample = "gh" + "p_" + "A7" * 18
    original_provider = installed_codex.read_text()
    guard_policy = root / "guard-policy.json"
    guard_policy.write_text(json.dumps({
        **json.loads(policy.read_text()), "write_paths": ["answer.txt", "main.rs"],
        "remediation": {"gate_attempts": 1},
    }))
    try:
        installed_codex.write_text(original_provider + f"printf '%s\\n' '// example' '// {sample}' > main.rs\n")
        guard_id = enqueue(guarded, guarded_issue, execution_policy=guard_policy)
        before = provider_calls.read_text()
        blocked = output(guarded, "queue", "work", expected=1)
    finally:
        installed_codex.write_text(original_provider)
    assert "main.rs:2" in blocked.stderr and "fingerprint" in blocked.stderr
    assert "claude" not in provider_calls.read_text()[len(before):]
    assert len(obj(guarded, "run", "attempts", guard_id)) == 1
    assert status(guarded, guard_id) == "gate_held"
    assert remote_issue(guarded_issue)["status"] == "todo"
    assert sample not in blocked.stdout + blocked.stderr + (root / "dit-debug").read_text()
    protected_state = guarded[0] / "state"
    for path in [*protected_state.glob("factory.sqlite3*"), *(protected_state / "artifacts").rglob("*")]:
        if path.is_file():
            assert sample.encode() not in path.read_bytes()
    print("The secret check held a source change before review and kept it out of evidence and DIT.")

    # The provider response is checked before either SQLite or the JSON review artifact.
    reviewer_script = bin_dir / "claude"
    original_reviewer = reviewer_script.read_text()
    try:
        reviewer_script.write_text(original_reviewer.replace("fixture review", sample))
        response_id = enqueue(guarded, guarded_issue)
        refused_review = output(guarded, "queue", "work", expected=1)
    finally:
        reviewer_script.write_text(original_reviewer)
    assert "review-details.json" in refused_review.stderr and "fingerprint" in refused_review.stderr
    assert sample not in refused_review.stderr + refused_review.stdout + (root / "dit-debug").read_text()
    assert status(guarded, response_id) == "gate_held"
    assert not (protected_state / "artifacts" / f"run-{response_id}" / "review-details.json").exists()
    assert sample.encode() not in (protected_state / "factory.sqlite3").read_bytes()
    assert remote_issue(guarded_issue)["status"] == "todo"

    # Only the reviewed fixture gets through on a fresh run with the same local key.
    finding_line = next(line for line in blocked.stderr.splitlines() if "main.rs:2" in line)
    fingerprint = json.loads(finding_line)["error"].split()[-1]
    guard_policy.write_text(json.dumps({
        **json.loads(guard_policy.read_text()),
        "secret_exceptions": [{"fingerprint": fingerprint, "reason": "Published test value", "expires": "2099-01-01"}],
    }))
    try:
        installed_codex.write_text(original_provider + f"printf '%s\\n' '// example' '// {sample}' > main.rs\n")
        allowed_id = enqueue(guarded, guarded_issue, execution_policy=guard_policy)
        output(guarded, "queue", "work")
    finally:
        installed_codex.write_text(original_provider)
    assert status(guarded, allowed_id) == "awaiting_approval"
    assert remote_issue(guarded_issue)["status"] == "review"
    print("Review text was checked before storage and the documented fixture passed in a fresh run.")


def retention():
    remote_issue(30)
    retention_issue = int(re.search(r"#(\d+)", run([real_dit, "issue", "new", "Retention fixture"], cwd=tracker).stdout)[1])
    run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
    retention = member("retention")
    isolate(retention)
    retention_path, _ = retention
    retention_config = retention_path / "factory.json"
    retention_settings = json.loads(retention_config.read_text())
    retention_settings["retention_days"] = 0
    retention_config.write_text(json.dumps(retention_settings))
    retention_policy = root / "retention-policy.json"
    retention_policy.write_text(json.dumps({**json.loads(policy.read_text()),
        "integration": {"mode": "local_branch", "target": "main", "branch_prefix": "factory/retention-"}}))
    retained_id = enqueue(retention, retention_issue, execution_policy=retention_policy)
    retained_checkout = retention_path / "state" / "worktrees" / f"run-{retained_id}"

    def clean_checkout(member, *args):
        report = obj(member, "clean", *args)
        return next(item for item in report["paths"] if Path(item["path"]) == retained_checkout)

    with paused_queue(retention, retained_id):
        held = clean_checkout(retention, "--apply")
        assert held["action"] == "keep" and "lease" in held["reason"], held
        assert retained_checkout.is_dir()
    retained_revision = obj(retention, "run", "audit", retained_id)["review"]["revision"]
    obj(retention, "run", "approve", retained_id, "--revision", retained_revision,
        "--operator", "fixture-owner", "--complete-issue")
    assert clean_checkout(retention, "--apply")["action"] == "keep"
    obj(retention, "run", "integrate", retained_id, "--policy", str(retention_policy))
    retained_audit = obj(retention, "run", "audit", retained_id)
    assert clean_checkout(retention)["action"] == "remove" and retained_checkout.is_dir()
    assert clean_checkout(retention, "--apply")["action"] == "removed"
    assert not retained_checkout.exists()
    assert obj(retention, "run", "audit", retained_id) == retained_audit
    print("Retention kept an active queue checkout, then removed it after approval and integration while preserving its audit.")


def progress():
    env["PATH"] = f"{spies}:{env['PATH']}"
    # Synthetic streams exercise the host path boundary, event cap and mixed-provider totals.
    remote_issue(41)
    observed_issue = int(re.search(r"#(\d+)", run([real_dit, "issue", "new", "Follow a bounded provider stream"], cwd=tracker).stdout)[1])
    run(["git", "push", str(remote), "HEAD:refs/heads/main"], cwd=tracker)
    observer = member("observer")
    observed = enqueue(observer, observed_issue)
    for tool in ("codex", "claude"):
        probe = f'''case "$1" in
    --version|--help|login|auth) exec {shlex.quote(str(bin_dir / tool))} "$@";;
esac
cat >/dev/null
'''
        if tool == "codex":
            stream = r'''echo '{"type":"thread.started","thread_id":"private-canary","model":"sk-private-canary"}'
printf 'changed\n' > answer.txt
echo '{"type":"item.started","item":{"type":"command_execution","command":"cat private-canary"}}'
echo '{"type":"item.completed","item":{"type":"file_change","changes":[{"path":"/home/someone/notes.txt"}]}}'
echo '{"type":"item.completed","item":{"type":"file_change","changes":[{"path":"../outside-canary"}]}}'
echo '{"type":"item.completed","item":{"type":"file_change","changes":[{"path":"sk-private-canary"}]}}'
printf '{"type":"item.started","item":{"type":"file_change","changes":[{"path":"%s/answer.txt"}]}}\n' "$PWD"
echo '{"type":"item.updated","item":{"type":"file_change","changes":[{"path":"answer.txt"}]}}'
i=0
while test "$i" -lt 400; do
    echo '{"type":"item.started","item":{"type":"reasoning","text":"private-canary"}}'
    echo '{"type":"item.started","item":{"type":"command_execution","command":"private-canary"}}'
    i=$((i+1))
done
echo '{"type":"item.completed","item":{"type":"agent_message","text":"private-canary"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":11,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":4,"unknown":"private-canary"}}'
'''
        else:
            stream = r'''echo '{"type":"system","subtype":"init","session_id":"private-canary","model":"/home/someone/notes.txt"}'
echo '{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"private-canary"}]}}'
echo '{"type":"result","usage":{"input_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":7,"output_tokens":2},"total_cost_usd":0.0125,"subtype":"success","is_error":false,"structured_output":{"summary":"Reviewed","findings":[{"severity":"nit","category":"style","file":"answer.txt","line":1,"summary":"Note","failure_scenario":"Example","suggested_fix":"Check wording"}]}}'
'''
        script(spies / tool, probe + stream)
    assert obj(observer, "queue", "work")["status"] == "awaiting_approval"
    followed = output(observer, "console", "follow", observed).stdout
    lines = [line for line in followed.splitlines() if "  attempt " in line]
    assert followed.count("editing  answer.txt") == 1 and "running_command" in followed
    assert "gate_started  Check the fixture" in followed and "gate_finished  Check the fixture" in followed
    assert "review_finding" in followed and "Usage  codex" in followed and "Usage  claude" in followed
    assert "approval_requested" in followed and "claude" in followed and "thinking" in followed
    assert "canary" not in followed and str(root) not in followed
    assert 64 < len(lines) <= 270 and "provider_completed" in "\n".join(lines[-10:])
    cursor = lines[63].split()[0]
    continued = output(observer, "console", "follow", observed, "--after", cursor).stdout
    assert [line for line in continued.splitlines() if "  attempt " in line] == lines[64:]
    stored = (observer[0] / "state" / "factory.sqlite3").read_bytes()
    assert b"canary" not in stored
    assert "notes.txt" not in followed and b"notes.txt" not in stored
    audit = obj(observer, "run", "audit", observed)
    assert audit["token_usage"]["input_tokens"] == 26
    assert audit["token_usage"]["cached_input_tokens"] == 3
    assert audit["token_usage"]["reasoning_tokens"] is None and audit["remaining_quota"] is None
    assert audit["cost"] == {"amount": 0.0125, "currency": "USD", "source": "estimated"}
    assert audit["attempts"][0]["usage"]["source"] == "reported"
    assert audit["attempts"][0]["usage"]["cached_input_tokens"] == 0
    assert audit["attempts"][1]["usage"]["cached_input_tokens"] == 3
    assert audit["attempts"][1]["usage"]["reasoning_tokens"] is None
    totals = obj(observer, "console", "usage")
    for dimension in ("run", "issue", "project", "week"):
        assert len(totals[dimension]) == 1 and totals[dimension][0]["token_usage"]["output_tokens"] == 6
        assert totals[dimension][0]["token_usage"]["input_tokens"] == 26
    assert {entry["key"] for entry in totals["provider"]} == {"codex", "claude"}
    print("Bounded progress replayed from a cursor and usage retained unknown counters.")


# Each value is the last issue in the initial tracker snapshot. The draft
# scenario adds issue 31 itself, after the author has cloned the tracker.
SCENARIOS = {
    recovery: 41, checks: 68, limits: 59, isolation: 5, watch: 30, intake: 30,
    pause: 30, draft: 30, control: 59, secrets: 41, contention: 5, expiry: 5,
    slots: 30, renewal: 30, publication: 59, repair: 59, retention: 30,
    outage: 30, writer: 30, stop_all: 59, deferred: 59, completion_cancel: 59,
    progress: 41, capacity: 11, provider_wait: 5, stopped_check: 5,
    plain_limit: 5, plan_clock: 5, claude_reset: 5,
}


def run_scenario(name, seed):
    started = time.monotonic()
    command = [sys.executable, "-u", __file__, str(factory), "--scenario", name, "--seed", str(seed)]
    try:
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, errors="backslashreplace")
    except OSError as error:
        result = subprocess.CompletedProcess(command, 1, stdout=str(error))
    return time.monotonic() - started, result


def run_suite(selected, jobs):
    started = time.monotonic()
    seed_trackers({SCENARIOS[case] for case in selected.values()})
    print(f"Tracker setup: {time.monotonic() - started:.2f}s", flush=True)
    failed = False

    def report(name, outcome):
        nonlocal failed
        elapsed, result = outcome
        if result.returncode:
            failed = True
        label = "FAIL" if result.returncode else "PASS"
        print(f"{label} {name} ({elapsed:.2f}s)\n{result.stdout}", flush=True)

    # Keep the capacity measurements free of other scenarios' CPU and disk load.
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        pending = {
            pool.submit(run_scenario, name, root / str(SCENARIOS[case])): name
            for name, case in selected.items() if case != capacity
        }
        for job in as_completed(pending):
            report(pending[job], job.result())
    if "capacity" in selected:
        report("capacity", run_scenario("capacity", root / str(SCENARIOS[capacity])))
    print(f"Shared queue total: {time.monotonic() - started:.2f}s")
    return int(failed)


if __name__ == "__main__":
    cases = {case.__name__.replace("_", "-"): case for case in SCENARIOS}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("factory", type=Path)
    parser.add_argument("--scenario", choices=cases, help="run only this scenario")
    parser.add_argument("--jobs", type=int, default=min(os.cpu_count() or 1, 4),
                        help="maximum concurrent scenarios (default: CPU count, capped at four)")
    parser.add_argument("--seed", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    factory = args.factory.resolve()
    real_dit = shutil.which("dit")
    assert real_dit

    with tempfile.TemporaryDirectory(prefix="factory-shared-queue-") as directory:
        root = Path(directory).resolve()
        tracker = root / "tracker"
        tracker.mkdir()
        bin_dir = root / "bin"
        bin_dir.mkdir()
        env = os.environ.copy()
        for key in ("OPENAI_API_KEY", "CODEX_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN",
                    "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "DIT_WORKSPACE"):
            env.pop(key, None)
        for key in ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
                    "XDG_STATE_HOME", "TMPDIR", "CODEX_HOME", "CLAUDE_CONFIG_DIR"):
            folder = root / key
            folder.mkdir()
            env[key] = str(folder)
        (root / "HOME" / ".gitconfig").write_text(
            "[user]\n    name = Fixture\n    email = fixture@example.invalid\n[init]\n    defaultBranch = main\n"
        )
        if args.seed is None:
            selected = {args.scenario: cases[args.scenario]} if args.scenario else cases
            sys.exit(run_suite(selected, args.jobs))

        remote = root / "shared.git"
        disconnected = root / "disconnected.git"
        shutil.copytree(args.seed, remote)
        run(["git", "init", "--initial-branch=main"], cwd=tracker)
        for key in ("CODEX_HOME", "CLAUDE_CONFIG_DIR"):
            (root / key / "fixture-login").write_text(key)
        env["PATH"] = f"{bin_dir}:{env['PATH']}"
        probe_mode = root / "probe-mode"
        provider_calls = root / "provider-calls"
        gate_log = root / "gates"
        installed_codex = root / "installed tools" / "codex"
        runtime = root / "fake-container-runtime"
        containers = root / "containers"
        engine_mode = root / "engine-mode"
        spies = root / "queue-spies"
        spies.mkdir()
        paid = root / "paid"
        mode = root / "queue-mode"
        marker = root / "probe-started"
        policy = root / "policy.json"
        task = root / "task.md"
        model_policy = root / "model-policy.json"
        done_policy = root / "resume-policy.json"
        install_tools()
        write_policies()
        cases[args.scenario]()
