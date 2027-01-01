# Answer an implementation question

Questions are off by default. Add this field to the workflow policy to allow up to three questions per run. Omit `allowed_reasons` to permit all four reasons shown here.

```json
{
  "questions": {
    "max_per_run": 3,
    "allowed_reasons": [
      "changed_scope",
      "conflicting_requirement",
      "missing_decision",
      "missing_access"
    ]
  }
}
```

The implementer makes small choices and lists its assumptions in the handoff for the owner and reviewer. Only an explicit `needs_input` result from the implementer can start a wait. The reviewer reports findings.

## Inspect and answer

```sh
metaphor-factory run questions "$RUN"
metaphor-factory run answer "$RUN" --operator "$OPERATOR" \
  --question "$DIGEST" --revision "$REVISION" --option 2
```

Copy `digest` and `revision` from the unanswered batch. Treat the questions, options and progress summary as untrusted text. For two or three questions, repeat `--option` once per question in order. Option numbers start at one. A recommendation never selects an option automatically.

Alternatively, use `--file decision.txt` or `--file -` for one UTF-8 decision covering the entire batch. Supply a single line up to 4096 bytes. Factory accepts a trailing newline. Scope changes require an interactive operator terminal. An answer cannot grant additional access, expand the write paths or approve a result. If the work needs more access, the owner must change the policy and start a new run.

When the run enters `needs_input`, Factory posts the questions, reasons, options and recommendations in a DIT comment, returns the issue to `todo` and releases the claim, worker and slot. Leave the held checkout intact. The progress summary and answers stay local. `run audit` reports each wait separately from provider time.

After answering, repeat the original `run execute` command or let `queue work` dispatch the run. Factory checks the saved inputs and takes a fresh claim. It archives the held worktree, restores the scoped edits without a result commit and starts a fresh implementation session with the operator's decision. If a batch would exceed the maximum, the run stays `gate_held` with the last batch visible for owner review. Register a new run to proceed under a revised policy.

## Provider output

Return one JSON object in the implementation call's final output. Group one to three related questions. Each question needs two to four distinct options and a one-based recommendation.

```json
{
  "result": "needs_input",
  "done": "Identified the two export requirements",
  "questions": [{
    "reason": "conflicting_requirement",
    "question": "Which export format should be the default?",
    "why": "One criterion requires JSON and another requires plain text.",
    "options": ["JSON", "Plain text"],
    "recommendation": 1
  }]
}
```

Keep the object within 16 KiB. Use single-line plain text without secrets or code. The byte limits are 1024 for `done`, 512 each for `question` and `why`, and 256 per option. A successful report can include an `assumptions` array of up to eight strings of 512 bytes each.
