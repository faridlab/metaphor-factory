# Metaphor Factory

Metaphor Factory orchestrates software development across existing Metaphor and Logia workspaces. It coordinates provider runs, quality gates, evidence, and human approval using DIT and Orcargo.

Planning lives in the Metaphora workspace under `docs/proposals/ADCC.md` and `docs/proposals/software-factory-handoff.md`. Tasks and checkpoints live in the separate `metaphor-dit` workspace. Run `dit -W metaphor-dit list` to find the work queue.

The MVP decision and implementation scope are tracked in DIT issue #2.

See [installation and upgrades](docs/install.md) for the packaged runner and terminal console.
See [roadmap assessments](docs/roadmap-assessments.md) for decisions on optional capabilities after the local release.
See [decision records](docs/decisions/README.md) for the accepted architecture decisions.

## Workspaces and spaces

Use `workspace add`, `space detect` and `space add` to group existing checkouts by client or personal work. `workspace list` shows active runs and decisions across projects. See [workspaces and spaces](docs/workspaces.md) for target selection, confinement, shared sign-ins and safe moves.

## Local run history

Create `factory.json` with a configuration version and a local state directory. A relative state directory is resolved beside the configuration file.

```json
{
  "version": 1,
  "state_dir": ".metaphor-factory"
}
```

```sh
cargo run -- check-config
cargo run -- run register --tracker metaphor-dit --issue 13
cargo run -- run show 1
```

Registration stores a run linked to the supplied DIT reference in SQLite. It prints the assigned ID and emits a JSON event on stderr. Use the returned ID to reopen the record. Provider execution and DIT state updates are separate workflow steps.

Use [spending and time estimates](docs/spending.md) to check today’s balance, preview a run or see how much work remains.

Set optional [provider limits](docs/local-audit.md#provider-limits) in the operator configuration to share attempt, time, token and reported cost budgets across direct and scheduled work.

`run attempts <id>` reads persisted execution outcomes and event names. The store retains neither prompts nor raw provider output. After a runner crash, use `run resume <id>` to continue from the last checkpoint. If Factory cannot verify that the old processes stopped, inspect them before adding `--confirmed-stopped`. Use `run recover <id> --confirmed-stopped` to clear the hold without continuing.

`run audit <id>` exports structured attempt, review, approval, and duration metadata. See [local audit and permissions](docs/local-audit.md) for the exported fields and [recovery](docs/recovery.md) for restart procedures. Use [protected history](docs/protected-history.md) to verify sensitive actions across runs or export the hash chain.

Enable [team handovers](docs/teamwork.md) to return incomplete reports before commit and track how reviewers resolve disagreements. Read the private conversation with `run messages RUN`.

Use the [local benchmark](docs/benchmark.md) to compare two prompts or provider profiles on repeated tasks before changing a default.

## Resolve a project and environment

Extend the same configuration file with approved workspace roots and named environments. A `metaphor` workspace selects a project by name from its manifest through the Metaphor CLI. A `git` workspace selects a checkout by path relative to its approved root. Use `.` for the workspace checkout itself.

```json
{
  "version": 1,
  "state_dir": ".metaphor-factory",
  "workspaces": {
    "shop": {
      "root": "./shop-workspace",
      "source": "git",
      "environments": {
        "local": {
          "orcargo": { "config": "deployment/orcargo.yaml", "environment": "dev" }
        }
      }
    }
  }
}
```

```sh
cargo run -- resolve --workspace shop --project apps/storefront --environment local
```

Resolution checks the checkout roots and reports whether an Orcargo configuration is available. It reads project metadata without starting the environment or running operational checks.

## Propose a policy from a local repository

```sh
metaphor-factory policy init --root ./project --base HEAD
metaphor-factory policy init --root ./project --output policy.json
metaphor-factory policy diff policy.json --root ./project
metaphor-factory --config factory.json policy init --root ./project --check
```

The first command prints JSON with the resolved revision, detected project kinds, a proposed policy and notes. The defaults are the current directory and `HEAD`. Uncommitted changes are ignored. Only `--output` creates a policy file, and the path must be new. The file contains just the validated policy. It allows one repair of review findings and up to two calls in which [a second agent settles small ones](docs/local-audit.md#settling-small-findings), so fewer technical questions reach you. Remove `remediation` to see every finding yourself. If there is no safe write path or eligible gate, the report explains what is missing and no file is created. The diff lists changed policy fields with their old and proposed values.

Review the notes and repository rules before using the policy. Each gate cites its source. Factory considers standard Cargo checks, package and Composer check scripts, and simple single-line `run` steps in GitHub workflows. Shell expressions, multiline commands and steps requiring a different working directory need manual review. A project marker alone cannot supply a test command.

Only `--check` runs repository code. It requires an operator-owned configuration outside the inspected repository with an [offline worker](docs/continuation.md#isolated-workers). Each gate gets a fresh checkout of the selected commit. The notes show which gates passed, failed or were unavailable. Only passing gates have `verified: true`. A subsequent run checks the approved base again and stops before implementation if any required baseline fails.

## Run one approved DIT task

Keep the task brief and policy under operator control. The policy names the paths Factory can commit and contains the mandatory commands. For an Orcargo gate use the `orcargo` operation with `command` set to `check` or `status`, the configured `config` path and `target` environment, and any explicitly `required` report labels or services.

```json
{
  "version": 1,
  "write_paths": ["src/"],
  "commit_subject": "Update service validation rules",
  "timeout_seconds": 180,
  "attempts": 2,
  "gates": [{
    "name": "tests",
    "operation": { "kind": "native", "program": "cargo", "args": ["test", "--locked"] }
  }]
}
```

See [affected gates](docs/affected-gates.md) to select module tests and direct users, compare failures with the base, or run every check with `--full`.

Set the optional `commit_subject` when the project requires a descriptive subject.

For work that needs an approach agreed before implementation, enable [technical planning](docs/planning.md). See the [example policy](docs/planning-policy.json). Set [`planning.topics`](docs/planning.md#ask-only-for-the-agreed-topics) to ask about the five agreed topics and open questions, plus any extra approval rules you configure. To let an implementer pause for an owner decision during the work, enable [implementation questions](docs/questions.md).

Enable [change explanations](docs/explanations.md) to find the reason for a line, review important areas before approval and see monthly reading counts.

```sh
metaphor-factory plan --policy policy.json
```

The versioned JSON plan shows the write scope, timeout, implementation attempt limit and ordered dependencies from implementation through human approval. Gate steps show names and kinds. Run the preview before selecting a target or registering a DIT issue.

Add `"context": {}` to the policy for up to 64 KiB of implementation context. This includes whole committed files and a short ranked list of additional paths with reasons. The implementer can open those files in the checkout. The selection can miss relevant files. Set `"context": {"budget_bytes": 32768}` for a smaller allowance. Omitting `context` or setting the budget to zero keeps the original prompt. The reviewer still receives the tested patch and handoff. Its prompt includes scoped guidance from the base commit unless its agent sets `context: "patch_only"`. To include relevant [decisions and standards](docs/local-audit.md#decisions-and-standards) in both roles, add `context.decision_paths` for project files or `context.decision_sources` for named repositories pinned by the operator. To suggest solutions from previous work, see [solution sharing and permissions](docs/solutions.md).

Use [prompt preview](docs/prompts.md) to inspect a compiled role prompt locally or pin a project template by SHA-256.

Preview the selection from a project checkout without starting a run or printing file contents.

```sh
metaphor-factory context explain --task task.md --base "$BASE_COMMIT" --policy policy.json
```

The defaults are the current directory for `--root`, `HEAD` for `--base` and `.` for `--scope`. Without `--policy`, this preview uses the 64 KiB allowance. See [context snapshots](docs/local-audit.md#context-snapshots) for ranking, exclusions and limits.

Set the top-level policy field `"gate_isolation": "container"` to require the [offline worker](docs/continuation.md#isolated-workers) for every native gate, including baselines and repairs. A missing worker, engine or pinned image holds the run before provider checks. Codex and Claude keep their host sign-ins. The plan shows the gate level and its limits.

Omitting the field or choosing `"trusted_local"` permits gates to run with the operator's file and network access. A configured `unattended_worker` still enforces container gates for every policy. Container gates default to 4096 MiB of memory, 4 CPUs and 1024 processes. For a larger Rust link step, set `"limits": {"memory_mib": 8192}` inside `unattended_worker` in `factory.json`. See the [worker example and ranges](docs/continuation.md#gate-limits). A preview without a worker configuration labels the container limits as defaults.

See [gate and notification programs](docs/program-extensions.md) to install a pinned executable, check its interface and grant permissions.

Use a [GitHub Actions gate](docs/ci.md) when GitHub already has the tested commit before review. Factory reads the pinned job through the operator’s existing GitHub CLI sign-in. The gate never pushes.

Enable [dependency review](docs/dependency-review.md) to hold new or changed packages before gates run on the implementation.

Use [Morse and required chaos checks](docs/morse.md) to verify business flows against a loopback test service and flag uncovered public API changes.

Use the [browser gate](docs/browser.md) to check a local test app when an interface path changes and review screenshots at phone and desktop widths.

Use the [migration gate](docs/migrations.md) to check released migrations and prove each change on private empty and populated databases.

Factory checks changes and evidence for secrets automatically. See [secret checks](docs/local-audit.md#secret-checks) for test key exceptions, incident response and an optional external scanner gate.
Add `"baseline": "observe"` to a gate to run it once on the approved base before provider checks. Use `"baseline": "must_pass"` to hold the run if that gate fails or is unavailable. Gates without this field only run after implementation. During a [provider switch](docs/provider-fallback.md#inspect-and-resume), Factory can reuse a verified native baseline on the same inputs, including a nonzero exit for an `observe` gate. Baseline receipts live in the run's `baseline` directory. Both providers see the outcomes. `run audit` compares each baseline with the latest tested revision for that gate and marks a failing test that now passes as fixed.

To allow up to two gate repairs, add `"remediation": {"gate_attempts": 2}` to the policy. The range is 0 to 5. Omitting the setting or choosing 0 disables gate repairs. The first implementation is round 1. The existing `attempts` limit applies to provider retries within each round.

The first implementation prompt lists the policy's `write_paths` and any protected check files. Later steps can narrow the scope. If implementation changes an ordinary file outside those paths, Factory can spend one of the same gate repairs to ask the implementer to undo that edit before staging. This adds no calls to the maximum. The work stays in the same checkout and round. More than 64 outside paths stop the run immediately. A repeated path, a protected file, a link or a repository boundary stops the run. Test-only reproduction and description steps stop immediately on an out-of-scope edit.

A hidden scenario mismatch, a failed browser check or a repairable native check with an unsuccessful exit can trigger a gate repair. Unavailable results, stale revisions and timeouts still require operator attention. A repair uses the original task, the current patch and a redacted excerpt of the failure. For hidden scenarios the only failure detail is the criterion ID. Each repair creates a commit in the same worktree and restarts the gate sequence. A repair that changes a test or check from the approved base stops the run, even inside `write_paths`. Keep policy files and scripts used indirectly by checks outside the write scope.

Ordinary gate and review repairs can add tests and [correct faulty tests this run added](docs/local-audit.md#gate-repairs) in dedicated Rust, TypeScript or PHP test files. Bug fix and refactoring runs keep tests locked even if a finding requests an edit. In that case, read `round-N/review-details.json` under the run's artifacts and register a new run.

To repair blocking review findings automatically, set `"remediation": {"gate_attempts": 2, "review_rounds": 1}`. The review limit is 0 to 3 additional implementations and defaults to 0. Each repair reruns the gates from the beginning. All rounds share the two gate repairs in this example. With `attempts` set to 2, the plan shows a maximum of 8 implementation calls, including retries.

Set `remediation.settle_calls` to 1, 2 or 3 to let a fresh review call [check small blockers](docs/local-audit.md#settling-small-findings) against the tested code. The default is zero. This works even with no repair rounds. Sensitive findings stay visible through approval. Use `console show RUN --findings` to inspect dismissals and their evidence. Only the owner can approve, and the owner can still refuse the run.

Use `run audit` for attempt numbers and rounds, and `console show` for the revisions and gate receipts. See [repair evidence and stopping rules](docs/local-audit.md#gate-repairs).

For a Metaphor workspace with a configured `metaphor.done.json`, set `"metaphor_done": true` in the policy. Factory runs `metaphor done` from the workspace after independent review and the DIT transition to `review`. The check uses the detached checkout and approved base. Factory records the result in `completion.json` and requires a pass for the tested revision before approval.

After registering the task, use the returned run ID and approved base commit. The workflow claims the DIT issue, creates a detached worktree, runs implementation and gates, and sends the tested patch and handoff to the independent reviewer. Use Ctrl-C to cancel an active run.

```sh
metaphor-factory run execute 1 --workspace shop --project apps/storefront \
  --environment local --base "$BASE_COMMIT" --policy policy.json --task task.md
metaphor-factory run approve 1 --revision "$TESTED_COMMIT" --operator "$OPERATOR" --complete-issue
```

The plan shows the review threshold as `blocking_severity` (default `minor`). Report workflows omit it. Both `run execute` and `run resume` exit 0 for a completed review, including `changes_required`. Both also exit 0 when returning a question for the owner. A pending technical plan returns 0 from `run execute`. An unhandled execution error returns 1 and invalid command syntax returns 2. Scripts should read `status` from `metaphor-factory run show "$RUN"` to distinguish `awaiting_approval`, `changes_required` and other outcomes.

DIT keeps both reviewed outcomes in `review`. For changes required, the comment gives the unresolved blocking count, tested revision and commands for inspecting findings, making a decision and registering a successor. Local commands keep the supplied nondefault, single-line UTF-8 `--config` value. Tracker commands keep relative values that have no `..` component. Run them from the same working directory. For absolute paths, values starting with `~`, file URLs and paths with a `..` component, tracker commands use `--config "$FACTORY_CONFIG"`. Set that variable to your local configuration path first.

Approval requires clean, current review evidence and an explicit operator action. The worktree and structured artifacts stay in the configured state directory for follow-up.

Set `retention_days` in `factory.json` to enable cleanup. `metaphor-factory clean` reports the recorded paths it can remove and estimates the bytes they occupy. Use `clean --apply` to remove them. Both commands include a `summary` with the `paths` count and total `bytes` for each `action` and `reason` pair, in the order the pairs first appear in the path list. Empty path lists omit the summary. Cleanup considers cancelled runs, runs explicitly superseded by a replacement, and approved runs with completed integration. A worktree must be detached, clean including ignored files, and have its revision reachable from a local branch. Audit history, handoff, reviews and receipts are retained. Gate and completion logs, browser galleries and screenshots named by their receipts can expire with the run.

Review defaults to `"mode": "patch_only"` in the `review` section. To let Claude inspect callers, helpers and tests, set `"review": {"mode": "context"}` in the operator policy. Context review requires a Claude Code installation that documents file confinement. Read the [review permissions and evidence](docs/local-audit.md#review-permissions-and-evidence) before enabling it. Both modes split large patches by file and record each pass.

Set `review.blocking_severity` to `critical`, `major`, `minor`, or `nit` to choose the lowest blocking severity. The default is `minor`. The console shows all findings grouped by severity and marks locations outside the reviewed patch or supplied context as unanchored.

If a review leaves blocking findings, return the DIT issue to the ready queue and register the new run with `--supersedes "$PREVIOUS_RUN"` against the same tracker and issue. Factory links the runs and includes the recorded findings with the new task. Execute the replacement with its own reviewed task, policy and base.

With `--complete-issue`, Factory records the local approval and a pending DIT publication together. A repeated approval command can resume publication using the same receipt if DIT is temporarily unavailable. `run audit` and `console show` report whether DIT publication is pending or complete.

### Weekly checks

Run `metaphor-factory weekly` to preview checks for the repositories in the operator configuration. The [weekly guide](docs/weekly.md) covers full checks, risk patches, failure tracking and cleanup proposals.

### Code health

Run `metaphor-factory health compare --base HEAD~1` for local evidence by file. The [health guide](docs/health.md) covers versioned measurements, weekly trends, repair proposals and optional per-project queue limits.

### Service monitoring

[Start a hotfix](docs/hotfix.md) from a monitored incident, verify the deployed base and require Touch ID for production.

[Watch a deployment target](docs/watching.md) to detect sustained failures, open a backlog bug and notify the owner. Optional model estimates use redacted evidence. Monitoring is read-only by default. Optional [service recovery](docs/service-recovery.md) lets a test target use a time-limited rule. Production always requires a signed Touch ID approval for each step.

### Production faults

Use [fault imports](docs/faults.md) to preview sanitized error groups and likely changes. Only `faults SOURCE --create` publishes backlog bugs. The owner decides which bugs enter the queue.

### Repeated review findings

```sh
metaphor-factory findings repeated
metaphor-factory findings repeated --json
metaphor-factory findings propose "$GROUP"
```

Copy a group ID from the report into `GROUP`. These commands read local history without calling a model or DIT. Within each tracker, three distinct issues must share the category, severity and ordered words of the finding summary. Factory strips paths, numbers and code identifiers, skips ambiguous titles and excludes rejected findings. Matching wording is a lead to investigate. It does not establish a common cause.

Each case links the first matching run, review attempt, finding and issue. Use `metaphor-factory console show "$RUN" --findings` to inspect the current review. Several rounds of the same issue count once. The suggested prevention comes from a fixed category table.

Review the preview before running `metaphor-factory findings propose "$GROUP" --create`. This writes one backlog issue in the registered DIT workspace for the group. The secret scan checks the title and body. A long evidence list ends at a complete entry and the local report retains the full list. Leave the marker in the body so a retry can find the issue if the local receipt was lost.

After the owner introduces a rule, record its UTC start date and read the report again.

```sh
metaphor-factory findings record-rule "$GROUP" --date 2026-12-01
metaphor-factory findings repeated
metaphor-factory findings stale-rules --days 90
```

The start date belongs to the after period. Each period shows first matches on distinct issues and the number of reviewed runs in that tracker, including clean reviews. Fewer than three reviewed runs on either side produces a warning. The inactivity report also accepts `--json`. It suggests reviewing a rule for removal only if the rule was in place for the entire window and no finding matched, including repeats on earlier issues. A quiet period alone cannot tell you whether a rule helped. None of these commands edits rule files.

### Acceptance criteria

Owners can add [hidden acceptance scenarios](docs/hidden-scenarios.md) before implementation. The reviewer sees whether scenarios were present and checks whether the solution generalizes beyond known examples.

Set `review.require_criteria` to `true` to require independent evidence for every DIT requirement. Omit the setting to keep the original review schema and policy digest. The task file still describes the work. Factory reads checkbox items under an **Acceptance criteria** heading in the issue body and the strings in its AI context's `acceptance` list. It refuses empty or incomplete input before starting either provider.

Factory saves the requirements in the local database. Each ID is `ac-` plus the lowercase SHA-256 of the trimmed text. Reordering items and changing checkbox marks preserve IDs. Identical text counts once. To limit which gates can prove each requirement, add `review.criterion_gates`, a JSON object mapping IDs to arrays of configured gate names. Factory checks these links before implementation and enforces them in every review pass. Gate evidence for an unlisted ID carries a minor finding and the label “relevance not checked” in the console, approval question and pull request.

The implementer returns JSON with `changed_files` and `gates_run` arrays. Factory reports each claim missing from the final handoff as a major finding. The reviewer supplies one evidence row per ID. A gate needs a passing runner receipt on the tested revision. A code reference needs a reviewed file and a one-based line. Use `not_proven` when neither applies.

For a split patch, each file group and the final synthesis must cover every ID. One valid proof in any pass proves the criterion. The private review keeps each pass's evidence under `passes`. When several proofs qualify, Factory displays the first passing gate by name, or the first code reference by path and line if no gate was cited. Blocking findings from every pass still apply.

`console show` and the pull request display the evidence table. `run audit` exports IDs and evidence kinds without the requirement text. An unproven row blocks approval at every severity threshold. To accept that risk, use the criterion ID in the existing finding command.

```sh
metaphor-factory run finding accept "$RUN" "$CRITERION_ID" --revision "$TESTED_COMMIT" --operator "$OPERATOR" --reason "$REASON"
```

Acceptance leaves the row marked as unproven. The approval command reads the issue again. Added, removed or edited criteria require a new review.

## Local decision queue

After registering each DIT task, enqueue its reviewed execution inputs. The queue stores their fingerprints and target identifiers in the same SQLite database as the run history.

```sh
metaphor-factory queue enqueue "$RUN" --workspace shop --project apps/storefront \
  --environment local --base "$BASE_COMMIT" --policy policy.json --task task.md
metaphor-factory queue work
metaphor-factory queue list
metaphor-factory queue decisions
```

One local worker processes a pass in registration order by default. Set `queue work --jobs 2` to allow two independent runs to overlap. The worker fills each slot as it becomes available. Runs that share a Git repository are scheduled separately, including linked worktrees. The worker keeps one slot for runs with an Orcargo environment, and each run keeps implementation, gates, and review in order. It leaves reviewed revisions in `queue decisions` and continues to the next ready issue. Run `queue work --watch` to pick up new entries automatically and retry holds when conditions change. Watch mode polls every 15 seconds by default. Use `--every` to set the interval and Ctrl-C to stop. A single pass remains the default. Use `run approve` or `console approve` with the exact revision reported by the decision view.

Enable [owner notifications](docs/notifications.md) in the operator configuration to hear about pending approvals, holds and failures. Delivery is off by default. Use `notify list` to inspect the outbox. Approvals still require the local CLI.

### Estimate overlap before dispatch

The optional `overlap` section in `factory.json` defaults to `off`. Start with
`warn` to see the estimates before each dispatch. Choose `hold` to defer
a new run on a matching area or contract. The following example also names
the two files that represent a contract across repositories.

```json
{
  "overlap": {
    "mode": "hold",
    "contracts": [
      {
        "name": "inventory",
        "files": [
          {"workspace": "sample", "project": "service", "file": "schema/api.json"},
          {"workspace": "sample", "project": "client", "file": "bindings/api.ts"}
        ]
      }
    ]
  }
}
```

The worker estimates `independent`, `same_area` or `same_contract`. It uses
the policy's write scope plus files and symbols named in the task, such as
`client/main.rs` and `reserve()`. A directory covers its descendants.
A broad write scope can produce extra warnings. For a reviewed run the
actual changed files and patch replace the plan. Changes to public declarations
and new calls in another patch can match even across folders. The worker
also compares two open reviews after implementation to catch calls missing
from the task description. This later estimate is advisory. Name matching
can miss aliases, generated callers and multiline declarations.

Linked worktrees share one repository. Across repositories only a configured
pair of files can match. Agree on a compatible contract first, integrate the
definition, then run its consumers. **One active writer per repository still
applies**, even for independent estimates or an override. Multiple active runs
in one repository are outside this version. Estimates use no models and all
review, approval and integration checks remain mandatory.

`queue work` prints the estimate before dispatch. `queue status`, `queue decisions`,
`console` and `console show <run>` read the last worker estimates locally.
Evidence includes the other run, paths, matching symbol or contract when
available, and proposed order. Informational estimates do not use up the
owner decision limit. A held entry stays undispatched with reason `overlap`.
The next pass checks again automatically, including under `--watch`. A
cancelled, failed or superseded run drops out. A request for changes remains
open until resolved or superseded. Approval alone keeps the estimate active
until a matching integration receipt exists or the approved commit is already
in the queued base. For pull requests, refresh the receipt with `run integrate`
after merge. The worker never changes an approved base or rebases queued
work.

To accept an estimate for one queued run and one reviewed run, supply the
other run's full revision from the estimate and explain the decision.

```sh
metaphor-factory queue override-overlap 12 9 --revision "$TESTED_COMMIT" \
  --operator "$OPERATOR" --reason "Both versions accept the old argument"
```

The worker records the operator, reason and time against the ordered run
pair and the reviewed base and tested Git object IDs. A different diff
needs a new decision. Other matching runs still hold the task.

Open GitHub pull requests, including people's work, are checked only for
targets explicitly listed in `overlap.pull_requests`. For example, add
`"pull_requests": [{"workspace":"sample","project":"service","repository":"example/service"}]`
inside `overlap`. This allows the worker to use the local GitHub CLI and the
network once per listed repository per pass. It compares file paths for up
to 20 open PRs. An unavailable command, timeout (four seconds) or failed
request reports `not checked`. Only an observed match can cause a hold.

The worker considers up to 32 active or reviewed records, prioritizing
unapproved work and newer IDs. While a repository is busy, the worker
previews the first 32 pending entries and checks each eligible run again
before dispatch. It uses at most 256 paths of up to 512 bytes each and
512 symbol signals per area. It reads recorded repair patches or compares the two
commits with a two-second timeout. Patch and network output are limited
to 1 MiB each. The worker caches up to 64 parsed diffs by Git object IDs
and reads at most eight uncached patches per pass. It checks up to 16 pairs
for Git ancestry per pass (250 ms each). Without proof of integration the
review stays open. When a limit cuts short the comparison or evidence is
missing, the worker marks the estimate `partial` and uses the available
paths and symbols. An independent estimate can miss an overlap.

### Publish an approved revision

For delivery, add an `integration` section to the execution policy before review.
Choose `mode` as `local_branch`, `push` or `pull_request`, select the `target`
branch and use a `branch_prefix` starting with `factory/`. Remote modes require
the Git `remote` name and its exact `approved_push_url`. Pull request mode also
requires the GitHub `repository` as `owner/name`. Set `complete_on_merge` if DIT
should close the issue after GitHub reports the matching PR merged.

Use [change sets](docs/change-sets.md) to test and approve related revisions across repositories and integrate them in dependency order.

To [recheck an approval against a moving target](docs/moved-target.md), add
`"target_moved": {}` to `integration` and approve without `--complete-issue`.
Only push mode with an explicit `"merge": true` can advance the target.
Optional [shared file rules](docs/moved-target.md#shared-files) rebuild lock files, generated files and export lists, and check migration numbers before replay.

With the default policy in pull request mode, approve the run without `--complete-issue`. Factory records the
approval in DIT and keeps the issue in review. In the other modes without rechecking, no later step can
close the issue, so use `--complete-issue` as usual. Then invoke
`run integrate <run> --policy <execution-policy.json>`. Use the same command
to retry or refresh PR state. Integration binds the exact policy bytes and
approved SHA, uses a new delivery branch, records `integration.json`, and
publishes PR state to DIT. Open and closed PRs stay in review. Integration
never merges a pull request.


Use [run slots and gate limits](docs/run-slots.md) to give parallel local runs separate ports, test databases and scratch directories, and to bound simultaneous builds.

A DIT blocker keeps its run queued until the issue is ready. If the policy, task file, target, or registered DIT checkout changes, the worker holds that run and continues the pass. Restore the approved inputs to proceed. Use `queue list` to inspect holds and [restart recovery](docs/recovery.md) for an interrupted dispatch.

Use `queue status` to see whether a worker is active for this local state directory and how many runs are running, pending, paused, held, or awaiting a decision.

For a [provider wait](docs/local-audit.md#waiting-for-a-provider), `queue status` also shows when checks resume and how much of the daily allowance remains. After adding credits, use `queue check-limit PROVIDER --operator NAME` to allow one early check.

Use `queue pause "$RUN"` to hold a queued run before dispatch or keep a run held after a provider limit. Its pause persists across restarts and catalog imports. Use `queue resume "$RUN"` to make the same approved run eligible again. Use `run cancel "$RUN"` from any terminal with the same state directory to stop one active run. Supply `--operator NAME` to identify the requester explicitly. Otherwise Factory records `USER`. The worker checks SQLite while supervising providers and gates. Follow `cancelling` with `console follow "$RUN"`. A confirmed stop returns the issue to `todo` and releases its claim. If the worker is gone or cleanup fails, check the process group and follow [restart recovery](docs/recovery.md).

`queue stop` drains active jobs and prevents new dispatches across restarts, including scheduled passes. `queue stop --now` also requests cancellation of all active queued runs. Use `queue start` to clear the stop, then run a worker or wait for the next scheduled pass. Individual pauses stay in effect.

### Emergency stop and restart

Use the same operator configuration and private state directory as the worker.

```sh
metaphor-factory --config "$CONFIG" stop --all --reason "Investigate repeated gate failures"
metaphor-factory --config "$CONFIG" queue status
metaphor-factory --config "$CONFIG" start --all --operator "$USER"
```

The stop works offline. It covers direct runs, queue workers, the scheduled pass and shared DIT work on this machine. Each separate state directory needs its own stop. The first reason stays in `stop-all` across reboots. An unreadable marker stops work too. Check `queue status`, `console` or the scheduled tick for the reason. Fix the cause before confirming `START` in an interactive terminal. A separate queue pause still requires `queue start`.

Factory targets its recorded process groups by PID and start time and its worker containers by the recorded label. If both the supervisor and the recorded group leader are gone, Factory leaves any remaining children running because it can no longer prove that they belong to Factory.

An interrupted attempt records `owner_stopped` and keeps elapsed time and reported usage. Factory preserves worktrees and receipts and releases local slots once the process groups have stopped. A slot that needs an external cleanup command stays reserved until recovery. Check [recovery](docs/recovery.md) for reserved slots or unconfirmed cleanup. A cancelled implementation needs a fresh run to retry.

After restart, run `queue work` to publish held results and release stopped claims. For a direct run repeat the original `run execute` command. Factory checks the original claim and review evidence before retrying publication. It does not repeat the provider call. Repeat an interrupted approval or integration with its original arguments.

The watchdog runs in the scheduler and supervisor. These are the defaults for the optional top-level `watchdog` object in `factory.json`.

```json
{
  "issue_failures": 3,
  "consecutive_failures": 5,
  "repeated_steps": 6,
  "tree_cycles": true,
  "quiet_seconds": 3900,
  "min_free_disk_bytes": 536870912,
  "min_free_memory_bytes": 134217728,
  "issues_per_hour": 10
}
```

Set an individual number to zero or `tree_cycles` to false to disable that rule. Factory compares equal failures on one tracker issue and across consecutive runs. An owner restart starts fresh failure counts. In one provider call it checks repeated tool inputs. During repairs it compares Git tree IDs, including the base tree. A gate may run quietly for 3600 seconds, so the silence limit allows five extra minutes. Resource checks use available disk and measurable free memory. Creating more than ten Factory issues in a rolling hour stops work by default. The watchdog never clears a stop.

### Waiting for owner decisions

The worker checks the database before filling each slot. By default it stops starting new tasks at three decisions overall or three in the same workspace and project. To allow more, set positive limits in the top level of `factory.json`, for example `"decision_limits": {"total": 10, "per_project": 5}`. Existing runs finish. Repair runs registered with `--supersedes`, shared publication retries and manual integration can proceed at capacity.

`queue status` lists the blocking run IDs under `decision_limit`. `queue decisions` counts each current run once, including reviews, requested changes, pending approval publication and integration conflicts. Use `queue wait "$RUN" question` or `queue wait "$RUN" exception` to hold an undispatched task for a decision, then `queue resume "$RUN"` after answering. A successful integration retry clears its conflict. The list puts major or critical findings, exceptions and conflicts first, followed by changes and questions, then routine approvals. Older decisions come first within each group. Estimates allow five minutes per run plus two per finding.

For an urgent task use `queue work --allow-p0 "$RUN" --operator NAME`. This manual pass selects only that run and checks its DIT identity, priority and readiness. Factory saves the operator and time locally. The exception gives no permission to later passes.

## Intake from an approved catalog

A trusted operator can authorize several scoped tasks in a version 1 local catalog. Each entry pins the stable DIT issue ID, Git base, target, and the SHA-256 checksums of the task and policy files. Relative file paths are resolved against the catalog folder. Policy and task data come from the operator's files.

```json
{
  "version": 1,
  "entries": [{
    "tracker": "team-dit",
    "issue": 17,
    "issue_id": "01H00000000000000000000000",
    "policy_sha256": "<64 lowercase hex digits>",
    "task_sha256": "<64 lowercase hex digits>",
    "execution": {
      "target": {"workspace": "shop", "project": "apps/storefront", "environment": "local"},
      "base": "<full Git commit>",
      "policy": "policy.json",
      "task": "task-17.md"
    }
  }]
}
```

Generate a draft for one scoped issue. Review the target, base and file paths before admitting it to the queue.

```sh
metaphor-factory queue draft --tracker team-dit --issue 17 \
  --workspace shop --project apps/storefront --environment local \
  --base "$BASE_COMMIT" --policy policy.json --task task-17.md > approved.json
metaphor-factory queue import approved.json
metaphor-factory queue work --watch --intake approved.json --jobs 2
```

Intake registers and enqueues each approved issue together. Repeated imports return the existing run, including when the issue already has a manual run or its reviewed inputs have changed. Use explicit run registration for a retry or replacement. Watch mode rereads the catalog before each pass and reports rejected entries while advancing valid work. DIT still determines when each queued task can be claimed, and reviewed revisions still require operator approval.

[Connect Codex or Claude Code](docs/agent-access.md) to inspect selected projects and prepare drafts. Review them with `metaphor-factory queue drafts` before importing an individual file.

## Shared DIT queue

To coordinate several Factory runners, register a local clone of the same DIT workspace on each machine and add this object to each runner's Factory configuration.

```json
"shared_dit": {
  "remote": "https://github.com/example/team-dit.git",
  "branch": "main"
}
```

Use the queue commands with a separate local state directory per runner. The shared branch must accept normal fast-forward pushes from the runner identities. Factory acquires the DIT claim on that branch before launching a provider. Competing updates are retried from a fresh remote snapshot. A stale Factory-owned claim can be taken over by a new queued run. Before publishing a result, the runner checks its current claim against the remote and binds the tested revision to that claim in DIT.

Run approval on the machine that has the tested worktree and use `--complete-issue`. The remote receipt is tied to the reviewed revision and current run identity. Provider credentials, prompts, working files and detailed gate logs stay local. The shared queue renews live claims during execution according to the workspace's DIT lease policy. It checks every 30 seconds by default. Set `shared_dit.renew_interval_seconds` to use a shorter interval with a shorter lease. See the [three-laptop pilot runbook](docs/shared-pilot.md) for setup and verification.

For a Codex successor that checks DIT between interactive sessions, see the [local continuation schedule](docs/continuation.md).

## Local service

Run `metaphor-factory service start` and open the private one-use link within ten minutes.
The [read-only service](docs/service.md) stays on loopback after the terminal closes.
Use `service status`, `service link` or `service stop` with the same configuration.
`service file` prints an optional user start file for launchd or systemd.

## Local operator console

Use [private app previews](docs/previews.md) to open a reviewed change on loopback before approval.

Run `metaphor-factory console serve` and open the printed URL on the same machine. Keep that one-use URL private.
The browser receives a session cookie and redirects to the dashboard. Use Refresh to read new evidence. The
[web console](docs/decisions/0006-local-service.md) shows owner decisions first, then running, blocked and recent
work. Run details show recorded events, gate baselines, review findings and reported usage. Copy the displayed
commands into a terminal in the original working directory to inspect local evidence or open other tools.

The server binds to `127.0.0.1` on a system-selected port. Use `console serve --port 8080` to select a port.
Ctrl-C or a Factory safety stop ends the session. Restart the command for a fresh URL.

After sign-in, append `app/` to the dashboard address to open the embedded app. The same session protects
the [read-only JSON addresses](docs/console-data.md) under `api/v1/`. Without a server, use
`console data decisions`, `console data now`, `console data work [--project NAME] [--only waiting_on_you|held]` or `console data run ID`.

```sh
metaphor-factory console
metaphor-factory console show "$RUN"
metaphor-factory console plan "$RUN"
metaphor-factory console task "$RUN"
metaphor-factory console patch "$RUN"
metaphor-factory console follow "$RUN" --after "$LAST_EVENT"
```

`console project`, `console agents` and `console settings` show project resolution, installed provider capabilities, and configured workspaces. `console show` shows the run lifecycle, gate results and review receipts. Add `--findings` to read the local findings record when available. `run show` reports the same lifecycle.

Factory saves the validated execution plan before invoking the implementer. `console plan` shows that snapshot for runs that recorded one.

Stopped runs, including cancelled runs, include a `stop` object in `run show`, `run audit` and `queue list`. It gives a code, a safe reason, a next step and the worktree path while the folder exists. The console shows the same information. If no patch exists, `console patch` points to the uncommitted worktree when available. Existing `queue decisions` rows include the stop when applicable. Failures alone do not create decisions, consume decision limits or send decision notifications. Older runs without evidence show `not_recorded`.

Use `console execute` with the same arguments as `run execute` to display redacted progress on stderr during execution. Ctrl-C requests cancellation, and the view reports the recorded outcome. Use `console approve` with the same arguments as `run approve` and enter the tested revision at the terminal prompt. Both commands share the workflow's permission and approval checks. See the [console design](docs/console-design.md) for the views and boundaries.

### Choose a workflow

To turn a requirement into a product plan, review an architecture decision or audit scoped code, use the [local report workflows](docs/local-reports.md). They finish at `report_ready`. The owner can inspect the evidence and explicitly create backlog tasks.

Factory orders the steps of a software change. It provides no workflow library for applications. Policies default to [`feature.v1`](workflows/feature.v1.json). To select another workflow, set its ID in the policy’s `workflow` field. Pin imports outside Git checkouts by `path`, `version` and `sha256` in the operator configuration’s `workflows` array. Use `workflow list`, `workflow show feature.v1` and `workflow check` to inspect them. Preview a candidate with `plan --policy policy.json --workflow candidate.json`. Resuming requires the exact original bytes.

### Inspect and compare workflow versions

Open **Workflows** in the local console. A definition shows prerequisites and conditions. Start
`metaphor-factory console serve --policy policy.json` to see the same execution order as
`plan --policy policy.json`, including individual gates. The ordered list includes each dependency
and stays visible on narrow screens. Run details use the recorded plan, checkpoint and gate receipts.
When only a definition survives, the console labels it separately.

To prepare a change, copy the source or export the exact bytes to a **new** path in your review checkout.
For example, in a shell with overwrite protection enabled, use

```sh
set -C
metaphor-factory workflow show feature.v1 --raw > draft.json
# Edit draft.json and give the new version a distinct ID and version.
metaphor-factory workflow edit-check feature.v1 draft.json --policy policy.json
metaphor-factory console serve --candidate draft.json --policy policy.json
```

`edit-check` uses `workflow check` validation. It prints a unified diff only for a valid change.
Omit `--policy` to check the definition alone. Open the original workflow and choose the draft under
**Compare with** to see step, limit and transition changes. Restart the console after editing the draft.
Review and commit the new file yourself. The console cannot save files or change workflow selection.
Importing an approved version still requires a separate pinned copy outside the checkout.

### Prove a bug fix

Select [`bugfix.v1`](workflows/bugfix.v1.json) and name one native gate without a baseline. Include the test paths in the allowed write scope. The following policy runs one Rust integration test.

```json
{
  "version": 1,
  "workflow": "bugfix.v1",
  "write_paths": ["src", "tests/regression.rs"],
  "timeout_seconds": 120,
  "attempts": 1,
  "remediation": {"gate_attempts": 1},
  "bugfix": {
    "test_paths": ["tests/regression.rs"],
    "gate": "regression",
    "runner": {"kind": "cargo_test", "test": "handles_empty_input"}
  },
  "gates": [{
    "name": "regression",
    "operation": {
      "kind": "native",
      "program": "cargo",
      "args": ["test", "--locked", "--test", "regression", "handles_empty_input", "--", "--exact"]
    }
  }]
}
```

The first implementation call may add only new regular test files. Factory runs the gate on the base plus that test commit. A passing test goes back for replacement within the shared `remediation.gate_attempts` budget. If the budget runs out or the provider cannot reproduce the fault, the run stops as `not_reproduced` and asks the reporter for an example. The fix call can start only after a confirmed failure. It must preserve the tests. Factory reruns the same gate on the fixed revision before the remaining gates and independent review. This workflow uses one attempt per call and does not use a separate planning call.

For Cargo, use the standard output with one named test, a matching summary and a single `Running` line that identifies the new test file. For a different native runner, use a rule such as `{"kind":"expected_text","failed":"empty input assertion failed","passed":"empty input assertion passed"}`. Choose two distinct, exact output lines that only the executed assertion can produce. A matching line must occur once and agree with the exit status. Output that looks like a setup failure, such as “not found” or “timed out”, is inconclusive for this kind of rule. Inconclusive results, including truncated output, timeouts and empty test selections, stop the run as unproven.

The final `bugfix.json` receipt and `run audit` include the base, test and fixed revisions, matched results, receipt paths and scanned report. The gate’s `reuse_on_resume` setting applies to both proofs. Approval verifies the receipts and logs. The existing DIT approval comment includes the root cause, fix and prevention.

### Refactor without changing behaviour

Select [`refactor.v1`](workflows/refactor.v1.json) for a change that preserves existing behaviour. Choose checks that exercise the affected code, including edge cases. For example, this policy asks for new integration tests before simplifying a Rust library.

```json
{
  "version": 1,
  "workflow": "refactor.v1",
  "write_paths": ["src", "tests"],
  "timeout_seconds": 120,
  "attempts": 1,
  "refactor": {
    "test_paths": ["tests"],
    "gates": ["examples"],
    "tests_first": true
  },
  "gates": [{
    "name": "examples",
    "operation": {"kind": "native", "program": "cargo", "args": ["test", "--locked"]}
  }]
}
```

The owner decides whether the area needs more tests. With `tests_first`, the first provider call can only add regular files under `test_paths` within the write scope. Factory commits them separately and runs the comparison gates on the base plus that commit. Choose gates that discover the new files. With `tests_first` omitted or false, Factory uses the original base directly. The refactor must leave protected paths, existing tests and check files unchanged. Review focuses on behaviour and architecture rules. New features are findings.

List at least one policy gate in `refactor.gates`. All comparison gates must pass on both revisions. Other policy gates still run on the final revision. Include a benchmark gate when available and let it enforce any performance budget. An optional `coverage_gate` names a separate gate to record. Factory does not calculate coverage. Each gate name must appear only once across the comparison settings.

For a native `cargo test` gate, use standard named test output. With `tests_first`, each such comparison gate must run at least one active test on the base. Factory counts passed and ignored tests by name across test binaries. When comparing documentation tests, it ignores source line numbers and keeps the item name and test mode. A lower count for a name or a newly ignored test produces a finding. Quiet output without names and truncated comparison output cannot establish the test inventory. Split large suites across gates.

Factory compares explicit Rust `pub` headers in changed files using the code index lexer. It ignores whitespace, comments and function bodies. A removed or changed declaration, including a move between files, is a critical finding. This check can flag parameter renames. It does not resolve exports, expand macros, evaluate conditional compilation or reliably compare complex syntax, enum variants or implicit trait members. For other languages or a more precise check, add `"interface_gates": ["exports"]` to `refactor` and define a native gate called `exports`. Print one deterministic signature per line on stdout. Factory compares distinct nonempty lines in any order. Keep diagnostics on stderr.

Inspect the paired outcomes, durations, test names, interface findings and receipt paths under `refactor.gates` and `refactor.interface` in `run audit`. The run also saves `refactor.json`. The gate's `reuse_on_resume` setting applies to both revisions. Approval verifies the reviewed checkpoint, receipts and logs. To accept an intentional interface change, repeat the exact critical finding summary and give a reason for that revision.

```sh
metaphor-factory run finding accept "$RUN" "$FINDING" --revision "$TESTED_COMMIT" --operator "$OPERATOR" --reason "$REASON" --confirm-finding "$SUMMARY"
```

Each step makes at most one commit. The shipped workflow disables automatic repair rounds. Use plan slices for large refactors so each slice runs its own gates and review. When tests must come first, plan the slices separately so planning does not take the first provider call.

### Choose agents for implementation and review

The optional `agents` object in an execution policy assigns a specialist to either or both positions.

```json
{
  "agents": {
    "implement": "database-engineer",
    "review": "security-engineer"
  }
}
```

```sh
metaphor-factory agent list
metaphor-factory agent show database-engineer
metaphor-factory agent check
metaphor-factory agent check candidate.json --policy policy.json
```

The [shipped definitions](agents) are strict JSON files embedded in the CLI. Each file names its group, role, responsibilities and instructions. Use the file for a similar specialist as a template. Give each agent a unique ID and a version string. Both use the provider ID syntax with a 64-byte limit. Instruction references are for documentation. Skill references also stay inactive unless the policy opts in. See [operator-approved skills and MCP tools](docs/extensions.md) for registration, pinning and a read-only code graph example.

Each capability needs a matching entry in `tool_permissions`. Implementation requires `workspace_write` within the existing write scope. Review accepts `disabled` or, when `review.mode` is `context`, `filtered_read`. A tools-disabled reviewer gets no file tools even when the policy allows them. Both modes include `CLAUDE.md` and `AGENTS.md` guidance from the commit before the change. Only an agent with `context: "patch_only"` omits it. The filtered copy excludes these files. Edits to the rules appear in the patch as untrusted data. The lower of the policy and agent timeouts applies to each specialist call. Any provider or model preference must match the policy's resolved choice. Factory rejects excess permissions and incompatible assignments before a run.

The JSON from `plan --policy` lists each reviewer's effective access under `review_access`. When a bound agent disables file access requested by the policy, Factory warns on stderr during planning, queueing, and run start. The warning identifies each assignment in effect, whether it comes from policy `agents.review`, the workflow review step's `agent`, or `routing.<tier>.agents.review` for the selected tier. It says how to let the reviewer read files, or how to keep a patch-only review.

Without a path, `agent check` validates the catalogue. With a path it checks a candidate JSON file. Supply `--policy` to check against that policy's profiles and assignments. The default uses the built-in provider IDs and `review.mode = patch_only`. A reviewer with `tool_permissions.review = filtered_read` needs a policy with `review.mode = context` and a reviewer profile that supports file tools. The Codex reviewer profile has no file tools.

To import a definition by reference, add an entry to the operator's `factory.json`. Replace each sample hash with the lowercase SHA-256 of the exact file bytes. For existing UTF-8 instructions, also supply an ID and one capability. Factory treats the whole text as operator instructions and uses workspace write for implementation or disabled tools for review.

```json
{
  "version": 1,
  "state_dir": "state",
  "agents": [
    {"path": "specialists/storage.json", "version": "2", "sha256": "<file hash>"},
    {"path": "specialists/guide.md", "version": "1", "sha256": "<file hash>",
     "id": "local-reviewer", "capability": "review"}
  ]
}
```

Paths resolve relative to the configuration file. Keep imports under operator control. Factory reads local files up to 64 KiB, verifies the pin and scans for secrets without exceptions. JSON versions must match the configured version. The execution plan, context snapshots and `run audit` record the ID, version and SHA-256. Queued work checks those identities again before dispatch.

### Route work by profile

Use [profile routing](docs/routing.md) to choose economy, balanced or quality from a change policy and the committed write scope. Preview the decision with `plan` and compare finished runs with `health profiles --month YYYY-MM`.

### Select provider versions

Without a registry, Factory uses the built-in IDs `codex` for implementation and `claude` for review. To give the installed tools other IDs, replace the built-in list with a `providers` array in the operator's `factory.json`. For example, these entries use an absolute executable for the writer and look up the reviewer on `PATH`.

```json
{
  "version": 1,
  "state_dir": "state",
  "providers": [
    {"id": "writer", "adapter": "codex", "executable": "/opt/bin/codex",
     "roles": ["implement"], "limits": {"day": {"attempts": 30}}},
    {"id": "reader", "adapter": "claude", "roles": ["review"], "model": "review-model"}
  ]
}
```

Use unique IDs of up to 128 ASCII letters, digits, dots, underscores or hyphens, starting with a letter or digit. The names `codex` and `claude` identify their respective adapters. Keep credentials in the CLI sign-in. Factory rejects unknown registry fields and values flagged by its secret scanner. Optional [limits](docs/local-audit.md#provider-limits) count only that ID's attempts and apply alongside the global limits. IDs on one adapter share its account's rate-limit pause.

The existing execution policy selects IDs in `providers.current`. See [provider fallback](docs/provider-fallback.md) to approve substitutes for outages. In this example, replace the sample versions and model names with values accepted for the installed tools.

```json
{
  "providers": {
    "current": {
      "implement": {"provider": "writer", "model": "write-model", "accepted_tool_version": "1.2.3"},
      "review": {"provider": "reader", "accepted_tool_version": "4.5.6"}
    }
  }
}
```

Each role still requires an accepted tool version and may specify `effort`. An explicit policy model wins. An omitted model uses that entry's preference, here `review-model`. Both paths use the same compatibility check and attempt history. Prefer versioned model IDs because moving aliases can change. Without policy profiles, Factory uses the built-in IDs and leaves model selection to the CLIs. Queued runs also check the selected registry entries for changes.

The two IDs must differ. The adapters must also differ unless the policy sets `providers.allow_same_adapter` to `true` and selects different models. Such reviews identify both IDs and models in the review, audit, console and pull request. This exception grants no permissions. The default profiles use Codex for implementation and Claude for review. Before opting into [Claude implementation or Codex review](docs/provider-roles.md), run the live probes and verify the permission boundaries. Operators can also [register a CLI such as OpenCode](docs/cli-adapters.md) for approved roles. Factory refuses unsupported role assignments before claiming the issue. `console agents` reports each installation's allowed roles and adapter features. Handoffs use version 1 for built-in IDs and version 2 for custom IDs. Factory validates both versions.

Test a candidate on the synthetic fixture with `metaphor-factory check-providers --policy candidate.json` before approving the policy. The check makes a provider call for each model. Explicit profiles also get an isolated compatibility check before implementation, and tool version drift holds the run. Keep the previous accepted pair in `providers.previous`. `metaphor-factory rollback-providers --policy policy.json` prints the policy with that pair active for operator review and reapproval.

Set `providers.compatibility_timeout_seconds` to allow 1 to 3600 seconds per synthetic call. The default is 120 seconds. Runs probe the installed tools each time and reuse successful checks for 15 minutes in the same state database. Changing a provider, executable, accepted tool version, model or effort requires a new check for that profile. Factory records new checks only after both profiles pass. The standalone `check-providers` command always runs both checks on a successful validation.

`run audit` and `run attempts` show the provider ID, adapter, permission profile, tool version and requested and reported model. `run attempts` also shows effort and prompt version, with `unknown` for unavailable values. A mismatch is flagged when both identifiers are available and differ.
