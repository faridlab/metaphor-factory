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

`input_tokens` counts all input, including cache reads and writes once. Factory uses the Codex input total directly. For Claude Code it adds the final result’s input, cache read and cache creation counts. If any of those three counts is missing, the attempt’s input total is null. `cached_input_tokens` shows the cache reads separately. Reasoning tokens are part of output. Factory ignores interim thinking estimates, per-model breakdowns and rate-limit events.

## Execution boundaries

- Codex implementation runs with workspace-write and its network tools disabled. Factory separately checks the worktree revision and permitted paths. It uses a dedicated writer lease and a single provider execution lock per state database.
- Claude review defaults to restricted mode with tools disabled. The default input includes scoped guidance, the patch and the validated handoff. Only an operator command can create an approval receipt for the exact Git revision and policy.
- The provider adapters forward their specific CLI authentication settings and the host settings needed to locate and run the CLIs. Unrelated project variables and the other provider's credential variables stay outside these processes. Native, Orcargo, and Metaphor completion checks inherit a basic host environment. Additional names are declared separately for each check. Names resembling credentials are withheld even when requested.
- Factory consumes native checks and read-only Orcargo health or readiness checks. A project release or production operation follows its existing owner-controlled procedure.

## Review permissions and evidence

Keep `review.mode` unset or use `patch_only` for sensitive projects. Set it to `context` to let the reviewer inspect a temporary copy in the run’s artifact directory. Factory reads regular UTF-8 text blobs up to 8 MiB from the tested commit. It skips symlinks, Git links, ignored files, Git metadata, agent instructions, sensitive filenames and files flagged by the secret scanner. For recognized source extensions, words such as `token` or `password` in a path are allowed. The content scan and explicit exclusions such as `.env` and `.ssh` still apply. The copy uses no secret exceptions. These filters cannot recognize every credential. The separately scanned patch still includes all changes.

In context mode Factory starts Claude Code in that directory with no additional working directories. It checks the CLI help before implementation and before each review call. Missing options or missing documentation of file confinement hold the run.

- `--restricted` confines file tools to the working directories and ignores user, project and local settings. `--tools Read,Grep,Glob` omits shell, write and web tools. `--permission-mode dontAsk` denies operations that would prompt.
- `--safe-mode` disables customizations including automatic instructions, installed plugins and user and project hooks. `--disable-slash-commands` disables skills and commands. Factory omits repository guidance from the context prompt and treats repository content as untrusted.
- `--strict-mcp-config` excludes configured MCP servers. Factory supplies no MCP configuration, uses `--no-chrome` and `--no-session-persistence`, and rejects unexpected tools or MCP servers reported at startup.

The trusted CLI runs on the host with provider authentication and network access. Admin-managed settings and managed plugin hooks can still apply. File confinement depends on the CLI. Read-only file and directory permissions add write protection. They do not sandbox the host process or stop its owner from changing permissions. Factory removes the copy after success, failure or cancellation.

Each context prompt and the `omitted` field in `review-files.json` give the total number of withheld tracked paths and list up to 64 paths with reasons, capped at 8 KiB of compact JSON. Factory redacts paths that trigger the secret scanner or contain control characters. An omitted file exists in the tested revision even though the reviewer cannot open it in the copy.

The `attempts` field in `review-files.json` lists paths relative to the copy for successful `Read` calls by attempt. Factory matches tool calls to results. Search matches alone do not count as opened files. A reported edit or command attempt is recorded and fails the review.

Both modes budget 256 KiB for the complete prompt. If the patch needs multiple calls, `review_pass` events identify each file group and the final synthesis. All group findings count toward approval. The final pass combines the summaries and can add cross-file findings. An oversized file or synthesis holds the run. A failed call stops review without an approval receipt.

## Verification

The locked Rust suite covers foreign paths, stale revisions, failed gates, subprocess cancellation, output redaction and the audit allowlist. The audit output was also verified against approved Reelay × Etalase and Serpa runs. Both contain two completed attempts and one matching approval receipt.

Gate receipts record the redacted command, policy digest, start and finish in Unix milliseconds, elapsed milliseconds, and the failure reason when applicable. Each receipt references a private local log beside it. The log retains bounded excerpts of stdout and stderr. The console shows the last lines on failure. The runner masks recognized secret patterns and values of variables with credential-like names. Keep sensitive values out of gate arguments and output. Gate logs and local paths remain outside the audit export.

The independent check assessment compares the approved base and tested revision and records its output in `check-assessment.json`. It lists changed existing test files and paths outside its supported coverage. Rust, TypeScript, PHP, snapshots, and selected check configuration are covered by source-pattern checks. Factory applies the same approval threshold to independent findings and provider findings. A possibly discarded error is a nit because its patterns also match ordinary code. It blocks approval only when `review.blocking_severity` is `nit`. Factory compares test names within each file and flags moves out of recognized test paths. A single missing name paired with a single new name is reported as a possible rename. Declaration counts still cover tests whose names Factory cannot read.

Factory checks the size of `review-details.json` after adding independent findings, IDs and formatting. If the result exceeds 256 KiB, Factory refuses the review before recording it. The console and replacement runs use the same limit.

Pattern checks can flag intentional snapshot updates, option defaults that cannot hide an error, and scope changes that legitimately retire assertions. They can miss semantic changes such as substituting a weaker argument while retaining the same assertion, or raising a smaller timeout in a file with a larger one. Deleted-file and removed-line locations refer to the base revision.


Record an owner decision with `run finding accept <run> <finding> --revision <sha> --operator <name> --reason <reason>`, or use `reject` for an inapplicable finding. Repeat a critical finding's summary with `--confirm-finding`. A decision applies to the exact review, revision and policy. Audit includes the reason and disposition. DIT approval evidence lists accepted findings by severity. Keep private material out of reasons. Use a separate DIT task for an accepted risk that needs follow-up.

## Context snapshots

`implementation-context.json` and `review-context.json` use version 2. The SHA-256 `context_hash` covers the exact prompt bytes of an implementation. For a review it covers the assembled text before Factory adds the patch and the list of omitted files. The snapshot records the Git revision, instruction blobs, selected files in prompt order, layer sizes including headings, and exclusion reasons. It contains no file bodies. A repair has its own snapshot under `round-N`.

Set `context.budget_bytes` in the policy to an integer from 0 to 262144. An empty `context` object enables 65536 bytes. An absent object or zero disables selection. Factory still hashes the original policy bytes. Required text takes priority over optional files within the 256 KiB prompt limit. The task layer includes previous findings and baseline results when supplied. Repairs drop whole files from the end to make room for the patch and gate output. If required text alone exceeds the limit, the run stops.

Factory reads optional files from the approved Git tree. The prompt marks file bodies and the path list as untrusted data. The snapshot separates three outcomes.

- `selected` records files included in full, with their ranks, reasons, Git blobs and byte counts.
- `listed` gives a ranked path and reason for each additional file the implementer can open in the checkout. It contains no file content. Files over 64 KiB and files that do not fit in full can appear here. The list uses at most one eighth of the available allowance, capped at 4 KiB, including its heading. The `paths` layer reports its actual size. Repairs can move files from full content to this list.
- `excluded` records filtered entries and candidates that fit in neither form. The selector can miss relevant files. It does not inventory unrelated files in the snapshot.

Task paths and file names take priority, including explicitly named documents. Other source and test files come before documents. Within each group, Factory reserves shares for related files (50%), linked decisions (20%), handoffs (15%) and recent changes (15%), then fills spare room in rank order. Exact identifiers, matching file names, module references and test names carry more weight than general word overlap. The score counts at most five distinct identifiers and four shared prose terms. Matching a word does not establish a dependency.

Factory looks back at most 32 first-parent commits, excluding the root. It counts commits shared with named files or, when none are named, the top three related code candidates. Changes touching over 100 paths do not count toward this signal. The five most recent changes also supply candidates. Renames count as separate paths. Factory prefers the most recently changed handoff in that window and breaks ties by path. If none changed in the window, it falls back to path order.

Both forms exclude non-regular entries, unsafe paths, binary data, recognized generated and lock files, environment and key files, and content flagged by the secret scanner. Secret exceptions do not grant access to optional files. For large files, ranking uses the first 64 KiB through the next line ending. Factory checks the remaining content before listing a path. It excludes files if a scan chunk needs more than another 1 MiB to reach a line ending.

For the first eligible named file, Factory gives `dit code users` 500 ms. The `dit_code` field records the outcome and only reports paths independently confirmed by a reference in the base tree. The index cannot change the ranking or hash. A preview uses the supplied task and policy. An actual run can have a different prompt if it includes a brief, previous findings, baseline results or repair instructions.

The ignored `replay_context_from_parents` test reads a JSON array from the file named by `FACTORY_CONTEXT_REPLAY`. Each object has a `commit` and the original `task` text. Run with `--ignored --nocapture` to see per-case paths and totals. Selection runs at each first parent before examining the diff. The report counts only changed paths that existed at that parent and separates full files, listed paths and misses. The replay measures coverage without a pass threshold. Ordinary fixture tests check the ranking signals and exclusions.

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
