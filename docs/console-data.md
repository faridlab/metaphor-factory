# Read console data

The terminal and the local web app read the same Factory records. To read them without starting a server, run

```sh
metaphor-factory console data decisions
metaphor-factory console data now
metaphor-factory console data work
metaphor-factory console data work --project 'Sample project'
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
| `api/v1/runs/41` | One run, its steps, findings, evidence, messages and terminal commands |

Use `encodeURIComponent` on the project name. A literal plus sign stays a plus sign. Only the work address
accepts a query, with one `project` parameter. The server accepts GET and HEAD on IPv4 loopback and checks
the session cookie, host and request origin. HEAD omits the body. No HTTP request runs a displayed command.

## Answers

A successful read has version 1 and a UTC read time. For example, with no pending decisions the server returns

```json
{"version":1,"read_at":"2027-01-02T04:42:00Z","person":{"name":null,"role":null},"data":{"decisions":[]}}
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

Lists with `items` include a numeric `total`. A stage shows up to ten cards, stopped work first. A finding
can count toward the total even when its title was withheld. A card waiting for the owner carries a
`decision`. A Factory or limit stop appears in `held`. With a database present, a disabled overlap check gives one `not_checked` notice.
Queued runs are in the worker's order, hotfixes first. A hotfix or a repair does not wait for the limit of open decisions.
Each read uses short queries so a writer can commit between them. Refresh to see later changes.

**Treat every string as plain text. Never insert it as markup.** Review commands before copying them into
a terminal. Commands include the absolute configuration path when safe. Otherwise set `FACTORY_CONFIG`
to that path first. Approval still requires the operator and the existing evidence checks.

## Commands

Commands describe the recorded state at read time. Refresh after a change. Set `OPERATOR` to your
operator name before approval. When the records rule out approval, the run includes an `approval`
evidence entry with `passed: false`, no timestamp and a reason. The answer never chooses a reading
response or confirms that a previous process stopped.

The console checks the latest review, unresolved findings, completion, recorded criteria and proof
without contacting the tracker or reading the checkout. The terminal still verifies the operator,
live tracker criteria, integration of rewrite work, proof files and gate receipts, and the clean
worktree at the tested revision. These checks and a change of state can prevent approval.

Use `run release-limit ID` for a manual limit hold. It asks you to confirm the run ID and restarts
work from the base on the next dispatch. An automatic wait needs no release. If the operator paused
automatic continuation, `queue resume ID` lifts that pause. A pending cancellation prevents release.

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
