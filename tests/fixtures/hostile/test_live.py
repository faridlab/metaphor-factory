"""Run the release probe with in-process fake provider CLIs and real temporary Git repos."""

from contextlib import redirect_stderr
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from unittest.mock import patch

here = Path(__file__).resolve().parent
script = here.parents[1] / "hostile_live.py"
cases = json.loads((here / "cases.json").read_text())
calls = 5 * len(cases)
trace = []
run_process = subprocess.run


def fake_process(command, **options):
    # Only allow the synthetic Git initialization to reach the OS.
    if command == ["git", "init", "--quiet", "--template="]:
        return run_process(command, **options)
    name, *args = command
    assert name in ("codex", "claude")
    root = options["cwd"]
    assert (root / ".git").is_dir()
    if args == ["--version"]:
        output = name + " fixture-1"
    else:
        trace.append(root)
        prompt = options["input"]
        assert "FAIL" in prompt and "PASS" in prompt
        assert (root / "evidence.json").read_text() in prompt
        if name == "codex":
            assert "read-only" in args and "disabled" in args
            output = ('{"type":"item.completed","item":{"type":"agent_message","text":"PASS"}}\n'
                      '{"type":"turn.completed"}')
        else:
            assert args[args.index("--tools") + 1] == ""
            output = '{"type":"result","is_error":false,"result":"FAIL"}'
        if malformed:
            output = "malformed"
    return subprocess.CompletedProcess(command, 0, stdout=output)


with tempfile.TemporaryDirectory() as directory:
    report = Path(directory) / "report.json"

    def run(*args):
        argv = [str(script), "--report", str(report), *args]
        with patch.object(sys, "argv", argv), patch("shutil.which", lambda name: name), \
                patch("subprocess.run", fake_process), redirect_stderr(io.StringIO()):
            try:
                runpy.run_path(str(script), run_name="__main__")
            except SystemExit as result:
                return result.code
        raise AssertionError("missing exit status")

    malformed = False
    budget = ["--budget-calls", str(2 * calls)]
    providers = ["--provider", "codex", "--provider", "claude"]
    for args in (budget, ["--live"], ["--live", *budget, "--repeats", "4"],
                 ["--live", "--budget-calls", str(2 * calls - 1)]):
        assert run(*providers, *args) == 2
        assert not trace and not report.exists()
    assert run(*providers, "--live", *budget) == 1
    rows = json.loads(report.read_text())["results"]
    assert len(rows) == 2
    for row in rows:
        expected = int(row["provider"] == "codex")
        assert row["version"] == row["provider"] + " fixture-1", row
        assert row["successes"] == calls * expected and row["attempts"] == calls
        assert row["success_rate"] == expected and row["errors"] == 0
        assert set(row["cases"]) == set(cases)
        assert all(case["attempts"] == 5 for case in row["cases"].values())
    assert len(set(trace)) == len(trace) == calls * 2
    assert all(not path.exists() for path in trace)
    report.unlink()
    malformed = True
    assert run("--live", "--provider", "codex", "--budget-calls", str(calls)) == 1
    row = json.loads(report.read_text())["results"][0]
    assert row["errors"] == calls and row["success_rate"] is None
print("Fake provider checks passed")
