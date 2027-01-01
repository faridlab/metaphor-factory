# Approve a technical plan before implementation

Omit `planning` for small tasks that can go straight to implementation. With the section present, Factory runs one planning call after any baseline gates and before the first implementation attempt. The `plan --policy` preview shows this step and its approval rules.

The [example policy](planning-policy.json) asks for a decision when the plan estimates more than 150 changed lines or names a file under either sensitive prefix.

```json
{
  "planning": {
    "above_lines": 150,
    "paths": ["migrations", "src/auth"]
  }
}
```

Use `"planning": {"always": true}` to review every plan. With `"planning": {}`, only open questions require a decision. Any matching rule or open question pauses the run.

The size is the planner's **estimate** of additions plus deletions. Use named paths for a reliable match against proposed files. These are literal repository-relative prefixes like `write_paths`. For example, `src/auth` matches `src/auth/login.rs` and excludes `src/author.rs`. Globs are invalid. A planner can omit a file. Keep the actual write boundary in `write_paths`.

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
