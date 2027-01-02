# Local audit and permissions

Use the read-only audit command with the same configuration as the run.

```sh
umask 077
metaphor-factory --config "$CONFIG" run audit "$RUN" > "$AUDIT_FILE"
```

The export identifies the run and DIT reference. It includes attempt roles, outcomes, timestamps, elapsed seconds and event counts. It includes the tested Git revision, environment name, policy digest, count of review findings and the recorded approval timestamp. These fields are read in one SQLite snapshot. Durations are based on the recorded wall-clock timestamps. Missing token, cost and quota values are JSON `null`.

The allowlist excludes prompts, provider output, findings text, local checkout and artifact paths, environment variable values and operator aliases. The operator identity remains in the local approval record. Treat a tracker name, environment, or Git revision as internal project metadata when sharing the export.

With [`planning.topics`](planning.md#ask-only-for-the-agreed-topics), a plan waits for a topic, an open question or an extra policy rule. A new topic in the actual change stops the run with code `plan_topic`. The implementation event `plan_topic_held` records just the topic names for the next plan on that issue.

A `workspace_rules` hold happens before the claim. Check the queue event for unreadable guidance or a fully protected write scope. A `workspace_protected` stop during a run identifies a protected path in a plan or change. See [workspace rules](workspaces.md#set-workspace-rules) for recovery.

## Progress and usage

See [spending and time estimates](spending.md) for local daily totals, budgets and ranges based on earlier runs.

`run execute` and `run resume` print new steps on standard error while they work. Standard output still contains the JSON result. The display polls about every 200 ms. It shows gate starts, results and elapsed times, resource waits, pending slot cleanup, provider attempts and requests for approval. A round appears only when recorded. Attempt times use whole seconds. Gate times come from check receipts. Skipped and reused checks have no new run time. A slow or disconnected reader may miss lines.

`console follow <run>` and `console execute` show the steps alongside the numbered event history, including the usual provider activity and usage rows. Attempt lines come from the attempts table and have no event ID. `console execute` replays earlier events for the run before showing new ones. Short progress lines include the configured gate names and omit provider activity, file paths from provider events, command output and stop details. If slot cleanup fails, a separate diagnostic on standard error gives the full error. `queue work` and report generation have no new standard error display.

`baseline_started` and `baseline_finished` mark checks on the approved base. During these checks `run show` adds `"step":"baseline"` to an implementing run and the console shows `implementing (baseline)`. Recovery still uses the recorded status. Attempt zero covers up to 256 steps before the first provider attempt.

Run `console follow <run> --after <id>` with the last displayed event ID to resume. IDs are shared across runs, so gaps are normal. Each attempt keeps up to 768 events with summaries of at most 256 bytes. The runner combines consecutive identical provider updates and stops recording routine progress after 253 entries to leave space for completion and checks. Gate and approval events remain in the timeline when a workflow resumes. They do not change the original attempt counts. Treat progress as untrusted status information. Use the review and gate receipts to verify outcomes.

Run `console usage` to total the fields providers reported across attempts, including failures and cancellations. The groups cover runs, tracker and issue numbers, projects, providers and UTC weeks starting on Monday. Match the project ID to the one in `run audit`. It hashes the source root, so moving the repository changes the ID. A total can be partial when providers omit fields. Each field stays null until a provider supplies it. Claude Code’s USD cost is an estimate. Factory does not infer quota.

Beside `cost`, `run audit` and each `console usage` group show `without_cost`, the number of started calls with no known cost. This includes calls that reported tokens only and calls that reported no usage. Calls marked `not_started` are excluded. `cost_complete` is true when `without_cost` is zero, including for a run with no calls.

`input_tokens` counts all input, including cache reads and writes once. Factory uses the Codex input total directly. For Claude Code it adds the final result’s input, cache read and cache creation counts. If any of those three counts is missing, the attempt’s input total is null. `cached_input_tokens` shows the cache reads separately. Reasoning tokens are part of output. Factory ignores interim thinking estimates and per-model breakdowns. Rate-limit events carry no token or price information.

## Provider limits

Set `provider_limits` in the operator's `factory.json`, alongside `state_dir`. Factory also accepts the original key `limits`. Use only one of these keys. [Shared gate resources](run-slots.md#operator-limits) use a separate `resource_limits` setting.

```json
{
  "provider_limits": {
    "run":     {"attempts": 6, "wall_seconds": 1800},
    "issue":   {"tokens": 500000, "attempts": 12},
    "project": {"cost_usd": 50, "wall_seconds": 14400},
    "day":     {"attempts": 40, "tokens": 2000000, "cost_usd": 25}
  }
}
```

Each scope accepts any combination of the fields above and `sessions`, the maximum number of concurrent provider calls. Omit a field to leave it unrestricted. Zero blocks new calls. Use nonnegative integers except for `cost_usd`, which accepts fractional dollars. The operator controls the configuration and SQLite state. Keep both outside agent-writable directories. Use the same configuration and state for direct runs, queue workers and scheduled passes. Restart watching workers after a configuration change. A worker loads its limits once and never consults the agent's checkout for them.

The approved workflow policy still sets `timeout_seconds`, retries through `attempts`, and gate repairs through `remediation.gate_attempts`. Those settings depend on the task. A shared allowance must cover different policies, including successive runs on the same issue. Changing an operator limit leaves the policy digest intact. The worker's `--jobs` and repository writer lease still bound simultaneous work.

- A run covers all its provider attempts, including retries, repairs and independent review. With limits enabled, uncached synthetic model calls made by the workflow count too. Local installation and sign-in probes consume no attempt. Standalone `check-providers` runs outside a workflow. It checks configured workspace names and uses the selected space’s limits to check provider requirements.
- An issue combines the tracker name and issue number across runs. A project uses the same hashed source root as `console usage`. These scopes cover retained local history. Attempts from before project telemetry have no project key.
- A day spans local midnight to the next local midnight on the runner. Attempts, tokens and prices belong to the start day. Wall time sums provider elapsed seconds, including active attempts, with only the portion since midnight counted for the day. Parallel calls each contribute time.
- Tokens are input plus output. Only reported USD prices count as usage. An incomplete total is a lower bound. Factory reports missing data in `run audit` and `console show`. Set attempts and time as fallbacks for providers that omit usage.

Use [`workspace_limits`](workspaces.md#set-a-shared-workspace-limit) to share a total or local daily limit across registered spaces. A hold names the workspace and reports how many calls lacked a price when cost is incomplete. A raise applies to one run in that workspace.

Immediately before dispatch, Factory checks the recorded totals and reserves the attempt in a single SQLite transaction. A provider process that could not start releases its attempt reservation. Waiting for a run slot or a shared gate resource uses no provider time. A running call may finish even if a total crosses a threshold. The existing per-call timeout still applies. For [parallel review passes](run-slots.md#parallel-work-inside-one-run), running estimates also count toward token and price limits during admission.

A refused call creates no attempt. Earlier reservations in the same batch become `not_started` if admission fails. Inspect `run audit <id>` for the scope, amount used and threshold. A held workflow returns the issue to `todo` and stays `gate_held` until an operator acts. The stop text in `run show` and the tracker comment name the raises for the global limits that block the retry. Enter each named command in your own terminal, confirm the run ID each time and apply all the raises before restarting.

```sh
metaphor-factory --config "$CONFIG" run raise-limit "$RUN" \
  --scope day --metric attempts --value 44 \
  --operator "$USER" --reason "Allow a fresh implementation and review"
```

The value is an absolute ceiling. Usage still counts toward everyone else's totals. The local record includes the operator, timestamp, old and new values and reason. The audit export omits the operator alias. Keep sensitive data out of reasons. When the current budget permits another call, the stop text names `run release-limit <id>` and explains why. For a provider's own limit, the owner adjusts it in the operator settings before releasing the hold. These commands refuse piped input and known agent or CI environments.

Before confirmation, Factory explains what the next queue pass or repeat of the same `run execute` command can keep. It estimates the remaining work from the next call, or the whole run for a fresh start. Time, tokens and cost each need complete records from at least five comparable finished runs. Missing prices can make cost unknown. If the hold or decision changes during confirmation, repeat the command.

With unchanged inputs, Factory keeps the committed implementation, proof or pending repair. Checks follow the [same reuse rules as `run resume`](recovery.md#continue-the-same-run). Factory can reuse finished review passes if the commit, prompt, policy and provider are unchanged. A provider CLI update alone does not invalidate a pass. The final synthesis always runs again. Paid calls still count toward every limit, even when repeated. A clean checkout stays in place. Factory archives partial edits and restores the saved revision without refunding repairs or handover returns.

Without saved work, or if the task, policy, providers, environment or saved revision changed, a direct run starts again from the approved base. Reports start again too. The queue holds changed inputs. Restore a moved source checkout or changed workflow, route or prompt set before retrying. Review private `run-<id>-held-*` archives under the state directory for retention.

### Waiting for a provider

A rate limit ending a role or compatibility call closes the account for all entries using that adapter and sign-in. Machine accounts keep their adapter name. A [private sign-in](workspaces.md#choose-sign-ins) appends `@` and the first 12 hexadecimal digits of the folder path's SHA-256 digest. Queue status lists the spaces using each waiting account. Use the full displayed key when granting a check. Connected spaces that share a sign-in wait together. Separate folders have separate waits even if their provider treats both as one account. Operator budgets per provider entry are unchanged. An [approved substitute](provider-fallback.md#rate-limits) can take over. Other queued runs wait without spending an attempt. The short pause still doubles from 5 to 300 seconds. Plan, model, workspace and quota exhaustion start at 300 seconds.

| What happened | When Factory checks |
| --- | --- |
| A plausible reset was reported | At the reset, at most six hours away |
| No reset, minimum pause of 300 seconds | After five minutes |
| Other limit without a reset, including 429 | After one minute |
| Check failed and the previous reset is still ahead | Use that reset unless the provider supplies a new one, at most six hours from now |
| No future reset after a failed check, or real work hit another limit within an hour of success | Double the delay up to one hour |
| Daily allowance spent | Next local midnight, once the short pause has expired |

Checks respect the pause. A notice followed by a successful call starts only a short pause. Queued runs continue when it expires.

The 35-day reset cutoff applies only to scheduling. A [Codex plan clock](provider-fallback.md#rate-limits) can guide scheduling when `TZ` is unset. Only a successful check reopens the account. A queue worker checks only for waiting work. After a successful check it automatically releases eligible holds. The next queue pass uses the same saved work and gate rules as a manual release. Other holds stay in place. A direct run needs `run release-limit` if held. Direct execution or resume can perform a due check inline.

The optional `factory.json` setting `"limit_checks": {"per_day": 24, "timeout_seconds": 60}` shows the defaults. Allow 1 to 96 checks per adapter account per local day and 10 to 300 seconds each. Each check uses the compatibility prompt in an empty folder. Codex and Claude run with tools disabled. Generic adapters use their configured preflight and worker. Configure their CLI to disable tools. A reported tool operation fails the check. It may cost tokens or money. Factory can limit the number, tools and time of calls. It cannot cap the size of one call. Checks have their own budget outside `provider_limits` and run attempts.

Use `queue status` for the reason, start, reset, next check, outcome, waiting runs, daily count and reported tokens. Missing usage makes totals incomplete. Fix a missing installation, sign-in or version mismatch locally. These probes spend no check. Factory tries the limited selection first, then newer waiting selections if it cannot start locally.

Use `queue pause "$RUN"` to keep a held run back and `queue resume "$RUN"` to let it continue. After buying credits, confirm `queue check-limit PROVIDER --operator NAME` in a terminal using the provider shown in status. This grants one early check even above budget. The command itself makes no call. A queue stop or emergency stop also stops checks.

## Execution boundaries

- Codex implementation runs with workspace-write and its network tools disabled. Factory separately checks the worktree revision and permitted paths. It uses a dedicated writer lease and one provider execution lock per run, shared by the read-only passes in a review batch.
- Claude review defaults to restricted mode with tools disabled. The default input includes scoped guidance, the patch and the validated handoff. Only an operator command can create an approval receipt for the exact Git revision and policy.
- The provider adapters forward their specific CLI authentication settings and the host settings needed to locate and run the CLIs. Unrelated project variables and the other provider's credential variables stay outside these processes. Native, Orcargo, and Metaphor completion checks inherit a basic host environment. Additional names are declared separately for each check. Factory withholds names resembling credentials unless a host gate explicitly allows an eligible name in `allow_sensitive`. [Gate variables](run-slots.md#gate-variables)
- Factory consumes native checks and read-only Orcargo health or readiness checks. A project release or production operation follows its existing owner-controlled procedure.

## Review permissions and evidence

Keep `review.mode` unset or use `patch_only` for sensitive projects. Set it to `context` to let the reviewer inspect a temporary copy in the run’s artifact directory. Factory reads regular UTF-8 text blobs up to 8 MiB from the tested commit. It skips symlinks, Git links, ignored files, Git metadata, agent instructions, sensitive filenames and files flagged by the secret scanner. For recognized source extensions, words such as `token` or `password` in a path are allowed. The content scan and explicit exclusions such as `.env` and `.ssh` still apply. The copy uses no secret exceptions. These filters cannot recognize every credential. The separately scanned patch still includes all changes.

The plan and the saved `plan.json` list the provider and access for each reviewer under `review_access`. When an agent is assigned, the entry also names its ID and version. `reads_files` means the reviewer can read the filtered copy of the tested commit. `patch_only` means the reviewer receives the patch with file tools disabled. If the assigned agent disables file access requested by `review.mode`, Factory emits a `review_access_warning` JSON event on stderr during planning, queueing, and run start. It names each place that assigns the agent, including policy `agents.review`, a workflow review step's `agent`, or `routing.<tier>.agents.review` for the selected tier.

In both modes Factory puts scoped `CLAUDE.md` and `AGENTS.md` guidance from the base commit in the prompt. Only an agent with `context: "patch_only"` omits it. Factory checks instruction conflicts against that same commit. A change to the rules appears in the patch as untrusted data and cannot change how the reviewer judges the patch.

In context mode Factory starts Claude Code in that directory with no additional working directories. It checks the CLI help before implementation and before each review call. Missing options or missing documentation of file confinement hold the run.

- `--restricted` confines file tools to the working directories and ignores user, project and local settings. `--tools Read,Grep,Glob` omits shell, write and web tools. `--permission-mode dontAsk` denies operations that would prompt.
- `--safe-mode` disables customizations including automatic instructions, installed plugins and user and project hooks. `--disable-slash-commands` disables skills and commands. The copy excludes `CLAUDE.md`, `AGENTS.md` and `.claude`. The reviewer treats repository content as untrusted except for the base guidance section supplied by Factory.
- `--strict-mcp-config` excludes configured MCP servers. Factory supplies no MCP configuration, uses `--no-chrome` and `--no-session-persistence`, and rejects unexpected tools or MCP servers reported at startup.

The trusted CLI runs on the host with provider authentication and network access. Admin-managed settings and managed plugin hooks can still apply. File confinement depends on the CLI. Read-only file and directory permissions add write protection. They do not sandbox the host process or stop its owner from changing permissions. Factory removes the copy after success, failure or cancellation.

Each context prompt and the `omitted` field in `review-files.json` give the total number of withheld tracked paths and list up to 64 paths with reasons, capped at 8 KiB of compact JSON. Factory redacts paths that trigger the secret scanner or contain control characters. An omitted file exists in the tested revision even though the reviewer cannot open it in the copy.

The `attempts` field in `review-files.json` lists paths relative to the copy for successful `Read` calls by attempt. Factory matches tool calls to results. Search matches alone do not count as opened files. A reported edit or command attempt is recorded and fails the review.

For acceptance criteria, each pass can cite the guidance it received and files it opened itself. A read by another group or named reviewer does not count. A whole document qualifies only if its Git blob matches the tested commit. If the run edited a guidance file, only the new and surrounding lines shown in the supplied patch qualify. Deleted files provide no lines. The final synthesis of an unnamed review can repeat proof from any group.

Both modes budget 256 KiB for the complete prompt. If the patch needs multiple calls, `review_pass` events identify each file group and the final synthesis. All group findings count toward approval. The final pass combines the summaries and can add cross-file findings. An oversized file or synthesis holds the run. A failed call stops review without an approval receipt.

During an unfinished review, Factory saves checked file group and named reviewer replies in private `review-pass-<attempt>.json` files. The `review_pass_events` list in `run audit` shows which attempts were saved, reused or discarded and why. Reuse requires an intact file and its matching event. Factory checks opened files against the new copy and validates the reply again. It removes saved passes when it records the review, including an intermediate repair round. Single unnamed reviews, final synthesis and settling calls always run afresh.

## Verification

The locked Rust suite covers foreign paths, stale revisions, failed gates, subprocess cancellation, output redaction and the audit allowlist. The audit output was also verified against approved Reelay × Etalase and Serpa runs. Both contain two completed attempts and one matching approval receipt.

Gate receipts record the redacted command, policy digest, start and finish in Unix milliseconds, elapsed milliseconds, and the failure reason when applicable. Each receipt references a private local log beside it. The log retains bounded excerpts of stdout and stderr. The console shows the last lines on failure. The runner masks recognized secret patterns and values of variables with credential-like names. Keep sensitive values out of gate arguments and output. Gate logs and local paths remain outside the audit export.

The independent check assessment compares the approved base and tested revision and records its output in `check-assessment.json`. It lists changed existing test files and paths outside its supported coverage. Rust, TypeScript, PHP, snapshots, and selected check configuration are covered by source-pattern checks. Factory applies the same approval threshold to these checks and provider findings. Automatic reuse suggestions are always advisory. Factory flags a possibly discarded error only in files from the approved base, including files Git recognizes as renamed. This hint blocks approval only when `review.blocking_severity` is `nit`. New files have no earlier error handling to compare. Factory still flags skipped tests and suppressed lint rules in new files. Factory compares test names within each file and flags moves out of recognized test paths. A single missing name paired with a single new name is reported as a possible rename. Declaration counts still cover tests whose names Factory cannot read.

Factory checks the size of `review-details.json` after adding independent findings, IDs and formatting. If the result exceeds 256 KiB, Factory refuses the review before recording it. The console and replacement runs use the same limit.

Pattern checks can flag intentional snapshot updates, option defaults that cannot hide an error, and scope changes that legitimately retire assertions. They can miss semantic changes such as substituting a weaker argument while retaining the same assertion, or raising a smaller timeout in a file with a larger one. Deleted-file and removed-line locations refer to the base revision.


Record an owner decision with `run finding accept <run> <finding> --revision <sha> --operator <name> --reason <reason>`, or use `reject` for an inapplicable finding. Repeat a critical finding's summary with `--confirm-finding`. A decision applies to the exact review, revision and policy. Audit includes the reason and disposition. DIT approval evidence lists accepted findings by severity. Keep private material out of reasons. Use a separate DIT task for an accepted risk that needs follow-up.

## Reuse suggestions

When context selection is enabled, the implementer sees up to 20 matching definitions as `path:line name`. Exact names rank ahead of shared words. The `reuse` list in the implementation snapshot uses up to 4 KiB within the context budget. Factory reads the approved Git tree, including shared modules, without querying a code graph.

After implementation, `check-assessment.json` records the strongest match for each new function, up to 20 matches from the first 256 eligible functions. Both locations appear in the review findings. A runner-generated `reuse-` ID is minor and never blocks approval, even at the nit threshold. Factory adds suggestions to existing review prompts when space permits. Only a repair already required by a gate or a blocking review asks the implementer to reuse code or explain the difference in its output. The reviewer checks that explanation. Similar syntax alone does not establish that two behaviors should be combined.

For deliberate copies, add a top-level policy list. Each exception needs the exact destination path, function name and a nonblank reason.

```json
{
  "intended_copies": [
    {"path": "src/archive.rs", "function": "decode_record", "reason": "The archive format stays fixed across protocol upgrades."}
  ]
}
```

The comparison uses the same source extensions as the check scanner. It recognizes Rust functions and inherent methods, TypeScript functions and brace-bodied variable arrows in `.ts`, `.tsx`, `.mts` and `.cts`, and named PHP functions and methods. Plain JavaScript and Python files are outside that scanner. The context list also recognizes common named types. This is a lexical check. It can miss macros, complex signatures, regex or template syntax, nested declarations and definitions past the checked prefix of a large file. It does not compare arbitrary blocks, query scaffold generators or infer semantic equivalence. Recognized tests, Rust trait implementations, generated content and short bodies are excluded.

Factory compares within each language. It drops comments and whitespace, replaces identifiers and literals with placeholders and keeps punctuation and control flow. Equal token sequences count as copies. Other bodies need at least 85% Dice overlap of four-token windows, counting multiplicity. Both bodies need 48 tokens. In a changed file, the original name and normalized body must survive, so moving a function or extracting its body from a wrapper usually produces no suggestion.

Factory also considers up to eight stored patches of at most 1 MiB each among the latest 64 open reviews. It checks recorded Git worktree registrations for the same repository and uses the reviewed round of current runs awaiting approval or changes. It reads only local `changes.patch` artifacts. Missing patches, Git-quoted paths and functions split across hunks are skipped. The declaration must be added in the hunk. A partial patch can hide a generated header or an enclosing test or trait.

### Calibration

An offline text sample used the last 30 first-parent merges through `4734c22`, comparing formatted Rust bodies in `src` with each merge's first parent. At 24 tokens and 85% overlap, 28 pairs matched. At 48 tokens and 85%, 16 matched. Requiring the old body to survive reduced those counts to nine and one respectively. I judged the one remaining match unhelpful. Both functions map seven enum variants to different strings. Five examples from the 16 candidates follow.

| Merge | New definition | Base definition | Result |
| --- | --- | --- | --- |
| `0cc288d` | `src/check_changes.rs:82 summary` | `src/queue.rs:39 as_str` | Copy, unrelated labels |
| `0668c88` | `src/workflow/repair.rs:185 prompt_suffix` | `src/workflow/repair.rs:183 prompt` | Removed original |
| `0cc288d` | `src/approval.rs:93 record_review_with_checks` | `src/approval.rs:80 record_review` | Original now delegates |
| `0668c88` | `src/gates.rs:498 run_in_slot` | `src/gates.rs:463 run_with_worker` | Original now delegates |
| `06f6225` | `src/approval.rs:257 approve_current` | `src/approval.rs:247 approve` | Original now delegates |

The runner itself reports the same single match over those 30 merges. On 4,000 synthetic tracked files with one 52-token function each, a release build took 0.40 to 0.51 s to select context and 0.42 to 0.49 s to compare one new function, over five runs on an Apple silicon Mac. To repeat both measurements, run the tests with the filter `measure_reuse_` and the harness options `--ignored --nocapture --test-threads=1`.

## Context snapshots

`implementation-context.json` and `review-context.json` use version 2. The SHA-256 `context_hash` covers the exact prompt bytes of an implementation. For a review it covers the assembled text before Factory adds the patch and the list of omitted files. In a review snapshot, `revision` identifies the tested commit and `guidance_revision` identifies the base commit. Older snapshots, implementation snapshots and reviews without guidance omit `guidance_revision`. The snapshot records the Git revision, instruction blobs, selected files in prompt order, layer sizes including headings, and exclusion reasons. It contains no file bodies. A repair has its own snapshot under `round-N`.

Set `context.budget_bytes` in the policy to an integer from 0 to 262144. An empty `context` object enables 65536 bytes. An absent object or zero disables selection. Factory still hashes the original policy bytes. Required text takes priority over optional files within the 256 KiB prompt limit. The task layer includes previous findings and baseline results when supplied. Repairs drop whole files from the end to make room for the patch and gate output. If required text alone exceeds the limit, the run stops.

Factory reads optional files from the approved Git tree. The prompt marks file bodies and the path list as untrusted data. The snapshot separates three outcomes.

- `selected` records file bodies included in the prompt, with their ranks, reasons, Git blobs and byte counts. `withheld_lines` lists the original one-based line numbers replaced by a possible-secret marker.
- `listed` gives a ranked path and reason for each additional file the implementer can open in the checkout. It contains no file content. Files over 64 KiB and files that do not fit in the prompt can appear here. The list uses at most one eighth of the available allowance, capped at 4 KiB, including its heading. The `paths` layer reports its actual size. A listed file can carry `withheld_lines`, including after a repair moves it here.
- `excluded` records filtered entries and candidates that fit in neither form. The selector can miss relevant files. It does not inventory unrelated files in the snapshot.

Task paths and file names take priority, including explicitly named documents. Other source and test files come before documents. Within each group, Factory reserves shares for related files (50%), linked decisions (20%), handoffs (15%) and recent changes (15%), then fills spare room in rank order. Each matching word in the file name adds four points. The body adds one point per distinct matching word, up to four. A word in both places earns both scores. Factory also counts how many eligible files contain each word in either place. The four rarest matches each earn one extra point per halving of that frequency, up to six points each. A single body word can qualify a file on its own when it occurs in at most one eighth of eligible files. The score also includes up to five distinct identifiers, references to named modules and the best matching definition from the reuse scan. Matching a word does not establish a dependency.

Factory looks back at most 32 first-parent commits, excluding the root. It counts commits shared with named files or, when none are named, the top three related code candidates. Changes touching over 100 paths do not count toward this signal. The five most recent changes also supply candidates. Renames count as separate paths. Factory prefers the most recently changed handoff in that window and breaks ties by path. If none changed in the window, it falls back to path order.

Both forms exclude non-regular entries, unsafe paths, binary data, recognized generated and lock files, and environment and key files. For files with a recognized source extension that are at most 64 KiB, Factory can replace lines flagged by the secret scanner with one marker per line. This also covers complete private-key blocks and other lines that repeat a detected value. The whole file is excluded with reason `secret` if a private-key block lacks an end marker, a credential match is on a line that may continue (including a line ending in `+` after trimming whitespace), a scanner match remains after replacement, or a retained line in a file with a private-key header has a run of at least 40 base64 characters with an uppercase letter, a lowercase letter and a digit. The base64 check looks for possible key material stored apart from its markers. Scanner hits in other files also exclude the whole file. Secret exceptions do not grant access to optional files.

A secret the scanner does not recognize now goes into the implementation prompt if it is on a retained line of a selected source file next to a recognized secret. Previously, Factory withheld the whole file when it found any secret.

For large files, ranking uses the first 64 KiB through the next line ending. Factory checks the remaining content before listing a path. It excludes files if a scan chunk needs more than another 1 MiB to reach a line ending.

With selection enabled, `context explain` warns on standard error if fewer than three files match the task. It counts files with a matching name, keyword, identifier or definition before using history or applying the budget. A low count is a reason to give a more specific path or symbol. The warning leaves the JSON and prompt unchanged.

Only the explicit `context explain` preview gives `dit code users` two seconds for the first eligible named file. The `dit_code` field records the outcome and only reports paths independently confirmed by a reference in the base tree. The index cannot change the ranking or hash. A preview uses the supplied task and policy. An actual run can have a different prompt if it includes a brief, previous findings, baseline results or repair instructions.

### Instruction conflicts

Set `"instruction_conflicts": {}` inside the policy's `context` object to check instructions, even with a zero file selection budget. Omitting it keeps the original prompts, audit format and execution path. Policy proposals leave it unset.

Security policy comes first, followed by the owner's task, workspace, repository, folder and finally untrusted content. More local guidance wins for style and process only. The runner reads committed `CLAUDE.md` then `AGENTS.md` at the repository root and each directory down to the scope. It reads only explicitly configured [workspace guidance](workspaces.md#set-workspace-rules) outside the checkout. Guidance cannot change the command list, mandatory checks, commit subject set by policy or writable paths.

Workspace guidance comes after the task and brief and before project guidance, including in review. Even a patch-only agent gets the workspace section when it includes guidance or protected paths. Review thresholds and dependency review alone add no prompt text. With conflict checks enabled, `workspace rules` is the broadest source. Otherwise the precedence is stated in the prompt. Local style or process instructions cannot lift a workspace prohibition. Guidance is a model instruction without a guarantee. Factory enforces only protected paths, the review threshold and dependency review from this setting. Prompts for settling findings, suggesting instruction conflicts, explanations and incidents get no workspace section.

The combined prompt limit is 256 KiB. Snapshots record the digest in `workspace_rules`, separate from Git instruction blobs. Only a rendered section adds `layer_bytes.workspace`. The optional `run audit` summary shows the workspace, digest, safety settings and guidance byte count. Its `current` field compares the saved rules to today's settings and reads `same`, `changed`, `removed` or `unreadable`. The digest covers the workspace name, text and safety settings. Moving the file alone leaves it unchanged.

Preview with `metaphor-factory context explain --policy policy.json --scope app --task task.md`. The `instruction_conflicts` report lists the base revision, scope, both sources, one-based lines, screened excerpts of at most 192 bytes and hashes of the complete lines. The `applies` field names the source that wins each comparison, either `first` or `second`. A security policy source represents one normalized policy constraint. Use `run audit ID` or the run form of `context` for the saved report, which identifies its own revision even if HEAD moves.

The deterministic check recognizes single lines and list items. Examples include `Commit prefix: fix:`, `Commit messages must start with fix:`, `Never run npm publish`, `Require command: cargo test`, `Protect path: config`, `Write path: config/app.json`, `Required check: lint`, `Skip check: lint`, `Skip tests` and `Push changes`. It skips fenced and indented code. It does not interpret arbitrary prose or shell programs.

Path rules compare case-sensitive components and ignore a trailing slash. For example, `Protect path: config/` covers `config` and `config/app.json` but leaves `config-backup/app.json` alone. Command rules compare the complete command and arguments.

- `stricter` keeps a narrower prefix or extra restriction without a warning. If a folder forbids a command or protects a path that broader guidance requires, the restriction applies and the prompt omits the requirement.
- `contradiction` warns with both sources. For style and process, the more local line applies. If a folder requests a forbidden command or a write to a protected path, the earlier restriction stays in the prompt and the runner omits the later request.
- `asks_for_more` omits the request and puts the run in `needs_input` before provider probes. Examples include skipping mandatory checks, pushing or writing outside the approved paths. If the request also contradicts an earlier restriction, both results appear. Acknowledging the contradiction leaves the policy hold in place.

Inspect the conflict ID with `run questions ID` on a hold or `run audit ID` for a warning. Record one decision with `metaphor-factory run decide-instruction ID --conflict HASH --operator owner --reason "Keep the required tests"`. For a contradiction the decision acknowledges the selected local rule (`local`) or confirms the existing restriction (`keep_restriction`). For `asks_for_more` it only records that the request is ignored (`ignore`). No decision grants permission. After the last pending request is ignored, dispatch the registered run again. Later runs in the same canonical project directory reuse the decision while both source names and line hashes match. The runner never rewrites an instruction file.

Set `"instruction_conflicts": {"suggestions": true}` to send up to 8 KiB of unmatched excerpts to the tools-disabled reviewer in an empty directory. Execution accepts up to four suggestions from a response of at most 2 KiB. Suggestions appear only in the report. They never decide conflicts, enter the implementation prompt or hold a run. The call uses the normal provider limits and attempt history. Preview never calls a provider.

### Measuring file selection

Run the ignored `replay_context_from_parents` test separately for each local repository. Set `FACTORY_CONTEXT_ROOT` to its root. The default is the Factory checkout. Set `FACTORY_CONTEXT_REPLAY` to a local JSON file containing an array of objects with string fields `commit` and `task`. Use the original task text where available. Keep private inputs outside the repository.

Freeze the input before tuning. The test resolves each commit, rejects duplicates and sorts by full Git object ID. The first half goes to tuning, including the middle entry for an odd count. The rest stay held out. By default the test runs only tuning cases. After fixing the ranking rules, set `FACTORY_CONTEXT_HALF=held-out` for a separate run with the same file. Only `FACTORY_CONTEXT_PATHS=1` enables local path output. Leave it unset for a shareable summary. Never share the input or a verbose test log.

This script reproduces a public sample from the 20 most recent non-merge commits at a fixed revision. It uses commit subjects as a proxy for tasks. Run it in the Factory checkout.

```sh
export FACTORY_CONTEXT_REPLAY="$(mktemp)"
python3 - <<'PYTHON'
import json, os, subprocess

base = "7a9067c6a8cb7bd0f753a8f8942a4722344da56b"
log = subprocess.check_output(
    ["git", "log", "--no-merges", "-20", "--format=%H %s", base], text=True
)
cases = [dict(zip(("commit", "task"), line.split(" ", 1))) for line in log.splitlines()]
with open(os.environ["FACTORY_CONTEXT_REPLAY"], "w") as output:
    json.dump(cases, output)
PYTHON
```

Use identical inputs, build profile and host for both rankings. Run the following test filters in release mode with `--locked --offline` and the harness options `--ignored --nocapture --test-threads=1`.

- `--test context replay_context_from_parents` measures selection at the first parent before reading the change. The public sample has 108 existing changed paths across ten tuning cases and 126 across ten held-out cases. These counts check the input. They give no measure of ranking quality on their own.
- `--lib measure_reuse_on_four_thousand_files` times five selections on the same synthetic workload described above. Compare the selection times separately from the comparison times.

Recall at 20 and 40 divides the number of changed paths shown within the cutoff by all changed paths present at the first parent, summed across cases. Deletions count. Added files do not. A rename counts on its old side. Full files and listed paths share one ranking. Definitions alone do not count as shown. The report also gives full and listed hits across the entire prompt, total selection time and the slowest selection in milliseconds.

The pooled fractions give every changed path equal weight. The percentages `mean@20` and `mean@40` give each case equal weight by averaging its individual recall. Cases with no existing changed paths have undefined recall and are left out of both means. The report gives the number of contributing cases as `scored` and shows `n/a` if none qualify.

Each miss at 40 gets one label, in order of precedence. Factory checks for generated files, tests, migrations, translations, then changes together with a hit at 40 in the preceding 32 first-parent changes of at most 100 paths each. Remaining misses are classified as excluded, no shared word or other. The word check compares the task against the path and parent body using words of at least three characters. These categories are clues, and a past change may include unrelated edits.

#### Measured recall and limits

Each repository contributed 10 to 20 commits per half. The tasks were commit subjects. Results may differ with full ticket text. The ranking was fixed before the single held-out run. The small repository had about 130 files, the web application about 350 and the service about 3,800.

| Half | Repository | Recall@20 old | New | Recall@40 old | New | Mean@20 old | New | Mean@40 old | New |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Tuning | Small | 53/108 | 45/108 | 74/108 | 75/108 | 42.4% | 36.5% | 56.8% | 65.0% |
| Tuning | Web application | 33/67 | 40/67 | 40/67 | 48/67 | 49.9% | 61.6% | 61.8% | 74.3% |
| Tuning | Service | 49/285 | 45/285 | 62/285 | 71/285 | 36.3% | 31.4% | 39.9% | 44.3% |
| Held-out | Small | 61/126 | 63/126 | 83/126 | 89/126 | 58.6% | 57.3% | 71.3% | 74.4% |
| Held-out | Web application | 23/46 | 24/46 | 26/46 | 29/46 | 47.7% | 43.0% | 52.5% | 54.8% |
| Held-out | Service | 35/168 | 56/168 | 57/168 | 68/168 | 26.3% | 47.7% | 43.8% | 55.6% |

Both measures at 40 improved in all three repositories on both halves. The first 40 files still missed 100 of 168 existing changed paths in the held-out service cases. Pooled recall at 20 fell in two of three repositories during tuning. Mean recall at 20 fell in two of three on the held-out half, even though pooled recall at 20 rose in all three. A few large changes can dominate the pooled result.

Selection time changed little. On the largest repository it took about 0.5 seconds per task and at most 0.7 seconds in these runs.

### Decisions and standards

These settings are optional. In the policy, list paths in the project and any names approved in the operator's `factory.json`. Either list can be omitted.

```json
{
  "context": {
    "decision_paths": ["docs/adr", "docs/standards.md"],
    "decision_sources": ["handbook"]
  }
}
```

For another repository, add a source to `factory.json`. Resolve `root` relative to that configuration file or use an absolute path. Replace the example commit with the full result of `git rev-parse HEAD` in that repository. All document paths are relative to their own Git root.

```json
{
  "decision_sources": {
    "handbook": {
      "root": "../workspace",
      "commit": "755bbfd43dbd0ee094da3362f9a0aa3153cac0ae",
      "paths": ["docs/handbook/adr", "docs/handbook/rust-rules.md"]
    }
  }
}
```

Preview with `metaphor-factory --config factory.json context explain --task task.md --policy policy.json --base "$BASE_COMMIT"`. Factory reads local documents at the approved base and external documents at the configured commit. Moving a branch or editing a working file leaves these versions unchanged. A change to a named source's configuration changes the queue fingerprint.

Factory reads regular Markdown and text files up to 64 KiB with the same exclusions and secret checks as optional repository files. A folder's README is skipped unless explicitly listed. It checks status and replacement links in header fields and Markdown sections before ranking. Draft, proposed, rejected and replaced records are excluded. Unrecognized or absent status is labeled `status unknown`. Configured documents cannot also enter the prompt as whole optional files.

The implementation uses the task and planned write paths. Review uses the task and actual changed paths for all passes, including synthesis. Both use the same word and path matching, including language names inferred from file extensions and root manifests. The selection uses at most five records and 8 KiB within the context allowance. Rules on the same page compete individually. Each ID can appear once per source. Extracts use up to 1536 bytes, including a `[cut]` marker when shortened. Factory prefers a paragraph boundary, then a complete line, sentence or word. It skips records with no decision text. Snapshots list source versions under `decision_commits` and each selection under `decisions`, including its ID, title, status, source, path, commit, blob, reason and byte count.

For a violation, the reviewer cites `[decision: ID]` in the finding summary. Factory also checks plain ADR numbers and Rust rule codes. An ID outside the selection adds an unverified citation warning and retains the finding's severity. An implementer can include a `new_decision` string in its JSON report. After a secret check, the run output shows this as `draft_decision_for_owner`. Factory creates no decision file.

## Gate repairs

If `remediation.gate_attempts` is zero or omitted, a failed gate stops the run without a repair or another gate run, even when review repairs are enabled.

With repairs enabled, each attempt has a round number recorded before the provider starts. Provider retries keep that number. Each review belongs to the round whose gates passed. The run retains its approved base throughout, so review and `console patch` cover the complete change. An interrupted implementation or verification still requires [operator recovery](recovery.md). Recovery never replays a round.

Local DIT claims expire after the time set in the tracker, 15 minutes by default. The runner checks ownership before each paid call and before recording the final result. It renews a stale claim only when the same actor still owns the same issue in `in_progress`. It holds the checkout mutation lock while reading the claim, calling `dit claim <issue> --renew` as that actor and confirming the claim is live. A missing claim, takeover or status change stops the run. The runner never takes the issue back from another actor.

Each `round-N` directory holds the committed revision and changed files in `changes.json`, the cumulative `changes.patch`, a check assessment against the base, and separate receipts and logs for the gates that ran. Repairs also record the assessment since the previous commit. If a repair touches a protected path, `protected-path.json` identifies it. Each handoff includes only passing receipts for its own revision.

The repair guard checks both sides of renames, existing tests and snapshots, recognized check configuration and weakening signals. It also protects a project-local execution policy and directly named gate programs and scripts. Indirect commands and tests outside the assessment's coverage may escape detection. Task text and general write scope cannot grant an exception.

A gate or review repair may correct a faulty test in a dedicated Rust, TypeScript or PHP test file this run added. The path must be absent from the approved base and stay a regular file with the same name and mode. Fixtures, snapshots, check settings, gate scripts and previously protected files stay locked too. If a base test or check disappears, no test corrections are allowed.

A finding above nit level for the file against either the base or the parent blocks the correction. Factory must recognize a test or Rust module declaration. It ignores comments and counts active tests, assertions and exact comparisons separately. No count may drop from one round to the next. Test names and Rust `mod x;` declarations must stay. Factory rejects new skips, focus, conditional compilation, `macro_rules!`, inner attributes, expected panics, `if false`, early returns, exits, obvious always-true assertions and new test helpers with names removed from production code in any round. These line and token checks can be fooled. The reviewer sees the corrected paths and checks that the tests still prove the requirement.

For Rust source files outside test paths, a repair may change production code above a single line containing exactly `#[cfg(test)]` at column zero. Everything from that line to the end of the file, including any directly attached attributes and comments above it, must remain byte-identical. The guard compares the repair with both the previous commit and the approved base. Any earlier test marker, ambiguous layout or new weakening signal stops the repair. The guard also holds changes to lines containing block comment delimiters, `macro_rules`, `#![`, `cfg`, raw string starts or an odd number of unescaped double quotes. It ignores the character literal `'"'`. Blank lines do not detach attributes. If the last nonblank line above the protected section changes, both the old and new lines, when present, must end in `}` or `;`. Review receipts still list changes to files containing unit tests.

The implementer receives at most the first and last 4 KiB of redacted gate output, marked as untrusted. The entire prompt must fit the existing 256 KiB limit. If the failure is unrelated to the change, the implementer can leave the code unchanged and explain why. This still spends one repair and creates an empty commit so the gates can run again. With review repairs enabled, a gate repair that returns to an older diff stops the run and names the failed gate. The runner holds if consecutive failures have the same gate name, exit code, normalized redacted log and byte-identical cumulative patch. It ignores receipt timestamps and elapsed time. In the log it masks integer `duration_ms=N` fields and durations in seconds or milliseconds after `failed in`, `finished in` or `completed in`. Line numbers, expected values, other numbers and the patch stay unchanged.

## Review repairs

Set `remediation.review_rounds` to 1, 2 or 3 to let Factory repair blocking findings. Zero or omission disables this step. The plan shows `max_implementation_attempts` as `attempts × (1 + gate_attempts + review_rounds)`. Gate repairs consume the same allowance before and after review. Provider limits apply to every call, including all review passes.

The [same test rules](#gate-repairs) apply after a review. For example, a repair can correct the expected text in a test this run added. Bug fix and refactoring runs keep tests locked even when a finding asks for a change. The owner must then register a new run. Read the full finding in `round-N/review-details.json` under the run's artifacts. The stop uses the finding ID and location when space permits.

One run slot covers all rounds. When dependency review is enabled, Factory checks the full proposal after any plan topic and migration checks and before the remaining gates. An owner acceptance still applies if the dependency inputs are unchanged. A dependency hold stops the run before review and releases the slot. Its finding belongs to the implementation attempt and does not enter the review blocker count.

The implementer receives only blockers as untrusted data. Unproven required acceptance criteria always block. The reviewer receives the full change from the approved base, all findings from the preceding review and the implementation reports since that review. Each pass must return a `resolutions` array with exactly one row per previous ID, for example `{"id":"…","status":"still_open"}`. Missing, repeated or unknown IDs invalidate the review. A `still_open` from any pass that saw the file overrides `fixed`. Findings without a file apply to all groups. The final synthesis covers every ID. A new finding with the same ID or an unproven criterion keeps that ID open.

Factory returns the last complete review to the owner with `changes_required` if the blocker count fails to decrease, a finding survives two repairs, or the limit is reached with blockers remaining. An unchanged or repeated patch from a review repair, an invalid resolution list or a provider budget hold stops the workflow before approval. Intermediate reviews cannot be approved.

For these runs, `run audit` lists `rounds` in execution order with elapsed seconds, provider attempt IDs, revision, blocking count and a map of finding IDs to severities. A null blocking count means no complete review was recorded for that round. Private review receipts stay under each `round-N`, including `resolutions.json` for follow-up reviews. The run root exposes the final review for the console and integration.

## Team messages

For [team handovers](teamwork.md), `run messages RUN --json` reads private evidence and owner replies locally. The optional `team` audit field reports counts by kind and settlement and the number of open disagreements.

## Settling small findings

For one repair and up to two independent checks in a run, use `"remediation": {"review_rounds": 1, "settle_calls": 2}`. Both limits default to zero and accept 0 to 3. **Set `review_rounds` above zero to let the implementer repair real findings without the owner.** With zero repair rounds the second agent can still disprove a finding.

Factory runs at most one final check per round with the configured review adapter. The usual call, cost and time limits apply. Restarting does not restore spent calls. Failure, refusal or timeout follows the usual review failure rules.

### What the agent can decide

Only blocking minor or nit findings raised by a reviewer and anchored to a file in the tested revision qualify. Factory excludes its own checks, criteria, size exceptions and reviews using the implementation adapter.

The agent receives the task, eligible findings and patch as untrusted data. It gets the same base guidance as the main review and no implementation report or explanation. In context mode it can also read the filtered copy. Factory skips the call if the prompt is too large.

- **Defect.** Uncertain cases stay open. The implementer can repair them within the round limit.
- **Owner choice.** A business decision that code cannot answer stays open and blocks approval. The owner sees the consequence and reason. Factory leaves it out of repair prompts and stopping counts for this run. A successor task includes the finding and reason.
- **Dismissal.** The agent must give a reason and one to four exact single-line code quotes. At least one must come from the reported file.

A malformed reply or a missing, repeated or unknown ID leaves the batch open. New findings stay open too. Gates, criteria and size rules still apply.

### What the evidence proves

Factory checks the relative path, line and text against the tested Git blob, ignoring outer whitespace. Each line must have been visible on the new side of the patch or in a file the agent opened. Quotes need at least eight non-space characters.

A simple line scan rejects comment lines, blocks delimited by `/* … */` or `<!-- … -->`, and strings between triple quotes. It can misread language-specific syntax and refuses ambiguous delimiters. **Factory verifies that the cited code exists. The reasoning can still be wrong.**

Later reviewers see dismissals separately. They can report the issue again without resolving the dismissal. Factory looks for each quote in the same file after each repair. A missing quote or renewed finding reopens the issue without another judgment.

### Sensitive findings

Sensitive findings cannot be dismissed. Even with settling off, Factory checks the category, summary, consequence, suggested fix, file path and 20 lines on either side of the reported line. It checks the whole file when no line is given and the changed paths when no file is given. Protected names and operator `routing.sensitive_paths` count too.

A sensitive verdict adds protection for the rest of the run. For a sensitive finding with a file, a reviewer's fix also requires a change to that file's Git blob since the preceding review.

Factory looks for these words and stems, ignoring case and recognizing camel case, hyphens and underscores.

- Sign-in and access include sign in, signin, log in, login, auth, session, permission, tenant, cookie, privilege and access control.
- Money includes money, payment, price, amount, invoice, refund, balance, billing, currency, discount, payout, debit, credit, ledger, wallet and tax. Tax must start with a capital T or have no letter before it, so `salesTax` matches and `syntax` does not.
- Data includes delet, eras, migrat, data loss, personal, privacy, backup, restore, truncat, overwrit, corrupt, wipe, purge, unlink, remove file, remove dir, rmtree, drop table, drop column, lose data, lost data, email and phone. The category `data` also counts.
- Security includes security, secret, token, password, passwd, credential, redact, mask, crypt, inject, signature, API key, apikey, private key, CSRF, XSS, sanitiz, certificate, vulnerab, exploit, leak, bearer and JWT.

Word lists miss risks and can flag harmless code. A false positive leaves the finding for review after a repair or for the owner.

### Reading the results

Each raised finding counts once as fixed, dismissed, accepted, rejected, open or not checked again. The last group covers earlier open findings without a later review of that ID after a fresh start. Only an explicit fix counts as fixed. Reuse advice is excluded.

- `console show RUN` shows totals, open consequences and reasons, and how sensitive findings ended. Add `--findings` for dismissal reasons and citations.
- The web run page shows totals. `run audit RUN` records counts and sensitive IDs, severities and statuses without reviewer text.
- Both approval commands print totals and sensitive findings to standard error before approval. The owner can refuse a run even when every finding was dismissed.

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
