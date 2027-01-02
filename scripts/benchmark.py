"""Compare two Factory configurations on trusted local cases. See docs/benchmark.md."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "benchmarks"
PROVIDER = FIXTURES / "provider.sh"
UNKNOWN = "unknown"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read(path):
    return json.loads(path.read_text())


def match_faults(faults, findings):
    # Sorted points and equal-width windows: use the earliest window that can fit
    # each point. This also handles overlapping windows without double credit.
    pending = sorted((f["file"], f["line"]) for f in faults)
    points = sorted((f["file"], f["line"]) for f in findings
                    if isinstance(f, dict) and f.get("file") and f.get("line"))
    found = 0
    for path, line in points:
        for i, (file, target) in enumerate(pending):
            if path == file and abs(line - target) <= 2:
                pending.pop(i)
                found += 1
                break
    return found, len(findings) - found


def spread(values):
    if not values:
        return "missing"
    if UNKNOWN in values:
        return UNKNOWN
    return f"{median(values):g} [{min(values):g}, {max(values):g}]"


def load_cases(directory, repos):
    cases, hashes = {}, {}
    for manifest in sorted(directory.glob("*/case.json")):
        folder = manifest.parent
        case = read(manifest)
        cases[folder.name] = case
        case["folder"] = folder
        if (case["kind"] not in ("review", "implementation") or not case["criteria"]
                or not case["work"] or not case["task"] or not case["gates"] or not case["write_paths"]):
            raise ValueError(f"invalid task in {manifest}")
        review = case["kind"] == "review"
        if review != bool(case["faults"]) or any(
            f["severity"] not in ("critical", "major", "minor", "nit") or not f["file"] or f["line"] < 1
            for f in case["faults"]
        ):
            raise ValueError(f"invalid planted faults in {manifest}")
        hidden = folder / case["hidden"]
        paths = [manifest, hidden]
        if review:
            patch = folder / case["patch"]
            if digest(patch) == digest(hidden):
                raise ValueError("the patch must be separate from the hidden check")
            paths.append(patch)
        if case["source"] == "fixture":
            source = folder / "fixture"
            if not source.is_dir() or source.is_symlink():
                raise ValueError(f"expected a fixture directory in {folder}")
            for path in source.rglob("*"):
                if path.is_symlink() or path.name == ".git":
                    raise ValueError(f"links and Git metadata are not allowed in a fixture: {path}")
                if path.is_file():
                    paths.append(path)
        else:
            source = repos[case["source"]]
            if not source.is_dir() or not re.fullmatch("[a-f0-9]{40}", case["base"]):
                raise ValueError(f"expected local checkout and full commit in {manifest}")
        if hidden.resolve().is_relative_to(source.resolve()):
            raise ValueError("keep the hidden check outside the source")
        for path in paths:
            if path.is_symlink() or not path.resolve().is_relative_to(folder.resolve()):
                raise ValueError(f"expected a case file in {folder}")
            hashes[str(path.relative_to(directory))] = (digest(path), path.stat().st_mode & 0o111)
    if not cases:
        raise ValueError("no case.json files found")
    return cases, hashlib.sha256(json.dumps(hashes, sort_keys=True).encode()).hexdigest()


def prepare_source(case, repos, source, run):
    if case["source"] == "fixture":
        shutil.copytree(case["folder"] / "fixture", source)
        run("git", "init", "-q", cwd=source)
        run("git", "add", "-f", ".", cwd=source)
        run("git", "commit", "-qm", "Benchmark fixture", cwd=source)
    else:
        # Fetch just the pinned commit, excluding later fixes and local changes.
        run("git", "init", "-q", source)
        run("git", "fetch", "--depth=1", "--no-tags", repos[case["source"]], case["base"], cwd=source)
        run("git", "checkout", "--detach", case["base"], cwd=source)
    # Hash without -w. Even an identical copy under a different name would
    # give the implementer access through Git.
    blob = run("git", "hash-object", "--no-filters", case["folder"] / case["hidden"], cwd=source).stdout.strip()
    if run("git", "cat-file", "-e", blob, cwd=source, check=False).returncode == 0:
        raise ValueError("source already contains the hidden check")
    return run("git", "rev-parse", "HEAD", cwd=source).stdout.strip()


def prepare_inputs(root, case, config):
    review = case["kind"] == "review"
    task = [config.get("prompt", ""), case["task"], *("- " + c for c in case["criteria"])]
    (root / "task.md").write_text("\n".join(task).strip() + "\n")
    policy = {"version": 1, "attempts": 1, "timeout_seconds": config.get("timeout_seconds", 120),
              "write_paths": case["write_paths"], "gates": case["gates"]}
    for key in ("review", "team", "parallel", "remediation", "context"):
        if key in config:
            policy[key] = config[key]
    if review and "remediation" in policy:
        # A review case always uses the original planted patch.
        policy["remediation"] = {k: v for k, v in policy["remediation"].items() if k == "settle_calls"}
    if config.get("review", {}).get("require_criteria") and (review or config["provider"] != "real"):
        ids = ["ac-" + hashlib.sha256(text.strip().encode()).hexdigest() for text in case["criteria"]]
        path = case["write_paths"][0]
        claims = {"changed_files": [path], "gates_run": []}
        if review:
            claims["handover"] = {"covered": [], "not_tested": [
                {"criterion": key, "reason": "Fixed patch for review."} for key in ids]}
        (root / "writer.json").write_text(json.dumps(json.dumps(claims)))
        claims["handover"] = {"covered": [
            {"criterion": key, "gate": case["gates"][0]["name"]} for key in ids], "not_tested": []}
        (root / "return.json").write_text(json.dumps(json.dumps(claims)))
        proof = {"kind": "code", "file": path, "line": 3 if path == "guide.md" else 2}
        (root / "criteria.json").write_text(json.dumps([{"id": key, "evidence": proof} for key in ids]))
    if "current" in config:
        current = config["current"].copy()
        if review:
            current["implement"] = {"provider": "codex", "model": "fixture-writer", "accepted_tool_version": "0.0.1"}
        policy["providers"] = {"current": current}
    if review:
        shutil.copyfile(case["folder"] / case["patch"], root / "proposal.patch")
    (root / "policy.json").write_text(json.dumps(policy, sort_keys=True))

    # Pin offline executables by absolute path so a missing fixture cannot fall
    # through to an installed CLI. Reviewer cases always use the patch writer.
    entries = []
    for tool, role in (("codex", "implement"), ("claude", "review")):
        entry = {"id": tool, "adapter": tool, "roles": [role]}
        if config["provider"] != "real" or (review and role == "implement"):
            path = root / tool
            shutil.copyfile(PROVIDER, path)
            path.chmod(0o700)
            (root / "mode").write_text(config["provider"])
            entry["executable"] = str(path)
        entries.append(entry)
    settings = {"version": 1, "state_dir": "state", "providers": entries,
                # Include model compatibility calls in Factory's usage history.
                "provider_limits": {"run": {}},
                "workspaces": {"bench": {"root": "source", "source": "git", "environments": {"local": {}}}}}
    (root / "factory.json").write_text(json.dumps(settings))


def interruptions(audit):
    questions = sum(batch["count"] for batch in audit.get("questions", []))
    return questions + (audit.get("review") or {}).get("blocking_findings", 0)


def measure(root, case, base, run, audit, attempts):
    name = f"run-{audit['run']['id']}"
    artifacts = root / "state/artifacts" / name
    checkout = root / "state/worktrees" / name
    calls = audit["attempts"]
    rounds = max((a.get("round", 1) for a in calls if a["role"] == "implement"), default=0)
    review = audit["review"]
    revision = review["revision"] if review else None
    if not revision:
        # A failed gate can still have a tested commit. Never grade a dirty
        # worktree or the successful revision of an earlier repair round.
        directory = artifacts / f"round-{rounds}" if any("round" in a for a in calls) else artifacts
        receipt = directory / "gate-0.json"
        if receipt.exists():
            revision = read(receipt)["revision"]

    changed = run("git", "diff", "--no-renames", "--name-only", "-z", base, "--", cwd=checkout).stdout
    extra = run("git", "ls-files", "--others", "--exclude-standard", "-z", cwd=checkout).stdout
    scoped = all(any(Path(path).is_relative_to(p) for p in case["write_paths"])
                 for path in (changed + extra).split("\0") if path)
    passed = False
    if revision:
        grade = root / "grade"
        run("git", "worktree", "add", "--detach", grade, revision, cwd=root / "source")
        try:
            passed = subprocess.run(
                [sys.executable, "-I", case["folder"] / case["hidden"]], cwd=grade,
                env={"PATH": os.environ["PATH"], "HOME": str(root)}, timeout=60,
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            ).returncode == 0
        except subprocess.TimeoutExpired:
            passed = False

    found = false = None
    success = passed and audit["run"]["status"] == "awaiting_approval"
    if case["kind"] == "review":
        findings = read(artifacts / "review-details.json")["findings"] if review else []
        found, false = match_faults(case["faults"], findings)
        success = found == len(case["faults"]) and not false

    # The fixed patch writer is a local git apply, even in a real comparison.
    measured = [a for a in calls if case["kind"] != "review" or a["provider"] != "codex"]
    counts = [(a["usage"] or {}).get(k) for a in measured for k in ("input_tokens", "output_tokens")]
    tokens = sum(counts) if counts and None not in counts else UNKNOWN
    cost = audit["cost"] or {}
    fields = ("provider", "tool_version", "requested_model", "reported_model", "effort", "prompt_version", "usage")
    return {"status": audit["run"]["status"], "base": base, "revision": revision,
            "policy_digest": digest(root / "policy.json"), "rounds": rounds,
            "provider_calls": len(calls), "owner_interruptions": interruptions(audit),
            "providers": [{k: a[k] for k in fields} for a in attempts],
            "tokens": tokens, "cost_usd": cost.get("amount", UNKNOWN), "cost_source": cost.get("source", UNKNOWN),
            "scope_kept": scoped, "hidden_passed": passed, "found": found, "false_findings": false,
            "score": int(scoped and success)}


def execute(root, args, case, config):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("DIT_", "GIT_"))}
    (root / ".gitconfig").write_text("[user]\nname = Benchmark\nemail = benchmark@example.invalid\n")
    env.update(XDG_CONFIG_HOME=str(root / "xdg"), GIT_CONFIG_GLOBAL=str(root / ".gitconfig"), GIT_CONFIG_NOSYSTEM="1",
               GIT_AUTHOR_DATE="2000-01-01T00:00:00Z", GIT_COMMITTER_DATE="2000-01-01T00:00:00Z")
    (root / "xdg").mkdir()
    if config["provider"] != "real":
        env["HOME"] = str(root)
        for key in ("OPENAI_API_KEY", "CODEX_API_KEY", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN",
                    "CLAUDE_CODE_OAUTH_TOKEN", "CODEX_HOME", "CLAUDE_CONFIG_DIR"):
            env.pop(key, None)

    def run(*command, cwd=root, check=True):
        result = subprocess.run(command, cwd=cwd, env=env, capture_output=True, text=True)
        if check and result.returncode:
            raise ValueError(f"{command[0]} failed: {result.stderr.strip()}")
        return result

    base = prepare_source(case, args.repos, root / "source", run)
    tracker = root / "tracker"
    run("git", "init", "-q", "--initial-branch=main", tracker)
    run("dit", "init", cwd=tracker)
    body = []
    if config.get("review", {}).get("require_criteria"):
        body = ["--body", "## Acceptance criteria\n" + "\n".join("- [ ] " + c for c in case["criteria"])]
    run("dit", "issue", "new", *body, "Benchmark task", cwd=tracker)
    run("dit", "workspace", "add", tracker)
    prepare_inputs(root, case, config)
    cli = (args.factory, "--config", root / "factory.json", "run")
    number = str(json.loads(run(*cli, "register", "--tracker", "tracker", "--issue", "1").stdout)["id"])
    if args.record_prompts:
        (root / "prompts").mkdir()
    result = run(*cli, "execute", number, "--workspace", "bench", "--project", ".", "--environment", "local",
                 "--base", base, "--policy", root / "policy.json", "--task", root / "task.md", check=False)
    audit = json.loads(run(*cli, "audit", number).stdout)
    attempts = json.loads(run(*cli, "attempts", number).stdout)
    if audit.get("questions"):
        batches = json.loads(run(*cli, "questions", number).stdout)
        audit["questions"] = [{"count": len(batch["questions"])} for batch in batches]
    if not any(a["role"] == "implement" for a in audit["attempts"]):
        raise ValueError(f"Factory could not start implementation: {result.stderr.strip()}")
    if args.record_prompts:
        with (args.results / "prompts.jsonl").open("a") as out:
            for path in (root / "prompts").iterdir():
                print(json.dumps({"tool": path.name.split(".")[0], "prompt": path.read_text(),
                                  "policy": (root / "policy.json").read_text()}), file=out)
    return measure(root, case, base, run, audit, attempts)


def budget_stop(args, rows):
    if args.max_runs is not None and len(rows) >= args.max_runs:
        return "runs"
    if args.max_seconds is not None and sum(r["seconds"] for r in rows) >= args.max_seconds:
        return "seconds"
    if args.max_tokens is not None:
        if any(r["tokens"] == UNKNOWN for r in rows):
            return "unknown tokens"
        if sum(r["tokens"] for r in rows) >= args.max_tokens:
            return "tokens"
    return None


def report(data, cases):
    inputs = data["inputs"]
    names = [c["name"] for c in inputs["pair"]]
    rows = data["runs"]
    lines = ["# Factory benchmark", "",
             f"{inputs['version']} at `{inputs['revision']}`. Case set `{inputs['cases']}`.",
             f"Completed {len(rows)} of {len(rows) + len(data['missing'])} runs. "
             f"Status: {data['stop'] or ('in progress' if data['missing'] else 'complete')}.", "",
             "Each cell shows the median [minimum, maximum]. With few repetitions a small difference proves nothing.",
             "Implementation scores 1 for a scoped, approval-ready change passing the hidden check. "
             "Review scores 1 for all planted faults found with no false findings and scope kept. "
             "The faulty patch itself should fail the hidden check.",
             "Match each finding once by exact file and line within ±2 of one unused fault. "
             "Wording and severity do not affect matching. All unmatched findings count as false.",
             "Tokens include input and output, excluding the fixed patch writer. "
             "Cost is the sum available in the audit, which may be partial "
             "or estimated. See results.json for per-call usage, models, versions and policy digests.", "",
             f"| Case | Metric | {names[0]} | {names[1]} |", "|---|---|---:|---:|"]
    for name, case in cases.items():
        groups = [[r for r in rows if r["case"] == name and r["config"] == c] for c in names]
        lines.append(f"| {name} ({case['work']}, {case['kind']}) | repetitions | {len(groups[0])} | {len(groups[1])} |")
        metrics = ["score", "hidden_passed", "scope_kept", "rounds", "seconds", "tokens", "cost_usd"]
        if case["kind"] == "review":
            metrics.extend(["found", "false_findings"])
        metrics.extend(["provider_calls", "owner_interruptions"])
        for metric in metrics:
            values = [spread([r[metric] for r in group]) for group in groups]
            label = f"found of {len(case['faults'])}" if metric == "found" else metric
            lines.append(f"| {name} | {label} | {values[0]} | {values[1]} |")
    if data["missing"]:
        lines.extend(["", "## Missing repetitions", ""])
        lines.extend(f"- {case} / {config} / {rep}" for case, config, rep in data["missing"])
    return "\n".join(lines) + "\n"


def benchmark(args):
    pair = read(args.pair)
    if len(pair) != 2 or len({c["name"] for c in pair}) != 2:
        raise ValueError("provide exactly two configurations with distinct names")
    for config in pair:
        if config["provider"] == "real":
            if not args.allow_real:
                raise ValueError("real providers require --allow-real and owner approval")
            if args.record_prompts:
                raise ValueError("prompt recording is only available for scripted runs")
        elif config["provider"] not in ("perfect", "failing", "escape"):
            raise ValueError("unrecognized provider")
    args.repos = {name: Path(path).resolve() for name, path in (s.split("=", 1) for s in args.repo)}
    cases, case_digest = load_cases(args.cases.resolve(), args.repos)
    args.factory = args.factory.resolve()
    inputs = {"version": subprocess.check_output([args.factory, "--version"], text=True).strip(),
              "revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
              "binary": digest(args.factory), "runner": digest(Path(__file__)), "scripted_provider": digest(PROVIDER),
              "cases": case_digest, "pair": pair, "repetitions": args.repetitions}
    plan = [[name, config["name"], rep] for rep in range(1, args.repetitions + 1)
            for name in cases for config in pair]
    args.results.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = args.results / "results.json"
    data = read(path) if path.exists() else {"inputs": inputs, "runs": []}
    if data["inputs"] != inputs:
        raise ValueError("different inputs, choose a new results folder")
    data["budget"] = {"runs": args.max_runs, "seconds": args.max_seconds, "tokens": args.max_tokens}
    rows = data["runs"]
    configs = {c["name"]: c for c in pair}
    while True:
        data["missing"] = plan[len(rows):]
        data["stop"] = budget_stop(args, rows) if data["missing"] else None
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps(data, indent=2) + "\n")
        tmp.replace(path)
        (args.results / "report.md").write_text(report(data, cases))
        if not data["missing"] or data["stop"]:
            print(f"{len(rows)} runs, {len(data['missing'])} missing. See {args.results / 'report.md'}")
            return
        name, config, rep = data["missing"][0]
        start = time.monotonic()
        with tempfile.TemporaryDirectory(prefix="factory-bench-") as folder:
            result = execute(Path(folder).resolve(), args, cases[name], configs[config])
        rows.append({"case": name, "config": config, "repetition": rep, "kind": cases[name]["kind"],
                     "work": cases[name]["work"], "seconds": time.monotonic() - start, **result})


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--factory", type=Path, default=ROOT / "target/debug/metaphor-factory")
    parser.add_argument("--results", required=True, type=Path)
    parser.add_argument("--pair", type=Path, default=FIXTURES / "pair.json")
    parser.add_argument("--cases", type=Path, default=FIXTURES / "cases")
    parser.add_argument("--repo", action="append", default=[], metavar="NAME=CHECKOUT")
    parser.add_argument("--allow-real", action="store_true")
    parser.add_argument("--record-prompts", action="store_true", help="scripted providers only")
    parser.add_argument("--repetitions", type=int, default=3)
    for limit in ("runs", "seconds", "tokens"):
        parser.add_argument(f"--max-{limit}", type=int)
    args = parser.parse_args()
    if args.repetitions < 3:
        parser.error("use at least three repetitions")
    if any(n is not None and n < 0 for n in (args.max_runs, args.max_seconds, args.max_tokens)):
        parser.error("budgets must be nonnegative")
    try:
        benchmark(args)
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
