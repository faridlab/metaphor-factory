# Read console data

The terminal and the local web app read the same Factory records. To read them without starting a server, run

```sh
metaphor-factory console data decisions
metaphor-factory console data now
metaphor-factory console data work
metaphor-factory console data work --project 'Sample project' --only waiting_on_you
metaphor-factory console data run 41
metaphor-factory console data spend
metaphor-factory console data team
metaphor-factory console data releases
metaphor-factory console data production
metaphor-factory console data workspaces
metaphor-factory console data tools
metaphor-factory console data knowledge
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
| `api/v1/spend` | Calls today and this month, reported cost and provider limits |
| `api/v1/releases` | Prepared and past releases, deployments and weekly checks |
| `api/v1/production` | Watcher, services and recent incidents |
| `api/v1/workspaces` | Registered workspaces and spaces with their counts and today's reported spend |
| `api/v1/tools` | Recorded sign-ins and pauses, role tools, trackers and tool servers |
| `api/v1/knowledge` | Files given to agents, recorded solutions and hand-over notes |
| `api/v1/team` | Recent policies, roles, permissions and approval rules |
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
Ranges need at least five comparable results. The estimate uses recorded workflow and model selections only.
It does not resolve a policy from disk or run Git, so a run that has not started can have no range. A started
run is compared by the roles it has called so far, as in `run show`. `cost_estimate` requires complete cost coverage.

Spend, Team, Releases and Production each use a short database snapshot for their
records. Decisions and Now use short queries. A writer can commit between queries.
A long read can block writers. Refresh after a change. Reads do not upgrade older databases.
Fields that require unavailable records can be null.

## Spend

`periods.today` and `periods.month` use the local calendar. The UTC interval starts at
`from` and excludes `until`. Each period gives a total and separate `account_checks` for
provider availability. These checks do not count toward the total or a limit.
The answer has no field for calls before this month.

- Each sum gives reported dollars, calls with and without a price, running calls, input and output
  tokens, and calls missing either token count. No calls gives zero. With calls, a measure is null
  if no call supplied it. Partial sums include only known amounts. Factory does not calculate prices.
- `by_role` shows the recorded role and named agent. Either can be null on older calls.
  Calls without a named agent have a null agent. `by_model` uses the requested model first,
  then the reported model. The provider, model and source are null when absent. Separate sign-ins
  for the same provider, model and source share a row.
- `by_project` gives the workspace and project recorded for the run. Missing names are null.
  `by_issue` groups by tracker and issue and counts distinct runs, including replaced runs.
  The title is null because the store has no issue title. Groups show the highest known cost first.
- `limits` gives each configured metric for all providers (null provider) or for one entry.
  Daily usage includes reservations and time spent on calls across midnight. A day has no run.
  `when_reached` is null without a daily limit.
- For each run, issue or project limit, Factory compares unfinished runs. It shows a reached
  limit first, then the smallest remaining amount. A raise changes the global limit for that run only.
  Project usage needs a consistent recorded project identity or a registered target.
  With no eligible run, `run`, `used` and `reached` are null. Older stores can lack admission data.
- Missing prices or tokens make that measure incomplete. With no known amounts, `used` is null.
  A damaged reservation makes the affected comparison incomplete with null usage and result.
  A reservation affects admission only. It adds no price to the period.

## Team

`configuration` names the file. `looks` lists problems and active substitutions. `roles` shows
the settings for each policy. Factory checks up to 100 policy files, most recent first.
It uses queue requests and direct execution checkpoints with activity in the last 30 days.
Activity includes attempts, recorded status changes and provider switches. The queue has no
entry time. Entries without dated activity cannot establish recent use.

- Each file has the project names from those records. An empty list means no name was recorded.
  Factory compares the file with the last checkpoint digest. A changed file gives a notice
  with the run number and shows the present settings. Without a digest the notice is
  `unverified`. A missing, unreadable or invalid policy has no roles. Policy notices do
  not change the configuration status. Paths inside the configuration folder are relative.
  Other paths show only the file name.
- Factory reads the workflow, provider entries and agent catalogue. It does not run Git or probe
  installations. If routing needs committed files, the selected roles are unknown. A notice
  replaces them. The answer omits `guide_*` rules because project guidance needs Git.
- An unnamed role has a null agent and an explanation in `agent_note`. A named agent has a
  version, responsibilities and SHA-256 digest. Its note is null. Only built-in agents have a
  repository path in `definition`. Imported paths stay private.
- A model is null without an explicit selection or resolved default. An external command can
  have unknown tools or network access. A role has no repair counts unless it implements changes.
  The implementation attempt limit does not bound review calls. A planner makes one call.
- `substitutes` follows policy order. `substitute_in_use` needs a recorded start on an unfinished run.
  The switch time and retry time are null without a readable timestamp and a recorded wait,
  respectively. A notice has null detail or time when there is no safe detail or scheduled change.
- `limits` gives the global run and day costs and call limits. Unset amounts are null.
  The queue has separate total and project decision limits. Each defaults to three.
- `actions` explains 15 operations. A plan needs approval if the policy always requires it,
  the plan has slices or open questions, the estimated lines or file count exceed the size
  target, the estimate exceeds `planning.above_lines`, or a file matches a listed path prefix.
  With [`planning.topics`](planning.md#ask-only-for-the-agreed-topics), a topic replaces slices
  and the size target as a reason to ask. The decision question names the topics.
  A missing setting or policy can leave an action unknown. Fixed rules have no setting key.
  Conditions and precedence notes are null when they do not apply.
- `precedence` and `rules` explain which checks apply. A fixed rule or an unknown policy can have
  no source file. Changes to settings require a file edit. The command is null. Factory does
  not infer task files or project roots for comparison commands.

Both answers show up to 100 items per list. Totals count items before truncation. Role and notice
totals cover the policies checked. Each policy shows up to 100 recent project names.
Names and descriptions can be `[withheld]`. Factory needs a valid configuration.
An empty state folder and an absent state folder both mean no history.
Use `agent list` to inspect available agents and `queue status` to inspect a wait.
The order of instructions starts with security rules, settings and policy. The task comes
next. More local guidance wins for style and process only. Other text gives no permission.
The shorter of the agent and policy time limits applies.

## Releases

Each list gives at most 100 items and the full count. Factory reads the latest selection
for each configured repository. It matches the digest of the saved record, checks the
gate receipts, notes and packages, and checks the saved approval if present. A preparation
folder has the digest of the plan. The selection has the digest of the record.
A missing approval means no approval can be shown. It is also the normal state before
approval. Factory checks each record separately. Unreadable or changed evidence gives
`evidence_changed`. Other required text fields can be empty if the evidence is lost.
Changed inputs also give `evidence_changed`. Prepare the release again. If a saved
approval fails verification, the release shows `signature_invalid` and its approval
step shows `invalid`. No owner or approval time is shown for that step.

- `prepared` gives the selected version, tag, commit, digest, contents, gates, files,
  linked hotfixes and approval steps. File sizes and SHA-256 values are recorded.
  Gate results come from saved checks and the install and upgrade receipts. The build
  receipt identifies the files. It has no separate passing result.
  `previous_version` needs a saved base version. Issue and hotfix titles are null.
  Free notes are not a title field. `tracker` and `run_id` need exactly one run for
  the same checkout, issue and recorded revision or merge commit.
- `steps` separates release approval from production deployment approval. The first has
  no target. A signature shows the role `owner`. The role and time are null without
  corresponding evidence. An approved release need not have a deployment.
  A verified production deployment of the same digest appears in the approval sentence.
  In `past` this gives `deployed`. An approval alone gives `approved`. Otherwise the
  outcome is `not_known`. A damaged record has its own row and explanation.
  Approval fields need a valid saved approval.
- `deployments` groups verified receipt files by target and attempt start. It shows
  the last phase of each attempt, newest first. A verified deployment passed its checks.
  It does not prove that customers received correct results. The environment, previous
  version, start, duration, backup finish and approving role need the corresponding record.
  A test deployment can have no production approval. Each damaged snapshot gives
  one `unreadable` row. Other attempts and intact snapshots remain visible.
- In `prepared`, `database` reports whether migration files `changed` or were
  `unchanged` since the previous release. An `unknown` result explains why,
  including for older or damaged records. Deployment rows use the comparison
  in the deployment receipt. A missing comparison means unknown. Only the newest attempt can
  have a `way_back`. An open rollback proposal must match that receipt and both versions
  for `offered` to be true. A return stops the changes in the deployed version.
  An unchanged comparison means the database is kept. Otherwise the effect on
  the database is unknown. The lost fixes are unknown, so `removes_fixes` is null.
- `weekly` uses the latest saved weekly report and its gate proofs. The week starts
  on Monday. A missing report or configuration gives null. A check with no matching
  result shows `did_not_run` and can have no revision. A damaged report shows a red row and an empty date if the week is lost.
  All `checked_at` values are null. Factory saves no verification time.
- Project and workspace names need a matching registered checkout or a unique Git
  workspace. A target can also name its workspace and project in the hotfix settings.
  A repository name alone does not identify a project.

The read does not call `release show` or `deploy show`. These commands can create
folders, take locks or inspect live state. For each safe repository name,
`check_command` gives `release show REPOSITORY`, even for damaged evidence.
It checks the release again and can refuse it. For a signed approval, also check
`confirmation.verified`. A false value means the signature did not verify.

## Production

Factory reads the watcher summary, saved target readings, gaps, incidents, recoveries,
rules, notices, hotfix events and deployment receipts. It does not read `watch_evidence`.
It does not start a watcher, probe, recovery, tracker or provider. It does not call
`hotfix show` or `hotfix status`. Those commands can record observations.
Each list shows up to 100 items and its full count.

- A watcher that never started has no heartbeat or stale interval. Only a deliberate
  stop can have an off reason. A running watcher needs no action. Otherwise use
  `watch status` to inspect it. Gaps are recorded periods without measurements.
- A target needs a live, ready watcher and a recent reading to show health. Otherwise
  health is unknown. The reading time and start of lost visibility need saved times.
  Version and deployment time come from the last verified deployment. They are null
  without that evidence or if the current receipt is damaged. An older snapshot
  cannot replace a damaged current receipt. Project and workspace use the same match as Releases.
  Only an applicable signed test rule has an expiry. Production always needs approval
  for each recovery. A target without recovery settings only has monitoring.
- Open incidents include those still settling. Closed incidents cover seven days.
  Times of renewed service and closure and the close reason need a recorded event.
  `watching_until` is null. Settling depends on further readings. The watcher does
  not measure wrong customer results, so `still_wrong` is null.
- Signals show first and last times and counts. A cause needs a saved model estimate.
  It includes the model's unknowns and confidence if present. There is no recorded
  repeat test for an incident. No estimate means a null cause.
- A recovery step needs a recovery row. Its state is `proposed`, `approved`, `running`,
  `confirming`, `recovered` or `stopped`, as recorded. A refusal before a plan can
  have no versions. A proposed rollback requires unchanged migration files. Other
  steps have no database comparison. Later fixes that a rollback would remove are
  unknown. There is no safe general command for a manual restore. Thus `goes_with_it`
  and `by_hand` are null. Authority, approval, preparation, start and finish need
  matching records. A standing rule has no individual approving operator.
- A fix needs a recorded hotfix run. Steps show saved events. An owner statement can
  have a role and a confirmation method. Other events have neither. Operator names
  are always null. A notice has no send time until delivery is recorded.
- Follow-ups separate the incident ticket, estimate run and any hotfix follow-up.
  Ticket and run numbers need saved links. Commands inspect the run or incident.
  Tracker state and URL are null. Factory does not contact the tracker for this view.

## Workspaces

The answer lists every registered workspace with its spaces and connections, as `workspace show`
records them. With nothing registered the lists are empty and the counts are zero. It carries names,
counts, amounts and the registry's own entries, and no text written by a run. It holds folder paths
and client labels, so treat it as private. A value that must not be shown reads `[withheld]`. The
sign-in folder is never included.

- `runs_moving` and `decisions_waiting` count the same runs as `api/v1/now` and `api/v1/decisions`.
  `decisions_waiting` counts runs only: a recovery approval or a stopped watcher belongs to no run, so the sum
  over all spaces can be lower than the number of items on Needs you. That difference is right.
  Work that no registered space can be given is under `unassigned`.
- `spend_today` counts calls and reported cost as described above.
- `folder_state` says whether the folder still holds the same repository. Reading it runs Git in
  each registered folder.
- `paused` lists providers that the live view reports as paused or waiting for a check.
- `reaches` is null. Factory does not work out which changes reach another space.
- `add` and `change` are terminal commands. Set their shell variables before running them.

## Tools and access

The answer carries only what the records and the configuration state. It never includes a sign-in folder,
an account name, email or identifier, or any key or token. With no recorded sign-in, role tools,
tracker or tool server, the address answers 404 `not_found` and the page says it is not available.

- `sign_ins` has one row for each provider and each space whose own, borrowed or machine sign-in was
  recorded. A space left at the default has no row. `source` says where the sign-in comes from and
  `paused` when the provider asked to wait. Who gave it, when it ends, its uses and what it may do are
  not recorded, so those fields are null or empty.
- `role_tools` follows the roles of `api/v1/team`, one entry for each role and policy. Whether a tool
  asks first is not recorded.
- `connections` lists the trackers recorded for spaces. Factory does not contact them, so `connected`
  and `open_items` are null.
- `tool_servers` lists the servers registered in the configuration. `state` is null because each run
  decides whether it gets one. `writes` is zero: Factory refuses a tool that is not marked as reading.
- `role_access` is empty. `looks`, `access_mode`, `held` and `requests` are null: Factory does not
  record them yet.

## Knowledge

The answer carries only what the records hold. With no saved context, solution record or hand-over note,
the address answers 404 `not_found` and the page says it is not available.

- Every entry names its `project` as a registered space or a workspace and project, or null when no
  record says. `scope` names one project only if every entry belongs to it.
- `sources` lists the instruction files, decision records and project files listed in the saved contexts
  of the newest 200 runs. Only paths are taken, never file contents. A saved context over 1 MiB is
  skipped. One read takes at most 32 MiB of contexts, newest runs first, so older runs can be left out. `read_at` is when the latest such
  context was saved. Factory does not check whether a file changed since, and nothing switches a file
  off, so `stale`, `changes_since_read` and `on` are null. There is no recorded code index.
- `memories` lists [solution records](solutions.md) that were not withdrawn, including ones private to
  their checkout. An operator writes them, and no acceptance step is recorded. A record is `in_doubt`
  when a production error or the operator's fault list names its run. Factory runs no Git here, so it
  does not check whether the recorded commit can still be reached.
- `handovers` lists the hand-over messages of the newest 200 runs. Their evidence is not read.
- A damaged record does not hide the others. A solution whose text cannot be read has the status
  `unreadable`. A record whose source run cannot be read is `in_doubt`, without its run number. A
  damaged context file, and a hand-over note of a run that cannot be read, are left out.
- `waiting`, `lookup`, `report`, `gaps` and `start` are null. Factory does not record them.

## Decisions and the live view

`groups.blocking` includes run decisions, limit holds and two service decisions.
The owner has no recorded name or deadline. A production recovery comes first.
With service decisions present, the other entries follow waiting time.
The total and the Now summary include service decisions. The run list in Now and
the queue decision limits count only runs. Suggestions are empty. `other_work`
summarizes moving and queued runs when there are any.

- `recovery_approval` requires an open incident waiting for approval. Read the
  proposal first with `recovery show ID`. Factory checks the saved proposal,
  target, approval settings and live watcher before it offers approval. It does
  not call `recovery approve` during the read. If the check fails, the approval
  option gives the reason and no command. Production approval requires the
  owner's Touch ID check at the terminal. The watcher then runs the approved step.
  A fix requires a ticket, hotfix settings and no conflicting fix, grant or run.
  The terminal still checks the tracker and checkout.
- `watcher_stopped` uses the notification heartbeat limit. A watcher that never
  started or was switched off has no such entry. No service health or recovery
  is measured during a stop. With watcher and notification settings, use
  `watch run` to start it again. Leaving either decision open runs no command.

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
a terminal. Commands quote the absolute path of the selected configuration so that
they work from another folder. Other local paths stay private.
Set `FACTORY_CONFIG` if the configuration path was withheld. Set `OPERATOR` to your operator name
and `REASON` to your explanation when requested.

Each option has a label, a sentence, a command or null, and a boolean `refused`.
This includes finding options and the watcher action. Only an action that Factory
refuses now has `refused: true`. Its command is null and its sentence says why.
Leaving work on hold or answering questions can also have a null command.
These choices have `refused: false`. At most one command per list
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
