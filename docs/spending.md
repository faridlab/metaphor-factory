# Spending and time estimates

Factory answers three questions from its local history. Each spending report or estimate uses one snapshot. None of these answers starts work, changes a limit or makes an approval decision. The examples show selected fields from the JSON.

## What did we spend?

```sh
metaphor-factory spend
metaphor-factory spend --day 2027-01-02
metaphor-factory spend --month 2027-01
```

The default is today on the runner. The period starts at local midnight and ends just before the next day or month. The output gives both boundaries in UTC. A call belongs to the day it started, even if it ended after midnight.

```json
{
  "total": {
    "attempts": 2, "cost_usd": 0.0125, "complete": false,
    "without_cost": 1, "running": 0, "tokens": 4200, "tokens_complete": true
  }
}
```

Here both calls reported tokens. Only one reported a price. The amount is the provider's own estimate. It can differ from your invoice. Factory never prices tokens itself. Codex can report tokens without a price. Some tools report neither. A running call usually has no usage yet.

A missing amount is `null`. A partial sum includes the values that are known. Check `complete`, `without_cost`, `tokens_complete` and `without_tokens`. Tokens count input plus output. A period with no calls has a complete zero total. Calls that never started are excluded.

Each list groups the same calls. Read one list at a time.

- `by_role` shows the job and agent.
- `by_model` uses the requested model first. It falls back to the model the provider reported. Check `model_source`.
- `by_feature` combines all runs for one tracker and issue number, including replacements and slices. Factory has no title or parent issue in this history.
- `by_project` shows workspace and project names. Missing names stay visible as `null`.

Account checks during a provider pause can also cost money. They appear separately in `limit_checks`. They are outside both `total` and the provider limits.

## What might a new run use?

```sh
metaphor-factory plan --policy policy.json --root .
```

```json
{
  "estimate": {
    "known": true,
    "active_seconds": {"low": 60, "typical": 95, "high": 180, "runs": 8},
    "cost_usd": {"low": 0.01, "typical": 0.04, "high": 0.08, "runs": 7, "complete": false}
  }
}
```

Factory looks for earlier runs with the same workflow ID and the same provider and requested model for implementation and review. A switch within either role rules out that run. An unnamed model matches only another unnamed model. For reports, Factory checks the saved workflow digest and uses the saved agents or prompt templates to identify the two roles. It does not compare effort or task size.

Factory first looks in the same source project. Moving the source changes its identity. With fewer than five matches it tries all projects. It uses up to 50 of the newest matches. See `basis` for the selection and run IDs. Only runs that reached an owner result count. These include approvals, proposals, requests for changes, reports and faults that could not be reproduced. Leaving out failures and early stops can make the estimate optimistic. See `basis.left_out` for the counts.

Each measure needs five complete records. A missing configuration, unreadable history or too few matches gives a reason. The low and high values are the 10th and 90th percentiles. The typical value is the median. Factory uses nearest rank. With fewer than ten records the ends are the minimum and maximum.

Factory records times in whole seconds. Active time counts provider calls and checks. Overlapping work counts once. It excludes waits for people, limits and slots. It also leaves out short pauses between steps, such as preparing the checkout or starting tools. The time on the clock is usually a little longer.

Provider time adds each call separately, including parallel reviews. Broken or unfinished intervals cannot supply a historical time.

A role needs a price for every call in that run. An unused role costs zero. See `roles` for missing prices. The total uses only roles with enough data. Factory adds these costs within each run before taking percentiles. A partial amount can cover review alone. If no called role has a known cost, the total is `null`.

`warnings` compares the range with run limits and today's balance for cost, tokens and provider time. Even the low end exceeds the limit for `above`. Only the high end exceeds it for `may_exceed`. Check `not_compared` for limits that could not be assessed, including individual providers and issue or project limits.

## How much work remains?

```sh
metaphor-factory run show 7
metaphor-factory queue list
```

```json
{
  "remaining": {
    "state": "running",
    "step": {"role": "review", "number": 1, "active_seconds": 12},
    "seconds": {"low": 5, "typical": 14, "high": 45, "runs": 6}
  }
}
```

Before dispatch or after release for a fresh start, the range covers the full run. A missing queued policy can leave that row unknown. Once work starts, Factory compares only roles used so far. Adjacent calls in one role form a step. Parallel reviews count as one step. Compatibility calls do not start a step.

Factory measures work from the same step in earlier runs. It subtracts the current active time in that step. An open call counts up to its timeout. At least five longer examples must remain. A slow run can outlast its examples. Waiting and finished runs have no time range. Factory cannot predict when a person will respond.

For [shared workspace budgets](workspaces.md#set-a-shared-workspace-limit), `metaphor-factory console usage` shows the current counters by registered name under `workspace_limits`.

## Set a daily budget

Add the following setting to the operator's `factory.json` alongside `state_dir`.

```json
{"provider_limits": {"day": {"cost_usd": 25, "attempts": 40, "wall_seconds": 7200}}}
```

The `budget` in every spending report covers **today**, even for a past month. A null metric means no limit was set. Check `providers` for limits on individual registry entries. The budget includes reservations for running reviews. Wall time counts only the part of each call since midnight. If `complete` is false, `left` is the most that can be left. Set time or attempt limits too when prices are missing.

Factory checks the budget before each call. At the limit it refuses the next call. Running calls may finish. The stop text names a `run raise-limit` command for each global limit that blocks the next call. When the current budget permits a retry, for example after the daily limit resets, it names `run release-limit`. Enter the commands in your own terminal and confirm the run ID. See [provider limits](local-audit.md#provider-limits).
