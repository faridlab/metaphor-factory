# Read console data

The terminal and the local web app read the same Factory records. To read them without starting a server, run

```sh
metaphor-factory console data decisions
metaphor-factory console data now
metaphor-factory console data work
metaphor-factory console data work --project 'Sample project' --only waiting_on_you
metaphor-factory console data run 41
```

Use the global `--config FILE` option to select a configuration. The command writes one JSON object to standard output.
An error answer has a nonzero exit status. Reading an empty history does not create the state folder.

## Local addresses

Start `metaphor-factory console serve` and open the printed one-use link on the same machine. Keep the link private.
After sign-in, keep the random path prefix in the browser address. Append `app/` to that dashboard address to open
the embedded app. Its data addresses are relative to the same dashboard.

| Address | Contents |
| --- | --- |
| `api/v1/decisions` | Decisions waiting for the owner, by risk and age |
| `api/v1/now` | Moving, waiting, queued and held runs, shared work and today's reported spend |
| `api/v1/work` | Projects and six stages of work |
| `api/v1/work?project=Sample%20project` | The board filtered by project name |
| `api/v1/work?only=held` | Cards held by the Factory |
| `api/v1/runs/41` | One run, its steps, findings, evidence, messages and terminal commands |

Use `encodeURIComponent` on the project name. A literal plus sign stays a plus sign. Only the work address
accepts a query. Use `project` and `only` together in either order or supply either one alone.
Each parameter can occur once. The values for `only` are `waiting_on_you` and `held`. Invalid filters return 400. The server accepts GET and HEAD on IPv4 loopback and checks
the session cookie, host and request origin. HEAD omits the body. No HTTP request runs a displayed command.

## Answers

A successful read has version 1 and a UTC read time. For example, with no pending decisions the server returns

```json
{"version":1,"read_at":"2027-01-02T04:42:00Z","person":{"name":null,"role":null},"data":{"new_work":null,"other_work":null,"groups":{"blocking":{"items":[],"total":0},"suggestions":{"items":[],"total":0}}}}
```

An unknown value is `null`. Zero means a known count or measurement. Times use UTC with a trailing `Z`.
Daily spend counts calls started on the machine's local calendar day. For both a day and a run, zero
calls means zero dollars. If calls were made but none reported a cost, `usd` is null. Otherwise it sums
reported costs. The counts show how many calls had a price. Queue entry times and task titles are unavailable.

`estimate` covers active work for the whole run, excluding waits. `active_seconds` measures work so far.
`remaining` compares the current step with the same step in earlier runs and is null once the run finishes.
Ranges need at least five comparable results. The console uses recorded workflow and model selections only.
It does not resolve a policy from disk or run Git, so a run that has not started can have no range. A started
run is compared by the roles it has called so far, as in `run show`. `cost_estimate` requires complete cost coverage.

Each read uses short queries so a writer can commit between them. Refresh after a change. Reading does
not upgrade older databases. Fields that require unavailable records can be null.

## Decisions and the live view

`groups.blocking` lists owner decisions by risk and age. Each item identifies the run, the source, the
question, what it blocks and who decides. The owner has no recorded name or deadline. A `limit_hold`
comes from Factory now. Other items are `run_decision` entries from One run. Both count towards the
open decision limit and appear in `now.waiting_on_you`. The suggestions group is empty. `other_work`
summarizes moving and queued runs when there are any.

Both answers have the same `new_work`. A queue or Factory stop gives `stopped`. A full decision inbox
gives `decisions_open` with the count and limit. Hotfixes and repairs can pass that limit. Otherwise
`new_work` is null. A project limit affects only the reasons on that project's queued runs.
Queued items follow dispatch order.

- `failed` lists unreplaced runs that changed to failed or not reproduced in the past 24 hours, newest first.
  Gate holds and interruptions stay in the waiting or held lists.
- `overlaps` shows recorded pairs and any safe ordering advice. `files` is null because only a sample
  was recorded. `shared_work` shows actual waits between runs or a `not_checked` notice.
- `providers` gives each configured provider's state and next retry time. A paused separate sign-in has its own
  row without its identifier. Available providers have no retry time.
- A `limit` reason has `binds`. For incomplete dollar totals it explains the known spend, the share of calls
  without prices and the effective attempt or wall time limits. It is null for other metrics, complete
  prices or a hold whose accounting scope cannot be identified.

## Board and run details

`filter.project` and `filter.only` are null when omitted. Each stage includes the filtered total and at most
ten cards, stopped work first. The first stage is Queued, the approval stage is Approval and the last
stage is Approved. `not_shown` counts replaced runs and other closed runs (`cancelled`) for the selected
project. A card can carry an owner `decision` or a Factory stop in `held`. Its `state` is null except for
`failed` and `report_ready`. A failed card has a stop explanation and no hold.

A run includes ordered steps, findings, evidence, messages and terminal commands with explanations.
Its decision repeats the inbox choices. A finding has its own `options` and `decider` when it can be decided.
Otherwise both are null. A disagreement must be open on that finding. Withheld titles can count toward
the total. Message topics are screened and `reply_to` refers to a message number in this answer or is null.

A failed run has the state `failed`, its finish time and the recorded reason in `held`.

On moving runs, cards and steps, `stuck` explains two or more unsuccessful tries in one run since the last
pass. Planning and implementation count failed or timed out attempts separately. Review counts failed
attempts and rounds with blocking findings. Checks count failures by name and exclude baselines.
`since` marks the first failure. `cost` counts the affected calls and is null for checks. Finished runs
and insufficient records have no stuck indication. Only the run detail includes choices for a stuck step.
Cancellation requires a live cancellable worker and no pending cancellation.

## Options and commands

**Treat every string as plain text. Never insert it as markup.** Review commands before copying them into
a terminal. Set `FACTORY_CONFIG` if the absolute path was withheld. Set `OPERATOR` to your operator name
and `REASON` to your explanation when requested.

An option gives a label, a sentence explaining the effect, and a command or null. A null command can
explain a refusal, a choice to do nothing or a step that needs more input. At most one command per list
is recommended, with a reason from recorded evidence. An agent's preference is separate. `options_note`
explains empty lists, busy runs and omitted findings. The console offers no changing decision while another
command holds the run. A stop for a possible secret offers no commands.

| Decision | Available terminal actions |
| --- | --- |
| Approval | Read with `console show ID --findings`. Use `console approve` for the tested revision if eligible. Open reading questions need an explicit `--reading` choice. |
| Technical plan | Read with `console show ID`. Confirm the revision and digest with `console approve --plan`. Adding `--reject` cancels the run. |
| Changes required | Decide findings with `run finding accept` or `run finding reject`, or register a replacement with `run register --supersedes ID`. |
| Dependency review | Use the same finding commands with the revision recorded on the hold. |
| Agent question | Read with `run questions ID`. Use `run answer` with the digest, revision and one `--option` per question in order. Scope changes require an interactive terminal. An over-limit batch cannot be answered. |
| Instruction conflict | Use `run decide-instruction` with the conflict hash to ignore the instruction. This grants no permissions. |
| Manual question or exception | `queue resume ID` removes the pause on an undispatched entry. |
| Limit | `run raise-limit` raises a matching global limit and releases the hold. `run release-limit` keeps the limit. Both explain what can continue and estimate the remaining work before interactive run ID confirmation. If a Metaphor brief is needed, the command checks it. Earlier calls still count. See [provider limits](local-audit.md#provider-limits). |
| Permanent check failure | Fix the cause and use `run register` for a new run. |
| Integration conflict | Resolve the conflict and repeat `run integrate` with the original policy file. |
| Publication | `queue work` can retry a resumable entry when the queue is running and no worker is active. It can start other work. Otherwise repeat the original approval or direct execution as indicated. |
| Architecture decision | Read with `run report show ID`. Use `run report decide` with `--accept` and an option ID or with `--reject`. |
| Product plan | Read with `run report show ID`. Open questions need the original policy. Approve a verified plan interactively with `run report approve` and its hash. |

A decision lists choices for up to ten open, undecided findings, blocking ones first. The run shows the same findings and preserves the total. Criterion, interface and
change-size findings cannot be rejected. For critical findings set `FINDING_SUMMARY` to the exact summary
word for word. The console never inserts that text into a command.

The console checks recorded evidence and checkout directory availability without running Git or contacting
the tracker. A refused approval includes an explanation. The terminal still checks the operator, tracker
criteria, integration of rewrite work, proof files, gate receipts and the clean checkout at the tested
revision. Live checks and later changes can prevent a command from succeeding.

## Errors

An error uses the same version and a fixed message, for example

```json
{"version":1,"error":{"code":"not_found","message":"No such page or run was found."}}
```

| HTTP status | Code | What to do |
| --- | --- | --- |
| 400 or 408 | `bad_request` | Check the address and encoding, then send a complete request. |
| 403 | `not_signed_in` | Open a fresh sign-in link from the local console. |
| 404 | `not_found` | Check the address and run ID. |
| 405 | `method_not_allowed` | Use GET or HEAD. |
| 503 | `busy` | Retry after other reads finish. |
| 503 | `newer_records` | Upgrade the Factory and restart the console. |
| 503 or 500 | `unavailable` | Check the configuration and records. Restart the console if the state folder changed. |
