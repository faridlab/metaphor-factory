# Local audit and permissions

Use the read-only audit command with the same configuration as the run.

```sh
umask 077
metaphor-factory --config "$CONFIG" run audit "$RUN" > "$AUDIT_FILE"
```

The export identifies the run and DIT reference. It includes attempt roles, outcomes, timestamps, elapsed seconds and event counts. It includes the tested Git revision, environment name, policy digest, count of review findings and the recorded approval timestamp. These fields are read in one SQLite snapshot. Durations are based on the recorded wall-clock timestamps. Missing token, cost and quota values are JSON `null`.

The allowlist excludes prompts, provider output, findings text, local checkout and artifact paths, environment variable values and operator aliases. The operator identity remains in the local approval record. Treat a tracker name, environment, or Git revision as internal project metadata when sharing the export.

## Progress and usage

Run `console follow <run> --after <id>` with the last displayed event ID to resume. IDs are shared across runs, so gaps are normal. Each attempt keeps up to 768 events with summaries of at most 256 bytes. The runner combines consecutive identical provider updates and stops recording routine progress after 253 entries to leave space for completion and checks. Gate and approval events remain in the timeline when a workflow resumes. They do not change the original attempt counts. Treat progress as untrusted status information. Use the review and gate receipts to verify outcomes.

Run `console usage` to total the fields providers reported across attempts, including failures and cancellations. The groups cover runs, tracker and issue numbers, projects, providers and UTC weeks starting on Monday. Match the project ID to the one in `run audit`. It hashes the source root, so moving the repository changes the ID. A total can be partial when providers omit fields. Each field stays null until a provider supplies it. Claude Code’s USD cost is an estimate. Factory does not infer quota.

`input_tokens` counts all input, including cache reads and writes once. Factory uses the Codex input total directly. For Claude Code it adds the final result’s input, cache read and cache creation counts. If any of those three counts is missing, the attempt’s input total is null. `cached_input_tokens` shows the cache reads separately. Reasoning tokens are part of output. Factory ignores interim thinking estimates and per-model breakdowns. Rate-limit events carry no token or price information.

## Provider limits

Put optional resource limits in the operator's `factory.json`, alongside `state_dir`. For example, merge this object into that file.

```json
{
  "limits": {
    "run":     {"attempts": 6, "wall_seconds": 1800},
    "issue":   {"tokens": 500000, "attempts": 12},
    "project": {"cost_usd": 50, "wall_seconds": 14400},
    "day":     {"attempts": 40, "tokens": 2000000, "cost_usd": 25}
  }
}
```

Each scope accepts any combination of the four fields. Omit a field to leave it unrestricted. Zero blocks new calls. Use nonnegative integers except for `cost_usd`, which accepts fractional dollars. The operator controls the configuration and SQLite state. Keep both outside agent-writable directories. Use the same configuration and state for direct runs, queue workers and scheduled passes. Restart watching workers after a configuration change. A worker loads its limits once and never consults the agent's checkout for them.

The approved workflow policy still sets `timeout_seconds`, retries through `attempts`, and gate repairs through `remediation.gate_attempts`. Those settings depend on the task. A shared allowance must cover different policies, including successive runs on the same issue. Changing an operator limit leaves the policy digest intact. The worker's `--jobs` and repository writer lease still bound simultaneous work.

- A run covers all its provider attempts, including retries, repairs and independent review. With limits enabled, uncached synthetic model calls made by the workflow count too. Local installation and sign-in probes consume no attempt. Standalone `check-providers` runs outside a workflow and has no run or state database.
- An issue combines the tracker name and issue number across runs. A project uses the same hashed source root as `console usage`. These scopes cover retained local history. Attempts from before project telemetry have no project key.
- A day spans local midnight to the next local midnight on the runner. Attempts, tokens and prices belong to the start day. Wall time sums provider elapsed seconds, including active attempts, with only the portion since midnight counted for the day. Parallel calls each contribute time.
- Tokens are input plus output. Only reported USD prices count. An incomplete total is a lower bound. Factory reports missing data in `run audit` and `console show`. Set attempts and time as fallbacks for providers that omit usage.

Immediately before dispatch, Factory checks the recorded totals and reserves the attempt in a single SQLite transaction. A process that could not start releases its slot. A running call may finish even if a total crosses a threshold. The existing per-call timeout still applies. Token and price limits can only block the next call once usage is known.

A refusal creates no attempt. Inspect `queue decisions` and `run audit <id>` for the scope, amount used and threshold. A held workflow returns the issue to `todo` and stays `gate_held` until an operator acts. To raise one configured threshold for a single run, use an interactive operator terminal and confirm the run ID.

```sh
metaphor-factory --config "$CONFIG" run raise-limit "$RUN" \
  --scope day --metric attempts --value 44 \
  --operator "$USER" --reason "Allow a fresh implementation and review"
```

The value is an absolute ceiling. Usage still counts toward everyone else's totals. The local record includes the operator, timestamp, old and new values and reason. The audit export omits the operator alias. Keep sensitive data out of reasons. To retry without a raise, for example after midnight, use `run release-limit <id>`. These commands refuse piped input and known agent or CI environments.

Releasing a hold allows the next queue pass or direct execution to start again from the approved base. Allow enough for a full dispatch. Earlier attempts still count. Factory preserves unfinished work and evidence in a private `run-<id>-held-*` directory under the state directory. These archives require manual retention review.

Structured provider rejections start a shared pause of 5 seconds. Repeated rejections double the pause up to 300 seconds. A successful call after expiry resets it. A new queue pass defers work until the deadline without sleeping under a claim or writer lock. A workflow already dispatched when the rejection arrives needs explicit release. Model messages, stderr and allowance warnings cannot set a deadline.

## Execution boundaries

- Codex implementation runs with workspace-write and its network tools disabled. Factory separately checks the worktree revision and permitted paths. It uses a dedicated writer lease and a single provider execution lock per state database.
- Claude review uses its restricted mode with tools disabled. Its input is the scoped guidance, patch and validated handoff. Only an operator command can create an approval receipt for the exact Git revision and policy.
- The provider adapters forward their specific CLI authentication settings and the host settings needed to locate and run the CLIs. Unrelated project variables and the other provider's credential variables stay outside these processes. Native, Orcargo, and Metaphor completion checks inherit a basic host environment. Additional names are declared separately for each check. Names resembling credentials are withheld even when requested.
- Factory consumes native checks and read-only Orcargo health or readiness checks. A project release or production operation follows its existing owner-controlled procedure.

## Verification

The locked Rust suite covers foreign paths, stale revisions, failed gates, subprocess cancellation, output redaction and the audit allowlist. The audit output was also verified against approved Reelay × Etalase and Serpa runs. Both contain two completed attempts and one matching approval receipt.

Gate receipts record the redacted command, policy digest, start and finish in Unix milliseconds, elapsed milliseconds, and the failure reason when applicable. Each receipt references a private local log beside it. The log retains bounded excerpts of stdout and stderr. The console shows the last lines on failure. The runner masks recognized secret patterns and values of variables with credential-like names. Keep sensitive values out of gate arguments and output. Gate logs and local paths remain outside the audit export.

The independent check assessment compares the approved base and tested revision and records its output in `check-assessment.json`. It lists changed existing test files and paths outside its supported coverage. Rust, TypeScript, PHP, snapshots, and selected check configuration are covered by source-pattern checks. Factory applies the same approval threshold to independent findings and provider findings. A possibly discarded error is a nit because its patterns also match ordinary code. It blocks approval only when `review.blocking_severity` is `nit`. Factory compares test names within each file and flags moves out of recognized test paths. A single missing name paired with a single new name is reported as a possible rename. Declaration counts still cover tests whose names Factory cannot read.

Factory checks the size of `review-details.json` after adding independent findings, IDs and formatting. If the result exceeds 256 KiB, Factory refuses the review before recording it. The console and replacement runs use the same limit.

Pattern checks can flag intentional snapshot updates, option defaults that cannot hide an error, and scope changes that legitimately retire assertions. They can miss semantic changes such as substituting a weaker argument while retaining the same assertion, or raising a smaller timeout in a file with a larger one. Deleted-file and removed-line locations refer to the base revision.


Record an owner decision with `run finding accept <run> <finding> --revision <sha> --operator <name> --reason <reason>`, or use `reject` for an inapplicable finding. Repeat a critical finding's summary with `--confirm-finding`. A decision applies to the exact review, revision and policy. Audit includes the reason and disposition. DIT approval evidence lists accepted findings by severity. Keep private material out of reasons. Use a separate DIT task for an accepted risk that needs follow-up.

## Gate repairs

With repairs enabled, each attempt has a round number recorded before the provider starts. Provider retries keep that number. The review belongs to the last passing round. The run retains its approved base throughout, so review and `console patch` cover the complete change. An interrupted implementation or verification still requires [operator recovery](recovery.md). Recovery never replays a round.

Local DIT claims expire after the time set in the tracker, 15 minutes by default. The runner checks ownership before each paid call and before recording the final result. It renews a stale claim only when the same actor still owns the same issue in `in_progress`. It holds the checkout mutation lock while reading the claim, calling `dit claim <issue> --renew` as that actor and confirming the claim is live. A missing claim, takeover or status change stops the run. The runner never takes the issue back from another actor.

Each `round-N` directory holds the committed revision and changed files in `changes.json`, the cumulative `changes.patch`, a check assessment against the base, and separate receipts and logs for the gates that ran. Repairs also record the assessment since the previous commit. If a repair touches a protected path, `protected-path.json` identifies it. Only the final passing receipts enter the handoff.

The repair guard checks both sides of renames, existing tests and snapshots, recognized check configuration and weakening signals. It also protects a project-local execution policy and directly named gate programs and scripts. Indirect commands and tests outside the assessment's coverage may escape detection. Task text and general write scope cannot grant an exception.

For Rust source files outside test paths, a repair may change production code above a single line containing exactly `#[cfg(test)]` at column zero. Everything from that line to the end of the file, including any directly attached attributes and comments above it, must remain byte-identical. The guard compares the repair with both the previous commit and the approved base. Any earlier test marker, ambiguous layout or new weakening signal stops the repair. The guard also holds changes to lines containing block comment delimiters, `macro_rules`, `#![`, `cfg`, raw string starts or an odd number of unescaped double quotes. It ignores the character literal `'"'`. Blank lines do not detach attributes. If the last nonblank line above the protected section changes, both the old and new lines, when present, must end in `}` or `;`. Review receipts still list changes to files containing unit tests.

The implementer receives at most the first and last 4 KiB of redacted gate output, marked as untrusted. The entire prompt must fit the existing 256 KiB limit. A repair with no edits gets an empty commit so the gates can run again. The runner holds if consecutive failures have the same gate name, exit code, normalized redacted log and byte-identical cumulative patch. It ignores receipt timestamps and elapsed time. In the log it masks integer `duration_ms=N` fields and durations in seconds or milliseconds after `failed in`, `finished in` or `completed in`. Line numbers, expected values, other numbers and the patch stay unchanged.

## Secret checks

Factory checks the full Git patch before saving a repair patch or sending it for review. That includes removed lines and nearby unchanged lines. It checks provider prompts, reviewer text, gate commands and output, DIT comments and pull request text. Before a push it checks each commit from the run, including changes a repair later undid. A match stops the operation. A failed workflow can still post its standard failure notice to DIT.

The built-in check needs no external program. It looks for provider tokens, private key headers, bearer credentials, literal credential assignments and product tokens. Product patterns cover Metaphor, Reelay, Etalase, Serpa and the generic product prefix with a live, test, PAT, token or key label. This check can miss unfamiliar formats, encoded data and secrets split across lines. Gate output still goes through the existing redactor. Overlong diagnostic lines are discarded.

A finding gives the file or stream, line, rule and fingerprint. Factory uses HMAC-SHA-256 with a random private key in the state directory so someone with only a fingerprint cannot check guesses for a short secret. Keep `secret-scan.key` private and outside the repository. Losing it invalidates previous exceptions.

For a **reviewed, public test value**, put the reported fingerprint in the top-level policy field below and start a new run with that policy. Replace the example fingerprint and date. Never put the value in the reason.

```json
{
  "secret_exceptions": [{
    "fingerprint": "0000000000000000000000000000000000000000000000000000000000000000",
    "reason": "Public example used in the client tutorial",
    "expires": "2027-03-31"
  }]
}
```

Each fingerprint must be unique. The exception lasts through the end of the given UTC date. After that, the same value stops the run again. A private key header cannot identify a single key, so it always stops the run. Commands without the execution policy, including DIT publication, grant no exceptions.

If the runner already has a maintained scanner, add it as an ordinary native gate in the policy's `gates` array. For example, a runner with Gitleaks can use the following entry. The command must return a failure status for findings and keep values out of its output. Factory does not install it.

```json
{
  "name": "Check the checkout for secrets",
  "operation": {
    "kind": "native",
    "program": "gitleaks",
    "args": ["dir", "--redact", "--no-banner", "."]
  }
}
```

A match in a reviewer response or during the pre-push commit check may mean a provider already saw the value. Factory saves a private `secret-incident.json` in the run's artifact directory. Revoke the old credential, check its use, issue a replacement and update affected services. Request removal of exposed copies, including provider records. The local worktree and Git history can still contain the original value. Remove it from all affected commits, verify revocation and start a clean run.
