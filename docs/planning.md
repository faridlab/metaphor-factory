# Approve a technical plan before implementation

In the default workflow, omit `planning` for small tasks that can go straight to implementation. A custom workflow can also have an unconditional `plan` step. When the step is active, Factory runs one planning call after any baseline gates and before the first implementation attempt. The `plan --policy` preview shows this step and its approval rules.

The [example policy](planning-policy.json) asks for a decision when the plan estimates more than 150 changed lines or names a file under either sensitive prefix.

```json
{
  "planning": {
    "above_lines": 150,
    "paths": ["migrations", "src/auth"]
  }
}
```

Use `"planning": {"always": true}` to review every plan. With `"planning": {}` and no size target, only open questions require a decision. Any matching rule or open question pauses the run.

The size is the planner's **estimate** of additions plus deletions. Use named paths for a reliable match against proposed files. These are literal repository-relative prefixes like `write_paths`. For example, `src/auth` matches `src/auth/login.rs` and excludes `src/author.rs`. Globs are invalid. A planner can omit a file. Keep the actual write boundary in `write_paths`.

## Ask only for the agreed topics

Add `planning.topics` to the policy. An empty object enables the rule with just the built-in checks and the planner's claims. Use literal path prefixes to cover project-specific files.

```json
{
  "planning": {
    "topics": {
      "money": ["src/billing"],
      "personal_data": ["src/customers"]
    }
  }
}
```

The plan waits if it touches any of the five topics or the planner has an open question. You can still add `always`, `above_lines` or `paths` under `planning` to ask in more cases. Slices and exceeding the size target alone no longer require a plan decision. Omit `topics` to keep the original rules.

Each topic accepts the same prefixes as `planning.paths`. Factory checks files at or below those prefixes and applies the following checks even when the planner claims no topics. It splits words at punctuation and folder boundaries, between letters and digits, at changes from lower to upper case, and before a capitalized word following an acronym. It then compares whole words ignoring ASCII case. For example, `login2.ts` and `JWTAuth.java` match sign-in, while `Author.java` does not.

| Topic | What Factory finds without topic prefixes |
| --- | --- |
| `database` | Files under `migrations.paths`, the word `migration` or `migrations` anywhere in a path, a folder named `migrate`, files ending in `.sql`, and files named `schema.prisma` or `schema.rb` |
| `money` | Only what the planner reports about handling money |
| `sign_in` | The words `auth`, `authentication`, `authorization`, `oauth`, `oidc`, `login`, `signin`, `permission`, `password` or `credential`, the plurals of the last three, or consecutive words `sign` and `in` |
| `personal_data` | Only what the planner reports about handling personal data |
| `contract` | Files ending in `.proto`, `.graphql`, `.graphqls`, `.avsc`, `.thrift` or `.wsdl`, plus `.json`, `.yaml` or `.yml` files whose file name contains `openapi`, `swagger`, `asyncapi` or the consecutive words `open api` or `async api`. Examples include `OpenAPI.yaml`, `open-api.yml` and `AsyncAPI.yaml`. |

**Money or personal data in ordinary code outside configured paths is found only if the planner says so.** `plan --policy` lists gaps in `planning_warnings` and prints each warning on standard error. Factory does not infer topics from the task text or the plan's prose.

The planner must return a `topics` list, for example `[{"topic":"money","files":["src/billing/total.rs"]}]`, or `[]` for none. Each topic appears at most once with at least one file from the plan. Factory adds its own matches before calculating the plan digest. Check the topics and files in `console show` before deciding.

After implementation and every repair, Factory checks all changed paths since the base, including both names of a moved file. An approved topic covers other files of that topic. The reviewer still sees unplanned files. Dependency review and changes to public interfaces keep their own separate decisions.

A new topic stops the run with `plan_topic` before checks or review of that revision. Inspect the kept worktree. If you want the change, register a new run for the same issue with the rule enabled.

```sh
metaphor-factory run register --tracker "$TRACKER" --issue "$ISSUE"
```

Factory carries the held topics into the new plan using its planned files, even if the planner misses them again. The plan waits for your decision. If you do not want the change, correct the task or narrow `write_paths` first. Earlier holds for the same issue still appear in the new plan.

## Decide a plan

```sh
metaphor-factory queue decisions
metaphor-factory console show "$RUN"
metaphor-factory console approve "$RUN" --revision "$BASE_COMMIT" \
  --plan "$PLAN_DIGEST" --operator "$OPERATOR"
```

A pending plan appears as a `question` with status `gate_held`. Factory returns the issue to `todo` and releases the slot, repository lease and worker. Read the untrusted plan in `console show` and check the base, policy and plan digest. The console asks you to type the plan digest. The same flags work with `run approve` without that prompt.

Approval accepts the plan as written, including any open questions. If the task needs clarification or a different approach, add `--reject` to cancel this run, update the brief and register a new run. Factory records the operator and time locally. `run audit` exports the decision and digests without the operator or plan text.

After approval, repeat the original direct execution command or let the next queue pass dispatch the run. Factory archives the held checkout and evidence under `run-<id>-held-*` in the state directory and starts from the base again. It rechecks the stored plan and its SHA-256 digest, base revision, policy digest and planning context. Changed inputs or a changed plan require a fresh run and a new decision when required by policy. A queue resume cannot grant approval. Approval of the tested revision remains a separate step.

## What the providers see

Planning uses the Claude reviewer with tools disabled, even for a context review. The call counts toward provider limits. Factory supplies the task and bounded context from the base revision. Set `context` to include selected project files. Factory scans the prompt and checks the returned JSON and decoded strings for secrets.

The answer must be one JSON object of at most 32 KiB. It contains an `approach` of up to 4096 bytes, 1–64 unique normalized `files` of up to 512 bytes each, and a nonnegative integer `estimated_lines`. The four lists `reused_code`, `risks`, `test_plan` and `open_questions` each allow up to 16 strings of 1024 bytes each. At least one test is required. Invalid paths, symlinks and out-of-scope files stop execution before implementation.

Factory passes the validated plan to implementation and review as untrusted data. It compares the actual Git changes against the exact file list and tells the reviewer which files were absent from the plan. The reviewer also checks departures in approach and tests. The plan cannot authorize a wider scope, waive a gate or grant approval.

## Set a review target and a hard limit

No size is a proven limit. Choose numbers that suit your reviewers. This example uses both controls.

```json
{
  "planning": {},
  "change_size": {
    "target": { "lines": 200, "files": 5 },
    "limit": { "lines": 500, "files": 12 }
  }
}
```

Omit `change_size` to keep the existing workflow. Either control can stand alone. Within each, omit a dimension to leave it unbounded. A value exactly at the threshold passes. The target guides the planner in any workflow with an active `plan` step. Without that step, a target alone produces only the result size report. The limit applies to actual changes even without planning. The existing `planning.above_lines` rule still applies independently.

`run audit` and `console show` report the latest revision's size. Factory counts Git additions plus deletions from the approved base through all repairs. It uses Myers diff with the indent heuristic, rename detection, external diffs and text conversion disabled. Moving a file counts as deletion and addition. Binary files contribute a file and zero lines and appear in the binary list.

Generated files and lockfiles have separate line counts, file counts and paths outside the thresholds. Factory reuses the context selector's filename and directory rules, including `*.lock`, `package-lock.json`, `generated/` and `*.gen.*`. It checks existing generated headers and tracked `linguist-generated` or `linguist-generated=true` attributes at the **base** revision. Adding a header or changing attributes in the proposed patch cannot exempt that change. Exclusions affect size only. All files still go through the normal scope, safety and review checks.

If either limit is exceeded, the final review has a blocking `change-size` finding. The run waits in `changes_required`. Inspect the counts and the five largest counted files. Consider splitting the task. The runner never sends this finding to the implementer for repair.

To make an exception, accept the finding on the exact tested revision and explain why. For example, after reviewing a mechanical change, an operator might run

```sh
metaphor-factory run finding accept "$RUN" change-size \
  --revision "$TESTED" --operator "$OPERATOR" \
  --reason "Reviewed the repeated call-site updates and checked the migration test"
```

Rejecting the finding cannot waive the limit. Acceptance records the operator, reason, time, revision and policy. All other findings, gates and the separate revision approval still apply.

## Plan an ordered series

Above the target, the planner should propose several independently usable slices. Start with one observable path through the system. An estimate over target without slices produces a plan finding. By default, both a sliced plan and an estimate over target wait for owner approval. With `planning.topics`, use the [topic rules](#ask-only-for-the-agreed-topics) instead.

A planner can add a `slices` array to the normal plan. For a task without separate checkboxes, the array might look like this.

```json
[
  {
    "title": "Display a result",
    "criteria": ["task"],
    "files": ["src/main.rs", "tests/display.rs"],
    "estimated_lines": 120,
    "behaviour": "The reader sees the result on the terminal",
    "test_plan": ["Run the display test with a sample input"],
    "after": null
  },
  {
    "title": "Export the result",
    "criteria": ["task"],
    "files": ["src/main.rs", "tests/export.rs"],
    "estimated_lines": 90,
    "behaviour": "The reader can save the same result as CSV",
    "test_plan": ["Compare the exported CSV with the displayed result"],
    "after": 1
  }
]
```

Use at least two slices. Each needs a title, observable behaviour, checks, an estimated line count and expected files from the overall plan. The file count follows from that list. The first has no predecessor. Every later `after` names the immediately preceding slice by its one-based position. This gives one order with no cycles. Factory rejects obvious layer-only descriptions such as “create a database table”. When reviewing the plan, check that the first slice demonstrates working behaviour.

Use the criterion IDs supplied in the prompt. With `review.require_criteria`, they come from the DIT snapshot. Otherwise Factory reads the task's acceptance checkboxes, falling back to the single ID `task`. Each slice needs at least one ID and every ID must appear. IDs can repeat across slices. Each run receives its own slice, criteria and checks. Configured gates still run in full. Required DIT evidence covers the selected IDs, and approval still checks the complete DIT snapshot for changes.

## Continue or stop after integration

1. If the plan waits for approval, approve it and dispatch the original run again. Otherwise the run continues automatically. This implements only the first slice. Review and approve its tested revision. Leave off `--complete-issue` until the final slice. Pull request completion also waits for the final slice.
2. Integrate the approved commit. Update the source checkout on the policy's integration target, or on the original branch if there is no integration policy. The branch must contain the exact approved commit. A published branch or open pull request alone is insufficient. Squash and rebase merges that discard the approved commit cannot be verified this way.
3. At the checkpoint, choose one command.

```sh
metaphor-factory run next-slice "$RUN" --base "$(git rev-parse HEAD)"
# Or end the series here
metaphor-factory run stop-series "$RUN"
```

If a squash merge or rebase replaced the approved commit, Factory cannot recognise the slice as integrated. Both commands require that exact commit in the target history. First check that the local target branch is up to date. If the commit is still missing, review the integrated result against the original plan and register a fresh run on the updated target for only the remaining work. Leave the old series in the audit history.

Run the first command from the updated source checkout. It registers one linked run and prints its ID. Return the same DIT issue to pickable `todo` for the next dispatch. Use the new run ID and updated base with the usual `run execute` or `queue enqueue` command. Keep the task, policy, project, scope and environment unchanged. Factory reuses the original plan and runs the checks and review again. There is no automatic continuation.

Stopping records the stop and prints the remaining titles. It leaves integrated commits in place and prevents another slice from being registered. `run audit` shows each run's position, series root and preceding run. Inspect the original plan with `console show` on the root run for the remaining details.
