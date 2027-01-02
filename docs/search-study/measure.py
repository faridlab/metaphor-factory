#!/usr/bin/env python3
"""Measure how well each search method finds the source file for a question.

Standard library only. Reads the stored question set and a local configuration
file (machine paths, kept out of the question set), extracts every project at
its pinned revision into a private folder, runs each available method for each
question and writes results.json.

  python3 measure.py [--questions questions.json] [--config local.json]
                     [--out results.json] [--work work]

local.json:
  {
    "repos": {"<project>": "<path of a local clone>"},
    "rg": ["<program>", "<argv0>"],           optional; default: rg on PATH
    "factory_bin": "<metaphor-factory>",      optional; skips the method when absent
    "dit_dir": "<tracker checkout>",          optional; folder in which `dit code` runs
    "dit_project": "<project>",               the one project the code map covers
    "vectors": {                              optional; one entry per vector model
      "<name>": {"script": "embed_minilm.py" or "embed_onnx.py", "python_path": ["..."],
                 "settings": {"model_dir": "...", "code_only": false, ...}}
    }
  }
  A vector model indexed with "code_only" gives one method, <name>; otherwise it
  gives <name> (all files) and <name>-code (without Markdown pages and docs/).

Methods
  rg-count   ripgrep, files ordered by how many question terms they hold, then by matching lines
  rg-rare    ripgrep, files ordered by the summed rarity of the terms they hold
  rg-rare-code  the same order without Markdown pages and the docs folder
  factory    `metaphor-factory context explain` (the run's own file selection, no provider)
  dit-where  `dit code where <terms>` (names and paths in the code map)
  <vectors>  sentence vectors of file pieces in SQLite (embed_minilm.py, embed_onnx.py)

How the search terms are derived from a question (fixed, the same for every method that needs terms)
  1. lower-case the question;
  2. take every run of letters, digits and underscores;
  3. drop runs shorter than 3 characters and the words in STOP;
  4. make plurals singular: "ies" becomes "y"; "es" is dropped after x, ch, sh
     and ss; otherwise a final "s" is dropped
     when the word is longer than 4 characters and does not end in "ss";
  5. keep the first occurrence of each term, in order.
  ripgrep matches each term as a case-insensitive literal, so "migration" also
  matches "migrations" and "Migration".
"""
import argparse
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

STOP = set(
    """a about after again all already also an and any are as at be because been before being both but by can
    could did do does done during each either else ever every for from get gets had has have here how if in into
    is it its itself just may might more most must never no nor not of off on once one only or other our out
    over own same several should so some such than that the their them then there these they this those through
    to too two under until up use used using very was were what when where whether which while who whose why
    will with within without would yet you your
    code find found held holds keep kept made make put puts say says take taken tell tells told thing things way""".split()
)
SKIP_GLOBS = ["!Cargo.lock", "!package-lock.json", "!pnpm-lock.yaml", "!yarn.lock"]
MAX_FILE = "256K"
HERE = os.path.dirname(os.path.abspath(__file__))


def terms(question):
    found = []
    for word in re.findall(r"[a-z0-9_]+", question.lower()):
        if len(word) < 3 or word in STOP:
            continue
        if word.endswith("ies"):
            word = word[:-3] + "y"
        elif word.endswith(("xes", "ches", "shes", "sses")):
            word = word[:-2]
        elif word.endswith("s") and not word.endswith("ss") and len(word) > 4:
            word = word[:-1]
        if word not in STOP and word not in found:
            found.append(word)
    return found


def is_code(path):
    """Not a Markdown page and not under docs/: the variant that looks at code alone."""
    return not path.endswith(".md") and not path.startswith("docs/")


def run(argv, cwd=None, executable=None, env=None):
    started = time.time()
    done = subprocess.run(argv, cwd=cwd, executable=executable, env=env, capture_output=True)
    return done, time.time() - started


def extract(repo, revision, target):
    """A plain copy of the tracked files at the revision; the clone is only read."""
    if os.path.isdir(target):
        return
    os.makedirs(target)
    archive = subprocess.Popen(["git", "-C", repo, "archive", revision], stdout=subprocess.PIPE)
    subprocess.run(["tar", "-x", "-C", target], stdin=archive.stdout, check=True)
    if archive.wait() != 0:
        shutil.rmtree(target)
        raise SystemExit(f"cannot read {revision} in {repo}")


class Ripgrep:
    def __init__(self, setting):
        if setting:
            self.executable, self.name = setting
        else:
            self.executable = self.name = shutil.which("rg")
        self.files = {}

    def available(self):
        return bool(self.executable)

    def call(self, args, cwd):
        base = [self.name, "--no-config", "--no-ignore", "--hidden", "--no-messages", "--max-filesize", MAX_FILE]
        for glob in SKIP_GLOBS:
            base += ["--glob", glob]
        return run(base + args, cwd=cwd, executable=self.executable)

    def count(self, cwd):
        if cwd not in self.files:
            done, _ = self.call(["--files"], cwd)
            self.files[cwd] = len(done.stdout.splitlines())
        return self.files[cwd]

    def search(self, question, cwd):
        words = terms(question)
        total = self.count(cwd)
        started = time.time()
        per_file = {}
        rarity = {}
        for word in words:
            done, _ = self.call(["-i", "-F", "-c", "-e", word, "."], cwd)
            lines = done.stdout.decode("utf-8", "replace").splitlines()
            rarity[word] = math.log((total + 1) / (len(lines) + 0.5)) if lines else 0.0
            for line in lines:
                path, _, number = line.rpartition(":")
                path = path[2:] if path.startswith("./") else path
                entry = per_file.setdefault(path, {"terms": [], "lines": 0})
                entry["terms"].append(word)
                entry["lines"] += int(number)
        by_count = sorted(per_file, key=lambda p: (-len(per_file[p]["terms"]), -per_file[p]["lines"], p))
        by_rarity = sorted(
            per_file,
            key=lambda p: (-sum(rarity[w] for w in per_file[p]["terms"]), -per_file[p]["lines"], p),
        )
        code = [path for path in by_rarity if is_code(path)]
        seconds = time.time() - started
        patterns = [part for word in words for part in ("-e", word)]

        def text(paths):
            if not paths or not patterns:
                return 0
            done, _ = self.call(["-i", "-F", "-n", "--with-filename"] + patterns + ["--"] + paths, cwd)
            return len(done.stdout)

        every, _ = self.call(["-i", "-F", "-n"] + patterns + ["."], cwd) if patterns else (None, 0)
        shared = {"terms": words, "files_matched": len(per_file), "bytes_all_matches": len(every.stdout) if every else 0}
        return {
            "rg-count": dict(shared, ranked=by_count[:10], seconds=round(seconds, 4), bytes=text(by_count[:10])),
            "rg-rare": dict(shared, ranked=by_rarity[:10], seconds=round(seconds, 4), bytes=text(by_rarity[:10])),
            "rg-rare-code": dict(shared, ranked=code[:10], seconds=round(seconds, 4), bytes=text(code[:10])),
        }


def factory(binary, repo, revision, question, scratch):
    task = os.path.join(scratch, "task.txt")
    with open(task, "w") as handle:
        handle.write(question + "\n")
    done, seconds = run(
        [binary, "context", "explain", "--root", repo, "--base", revision, "--task", task], cwd=scratch
    )
    if done.returncode != 0:
        return {"error": done.stderr.decode("utf-8", "replace")[-300:], "ranked": [], "seconds": round(seconds, 4), "bytes": 0}
    report = json.loads(done.stdout)
    selected = [item["path"] for item in sorted(report["selected"], key=lambda item: item["rank"])]
    listed = [item["path"] for item in report["listed"]]
    return {
        # Files whose content goes to the provider come first, in rank order,
        # then the paths that are only named to it.
        "ranked": (selected + listed)[:10],
        "selected": selected,
        "listed_count": len(listed),
        "seconds": round(seconds, 4),
        "bytes": sum(report["layer_bytes"].values()),
        "report_bytes": len(done.stdout),
    }


def dit_where(folder, question):
    words = terms(question)
    done, seconds = run(["dit", "code", "where", "--limit", "10"] + words, cwd=folder)
    ranked = []
    for line in done.stdout.decode("utf-8", "replace").splitlines():
        match = re.match(r"^([^\s:]+\.[A-Za-z0-9_]+)(?::\d+)?(?:\s|$)", line)
        if match and match.group(1) not in ranked:
            ranked.append(match.group(1))
    return {"ranked": ranked[:10], "seconds": round(seconds, 4), "bytes": len(done.stdout), "terms": words}


def vector_leg(name, leg, questions_file, corpus, work):
    out = os.path.join(work, f"{name}.json")
    spec = os.path.join(work, "corpus.json")
    settings = os.path.join(work, f"{name}.settings.json")
    with open(spec, "w") as handle:
        json.dump(corpus, handle)
    with open(settings, "w") as handle:
        json.dump(leg["settings"], handle)
    env = dict(os.environ, PYTHONPATH=os.pathsep.join(leg.get("python_path", [])))
    done, seconds = run(
        [sys.executable, os.path.join(HERE, leg["script"]), settings,
         os.path.join(work, f"index-{name}.sqlite"), questions_file, spec, out],
        env=env,
    )
    if done.returncode != 0:
        return {"error": done.stderr.decode("utf-8", "replace")[-500:]}
    with open(out) as handle:
        return dict(json.load(handle), total_seconds=round(seconds, 1))


def sign_test(wins, losses):
    """Two-sided exact sign test: how likely a split this uneven is by chance."""
    n, k = wins + losses, max(wins, losses)
    if n == 0:
        return 1.0
    tail = sum(math.comb(n, i) for i in range(k, n + 1)) / 2 ** n
    return round(min(1.0, 2 * tail), 3)


def place(ranked, expected):
    for position, path in enumerate(ranked, 1):
        if path in expected:
            return position
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--questions", default=os.path.join(HERE, "questions.json"))
    parser.add_argument("--config", default=os.path.join(HERE, "local.json"))
    parser.add_argument("--out", default=os.path.join(HERE, "results.json"))
    parser.add_argument("--work", default=os.path.join(HERE, "work"))
    args = parser.parse_args()
    with open(args.questions) as handle:
        study = json.load(handle)
    with open(args.config) as handle:
        config = json.load(handle)
    os.makedirs(args.work, exist_ok=True)

    corpus = {}
    for project, spec in study["projects"].items():
        target = os.path.join(args.work, "corpus", f"{project}@{spec['revision'][:12]}")
        extract(config["repos"][project], spec["revision"], target)
        corpus[project] = {"dir": target, "revision": spec["revision"]}
    for item in study["questions"]:
        for path in item["expected"]:
            if not os.path.isfile(os.path.join(corpus[item["permitted"]]["dir"], path)):
                raise SystemExit(f"{item['id']}: expected file is missing at the pinned revision: {path}")

    rg = Ripgrep(config.get("rg"))
    methods = ["rg-count", "rg-rare", "rg-rare-code"] if rg.available() else []
    vectors = {
        name: vector_leg(name, leg, args.questions, corpus, args.work)
        for name, leg in config.get("vectors", {}).items()
    }
    for name, leg in vectors.items():
        if "error" in leg:
            print(name, "failed:", leg["error"], flush=True)
    rows = []
    with tempfile.TemporaryDirectory() as scratch:
        for item in study["questions"]:
            project = item["permitted"]
            found = {}
            if rg.available():
                found.update(rg.search(item["question"], corpus[project]["dir"]))
            if config.get("factory_bin"):
                found["factory"] = factory(
                    config["factory_bin"], config["repos"][project], corpus[project]["revision"], item["question"], scratch
                )
            if config.get("dit_dir") and project == config.get("dit_project"):
                found["dit-where"] = dit_where(config["dit_dir"], item["question"])
            for leg, data in vectors.items():
                if "answers" not in data:
                    continue
                answer = data["answers"][item["id"]]
                if config["vectors"][leg]["settings"].get("code_only"):
                    views = [(leg, lambda path: True)]
                else:
                    views = [(leg, lambda path: True), (leg + "-code", is_code)]
                for name, keep in views:
                    kept = [n for n, path in enumerate(answer["ranked"]) if keep(path)][:10]
                    found[name] = {
                        "ranked": [answer["ranked"][n] for n in kept],
                        "scores": [answer["scores"][n] for n in kept],
                        "spans": [answer["spans"][n] for n in kept],
                        "projects": answer["projects"],
                        # The best piece of each returned file is what would be handed over.
                        "bytes": sum(answer["chunk_bytes"][n] for n in kept),
                        "seconds": answer["seconds"],
                    }
            for name, result in found.items():
                result["place"] = place(result["ranked"], item["expected"])
                # A returned path must be a file of the permitted project and of no other.
                result["outside_permitted"] = sum(
                    1 for path in result["ranked"]
                    if path.startswith(("/", "..")) or not os.path.isfile(os.path.join(corpus[project]["dir"], path))
                ) + (len(set(result.get("projects", [project])) - {project}))
                if name not in methods:
                    methods.append(name)
            rows.append({key: item[key] for key in ("id", "permitted", "wording", "question", "expected")} | {"methods": found})
            print(item["id"], {name: result["place"] for name, result in found.items()}, flush=True)

    summary = {}
    for name in methods:
        scored = [row for row in rows if row["expected"] and name in row["methods"]]
        outside = [row for row in rows if not row["expected"] and name in row["methods"]]

        def share(limit, subset):
            hits = sum(1 for row in subset if (row["methods"][name]["place"] or 99) <= limit)
            return f"{hits}/{len(subset)}"

        times = sorted(row["methods"][name]["seconds"] for row in scored)
        sizes = sorted(row["methods"][name]["bytes"] for row in scored)
        summary[name] = {
            "questions": len(scored),
            "top1": share(1, scored), "top5": share(5, scored), "top10": share(10, scored),
            "by_wording": {
                kind: {"top1": share(1, part), "top5": share(5, part), "top10": share(10, part)}
                for kind in ("shared", "partial", "paraphrase")
                for part in [[row for row in scored if row["wording"] == kind]]
            },
            "median_seconds": times[len(times) // 2] if times else None,
            "max_seconds": times[-1] if times else None,
            "median_bytes": sizes[len(sizes) // 2] if sizes else None,
            "max_bytes": sizes[-1] if sizes else None,
            "missed_top10": [row["id"] for row in scored if not row["methods"][name]["place"]],
            "outside_questions": {
                row["id"]: {
                    "files_returned": len(row["methods"][name]["ranked"]),
                    "from_outside_permitted_project": row["methods"][name]["outside_permitted"],
                }
                for row in outside
            },
        }
    scored = [row for row in rows if row["expected"]]

    def rank(row, name):
        return (row["methods"].get(name) or {}).get("place") or 99

    def merged(row, first, second, size):
        """Alternate the two lists, first method first, without repeats."""
        out = []
        for pair in zip(row["methods"][first]["ranked"], row["methods"][second]["ranked"]):
            for path in pair:
                if path not in out:
                    out.append(path)
        return out[:size]

    code_vectors = [
        name if leg["settings"].get("code_only") else name + "-code"
        for name, leg in config.get("vectors", {}).items()
    ]
    code_vectors = [name for name in code_vectors if name in methods]
    pairs = {}
    for exact in ("rg-rare-code", "factory"):
        for vector in code_vectors:
            part = [row for row in scored if exact in row["methods"] and vector in row["methods"]]
            if not part:
                continue
            pairs[f"{exact} + {vector}"] = {
                "either_top5": f"{sum(1 for row in part if min(rank(row, exact), rank(row, vector)) <= 5)}/{len(part)}",
                "either_top10": f"{sum(1 for row in part if min(rank(row, exact), rank(row, vector)) <= 10)}/{len(part)}",
                "merged_top5": f"{sum(1 for row in part if set(merged(row, exact, vector, 5)) & set(row['expected']))}/{len(part)}",
                "merged_top10": f"{sum(1 for row in part if set(merged(row, exact, vector, 10)) & set(row['expected']))}/{len(part)}",
            }
    compare = {}
    for position, first in enumerate(code_vectors):
        for second in code_vectors[position + 1:]:
            better = [row["id"] for row in scored if rank(row, second) < rank(row, first)]
            worse = [row["id"] for row in scored if rank(row, second) > rank(row, first)]
            entry = {
                "places": {row["id"]: [rank(row, first) if rank(row, first) < 99 else None,
                                       rank(row, second) if rank(row, second) < 99 else None] for row in scored},
                f"{second}_better": better, f"{second}_worse": worse,
                "same": len(scored) - len(better) - len(worse),
                "sign_test_p": sign_test(len(better), len(worse)),
            }
            for limit in (1, 5, 10):
                gained = sum(1 for row in scored if rank(row, second) <= limit < rank(row, first))
                lost = sum(1 for row in scored if rank(row, first) <= limit < rank(row, second))
                entry[f"top{limit}"] = {"gained": gained, "lost": lost, "sign_test_p": sign_test(gained, lost)}
            compare[f"{first} -> {second}"] = entry
    result = {
        "measured_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "projects": study["projects"],
        "summary": summary,
        "pairs": pairs,
        "vector_comparison": compare,
        "index": {
            name: {key: leg.get(key) for key in ("model_load_seconds", "index", "index_bytes", "total_seconds", "error")}
            for name, leg in vectors.items()
        },
        "questions": rows,
    }
    with open(args.out, "w") as handle:
        json.dump(result, handle, indent=1)
    for name, line in summary.items():
        print(name, {key: line[key] for key in ("questions", "top1", "top5", "top10", "median_seconds", "median_bytes")})
    for name, line in pairs.items():
        print(name, line)
    for name, line in compare.items():
        print(name, {key: value for key, value in line.items() if key != "places"})


if __name__ == "__main__":
    main()
