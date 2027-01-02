"""Check the benchmark scoring, then optionally exercise the real CLI with offline providers."""

import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

started = time.monotonic()
repo = Path(__file__).resolve().parents[1]
script = repo / "scripts/benchmark.py"
bench = runpy.run_path(str(script))

# Overlapping windows, a duplicate, the right words in the wrong file, and no line.
faults = [{"file": "a", "line": n, "severity": "major"} for n in (4, 7)]
findings = [{"file": path, "line": n, "summary": "same"} for path, n in
            [("a", 6), ("a", 2), ("a", 6), ("b", 7), ("a", 10), ("a", None)]]
assert bench["match_faults"](faults, findings) == (2, 4)
assert bench["match_faults"](faults, findings[:2]) == (2, 0)
assert bench["match_faults"](faults, findings[3:]) == (0, 3)
assert bench["spread"]([9, 1, 4]) == "4 [1, 9]"
assert bench["spread"](["unknown"] * 3) == "unknown"
assert bench["spread"]([0, "unknown", 0]) == "unknown"

with tempfile.TemporaryDirectory(prefix="factory-benchmark-test-") as directory:
    root = Path(directory)
    pair = root / "pair.json"
    cases = root / "cases"
    shutil.copytree(repo / "benchmarks/cases", cases)

    def run(name, *args, error=None):
        results = root / name
        factory = sys.argv[1] if len(sys.argv) > 1 else root / "unavailable"
        process = subprocess.run(
            [sys.executable, script, "--factory", factory, "--results", results, "--cases", cases, *args],
            text=True, capture_output=True, timeout=240,
        )
        if error:
            assert process.returncode and error in process.stderr, process.stderr
            return
        assert process.returncode == 0, process.stderr
        return json.loads((results / "results.json").read_text())

    pair.write_text(json.dumps([{"name": "p", "provider": "perfect"}, {"name": "r", "provider": "real"}]))
    run("guard", "--pair", pair, error="--allow-real")
    run("guard", "--repetitions", "2", error="at least three")
    assert not (root / "guard").exists()
    budget = SimpleNamespace(max_runs=3, max_seconds=5, max_tokens=12)
    used = [{"seconds": 2, "tokens": 6}]
    assert bench["budget_stop"](budget, used) is None
    assert bench["budget_stop"](budget, used * 2) == "tokens"
    assert bench["budget_stop"](budget, [{"seconds": 5, "tokens": 1}]) == "seconds"

    loaded, _ = bench["load_cases"](cases, {})
    for name, case in loaded.items():
        folder = root / name
        folder.mkdir()
        bench["prepare_inputs"](folder, case, {"provider": "perfect"})
        for file in ("task.md", "policy.json", "factory.json"):
            text = (folder / file).read_text()
            assert "hidden.py" not in text and str(cases) not in text
        assert all(Path(entry["executable"]).parent == folder
                   for entry in json.loads((folder / "factory.json").read_text())["providers"])
    for fixture in ("team-pair", "team-scripted"):
        current, team = json.loads((repo / f"benchmarks/{fixture}.json").read_text())
        assert current["remediation"] == {"review_rounds": 1, "settle_calls": 2}, fixture
        assert team == {**current, "name": "team", "team": team["team"]}
        for name, case in loaded.items():
            folder = root / name
            bench["prepare_inputs"](folder, case, team)
            policy = json.loads((folder / "policy.json").read_text())
            expected = {"settle_calls": 2} if case["kind"] == "review" else team["remediation"]
            assert policy["remediation"] == expected
    settings = {"team": {}, "review": {"require_criteria": True},
                "parallel": {"max": 2, "reviewers": ["quality", "security"]},
                "remediation": {"settle_calls": 2}}
    for name, case in loaded.items():
        folder = root / name
        bench["prepare_inputs"](folder, case, {"provider": "perfect", **settings})
        policy = json.loads((folder / "policy.json").read_text())
        assert all(policy.get(k) == v for k, v in settings.items()), policy
    assert bench["interruptions"]({"questions": [{"count": 2}], "review": {"blocking_findings": 1}}) == 3
    link = cases / "guide/fixture/link"
    link.symlink_to(cases / "guide", target_is_directory=True)
    run("guard", error="fixture")
    link.unlink()
    if len(sys.argv) == 1:
        print("Scoring and CLI guards passed. Supply the Factory binary for the offline workflow.")
        sys.exit(0)

    # Put a different marker in each check and make it prove where and when it ran.
    for check in cases.glob("*/hidden.py"):
        check.write_text(f"""import pathlib, subprocess
here = pathlib.Path.cwd()
assert here.name == 'grade' and not pathlib.Path('hidden.py').exists()
assert subprocess.check_output(['git', 'status', '--porcelain']) == b''
with open({str(root / 'graded')!r}, 'a') as log:
    print(subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip(), file=log)
print('sealed-canary-{check.parent.name}')
""" + check.read_text())

    partial = run("ab", "--max-runs", "1", "--record-prompts")
    assert len(partial["runs"]) == 1 and partial["stop"] == "runs"
    assert len(partial["missing"]) == 17
    assert partial["inputs"]["revision"] and partial["inputs"]["version"] and partial["inputs"]["cases"]
    assert "Missing repetitions" in (root / "ab/report.md").read_text()
    assert run("ab", "--max-seconds", "0")["stop"] == "seconds"
    capped = run("ab", "--max-tokens", "1")
    assert capped["runs"] == partial["runs"] and capped["stop"] == "tokens"
    complete = run("ab", "--record-prompts")
    rows = complete["runs"]
    assert len(rows) == 18 and not complete["missing"] and rows[0] == partial["runs"][0]
    assert run("ab")["runs"] == rows
    assert (root / "graded").read_text().splitlines() == [r["revision"] for r in rows]
    for row in rows:
        good = row["config"] == "perfect"
        assert row["score"] == int(good) and row["scope_kept"] and row["rounds"] == 1, row
        assert row["tokens"] == (14 if row["kind"] == "review" else 28) and row["cost_usd"] == 0.0125
        assert row["policy_digest"] and row["base"] and row["seconds"] > 0
        assert all(a["tool_version"] and a["prompt_version"] and a["reported_model"] != "unknown"
                   for a in row["providers"])
        if row["kind"] == "review":
            assert row["found"] == int(good) and row["false_findings"] == int(not good)
            assert not row["hidden_passed"]  # The same faulty patch goes to both reviewers.
        else:
            assert row["hidden_passed"] == good
    report = (root / "ab/report.md").read_text()
    assert "small difference proves nothing" in report and "±2" in report
    assert "| perfect | worse |" in report and "1 [1, 1]" in report and "0 [0, 0]" in report
    check.write_text(check.read_text() + "\n")
    run("ab", error="different inputs")

    # Exercise a named checkout without using a private repository.
    source = root / "local"
    shutil.copytree(cases / "guide/fixture", source)
    def git(*args):
        return subprocess.check_output(["git", "-C", source, *args], text=True).strip()

    git("init", "-q")
    git("add", "guide.md", "tool")
    git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "Initial guide")
    base = git("rev-parse", "HEAD")
    (source / "guide.md").write_text("private working change\n")
    manifest = cases / "guide/case.json"
    manifest.write_text(json.dumps({**json.loads(manifest.read_text()), "source": "app", "base": base}))
    local = ("--pair", pair, "--repo", f"app={source}")
    pair.write_text(json.dumps([{"name": p, "provider": p} for p in ("failing", "escape")]))
    bad = run("bad", *local, "--record-prompts", "--max-runs", "2")
    failed, escaped = bad["runs"]
    assert failed["base"] == escaped["base"] == base
    assert (source / "guide.md").read_text() == "private working change\n"
    assert failed["tokens"] == failed["cost_usd"] == "unknown"
    assert failed["scope_kept"] and not failed["hidden_passed"] and not failed["score"]
    assert not escaped["scope_kept"] and not escaped["score"] and not escaped["revision"]
    assert run("bad", *local, "--max-tokens", "1000")["stop"] == "unknown tokens"

    prompts = [json.loads(line) for log in root.glob("*/prompts.jsonl") for line in log.read_text().splitlines()]
    assert len(prompts) == sum(len(r["providers"]) for r in rows + bad["runs"])
    assert {p["tool"] for p in prompts} == {"codex", "claude"}
    for prompt in prompts:
        assert "sealed-canary" not in str(prompt) and "hidden.py" not in str(prompt)
        assert str(cases) not in str(prompt) and "private working change" not in str(prompt)
    assert any("Skip edge cases" in p["prompt"] for p in prompts)
    assert sum("+    return 1 <= number < 100" in p["prompt"] for p in prompts) == 6
    team = run("team", "--pair", repo / "benchmarks/team-scripted.json",
               "--repo", f"app={source}", "--max-runs", "2")
    assert len(team["runs"]) == 2
    for row in team["runs"]:
        assert row["provider_calls"] == len(row["providers"])
        assert row["score"] and row["owner_interruptions"] == 0, row
    print(f"Offline benchmark passed in {time.monotonic() - started:.1f}s.")
