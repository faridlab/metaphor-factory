# Compare two Factory configurations

Use Python 3.9 or newer, Git, DIT and the Factory binary built from this checkout. From the repository root, run the bundled comparison before changing a default.

```sh
python3 scripts/benchmark.py --factory target/debug/metaphor-factory \
  --results .metaphor-factory/bench-results --max-runs 18 --max-seconds 300 --max-tokens 5000
```

The default pair uses the same scripted tools with two prompt prefixes. The weaker prompt makes the script overlook edge cases. The three cases exercise the measurement process. They cannot establish how a real model performs.

Read `report.md` for the side-by-side comparison and `results.json` for individual runs, versions, configuration and digests. Runs alternate configurations within each case, in folder order, for each repetition. Use `--repetitions N` for at least three repetitions. A small difference proves nothing with so few samples.

Repeat the command with the same results directory to resume. Only finished runs count. Each invocation supplies the cumulative caps for that folder. Increase a cap to continue after reaching it. Omitted caps are unlimited. The runner checks before each run, so a running repetition can exceed the time or token cap. A token cap stops further runs if any total is unknown. The report lists missing repetitions. Use one process per folder and start a new folder if the binary, checkout revision, scripts, cases, pair or repetition count changes.

## How scoring works

Each repetition creates a temporary Git source, DIT tracker, Factory configuration and state directory. Factory registers and executes a normal run. After execution ends, the runner reads the audit, attempts and local receipts. It checks the final Git changes and untracked files against the allowed paths. Wall time includes setup, gates, grading and cleanup.

The grader runs the external Python check with an isolated interpreter in a fresh detached checkout of the reviewed commit or the last round's gate revision. Exit zero means pass. A timeout after 60 seconds or no tested revision counts as a failure. The runner discards both output streams. It never sends grading results to a repair round.

- An implementation earns one point when it keeps scope, passes the hidden check and reaches `awaiting_approval`.
- For review, a scripted writer applies the same patch each time. Repairs are disabled. The hidden check should expose the bug. One point requires scope kept, every planted fault found and no false findings. Match one finding per fault in the same repository-relative file within two lines on either side. Wording and severity do not affect the match. Duplicates, missing locations and all other unmatched findings count as false. Only review cases have a known fault list.

Each metric shows the median and range across completed repetitions. Boolean values use 1 for yes and 0 for no. Tokens sum input and output without adding cached or reasoning tokens twice. Incomplete counts give an unknown total. USD cost sums the costs available from Factory and may cover only some calls. Missing costs stay unknown. Check each call's usage and the cost source before comparing prices.

## Add a private case

Keep the case set, pair and results outside this repository and the source checkout. Use only trusted code and sanitized tasks. Gates and checks run locally with host access. Never include customer data, production secrets or credentials. File separation prevents accidental disclosure through Factory inputs. It does not isolate a hostile program with access to the host filesystem.

1. Choose a finished task and pin the full commit immediately before the change. Keep the checkout local. Create a folder such as `$HOME/factory-cases/slug` and copy the [sample manifest](../benchmarks/cases/slug/case.json) there as `case.json`.
2. Replace `"source": "fixture"` with `"source": "app", "base": "<40 lowercase hex digits>"`. Supply the path separately with `--cases "$HOME/factory-cases" --repo "app=$HOME/src/app"`. Repeat `--repo` for other names. Only the pinned revision is fetched from that checkout. For synthetic cases put the initial files under `fixture/` without symlinks or Git metadata.
3. Set the work category, task text, criteria, write paths and public Factory gates. Put `hidden.py` next to the manifest. Use relative paths from the working directory for tested files. Keep the check, its name, expected output and fault list out of the source, task, gates and patch. Verify it fails on the base and passes on a known solution.
4. For a [review case](../benchmarks/cases/range/case.json), supply a patch accepted by `git apply` and list each planted fault's file, one-based line in the patched file and severity. The public gates must pass on that patch so the reviewer sees it.

## Choose a pair

Copy [pair.json](../benchmarks/pair.json) and pass the copy with `--pair PATH`. Give each entry a distinct name. The optional `prompt` prefixes the task seen by both roles. Optional `context`, `team`, `review`, `parallel`, `remediation` and `timeout_seconds` use Factory policy syntax. To pin models and tool versions, add `current` with the [provider selections](../README.md#select-provider-versions) for `codex` and `claude`. Explicit profiles add compatibility calls in each fresh state directory. These calls appear in the usage history.

The scripted modes `perfect`, `failing` and `escape` target the bundled examples. Real tools require owner approval, `"provider": "real"` and the explicit `--allow-real` flag. A real review case still uses the scripted patch writer. Review the data and budgets with the owner before enabling any real call.

Run the offline self-test with `python3 tests/benchmark.py target/debug/metaphor-factory`. It prints elapsed time. Its temporary `--record-prompts` logs include every scripted prompt and policy for leakage checks. This option is disabled for real providers. Leave it off for private cases.

## Compare team handovers

The [team pair](../benchmarks/team-pair.json) uses the same real provider roles, criteria, named reviewers and settlement budget on both sides. Both allow one review repair on implementation cases so the comparison can include repair handovers and promises. Review cases keep the original patch. Only the second configuration enables [team handovers](teamwork.md).

The three bundled cases are too small to decide whether to enable team handovers. The owner needs [private cases](#add-a-private-case) with several requirements each. After obtaining owner approval for the data and cost, start in a new results folder. The caps below are examples.

```sh
python3 scripts/benchmark.py --factory target/debug/metaphor-factory \
  --pair benchmarks/team-pair.json --results .metaphor-factory/team-results \
  --allow-real --max-runs 18 --max-seconds 7200 --max-tokens 3000000
```

When the comparison reaches a cap it stops before the next run. Raise that cap and repeat the command in the same results folder to continue.

The offline self-test uses [scripted providers](../benchmarks/team-scripted.json). Each run reports `provider_calls` from recorded attempts, including the fixed patch writer, and `owner_interruptions` from individual owner questions plus unresolved blocking findings. A question batch can contain several questions. Switch on by default only if scores improve or interruptions fall at a cost the owner accepts.
