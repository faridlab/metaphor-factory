# Continue a run with an approved substitute

A provider outage can interrupt implementation or patch review. To let Factory continue the same run, approve an ordered list for each role that may change. Without `providers.fallback`, Factory keeps the original provider and its usual failure or hold.

## Setup

Register the permitted entries in the operator's `factory.json`. An explicit array replaces the built-in registry. This example uses three entries and opts Claude into implementation.

```json
{
  "providers": [
    {"id":"codex","adapter":"codex","roles":["implement"]},
    {"id":"claude-writer","adapter":"claude","roles":["implement"]},
    {"id":"claude","adapter":"claude","roles":["review"]}
  ]
}
```

Add the following section to the execution policy. Replace the model names and versions with ones you verified. This example explicitly allows two different Claude models to work on the same run if Codex fails. An owner who requires different adapters must also provide an independent substitute reviewer when a change would put both roles on Claude.

```json
{
  "providers": {
    "current": {
      "implement":{"provider":"codex","model":"primary","accepted_tool_version":"0.180.0"},
      "review":{"provider":"claude","model":"review-model","accepted_tool_version":"2.1.358"}
    },
    "allow_same_adapter": true,
    "fallback": {
      "implement":[{"provider":"claude-writer","model":"write-model","accepted_tool_version":"2.1.358"}],
      "review":[],
      "rate_limit_wait_seconds":300
    }
  }
}
```

The plan shows the approved lists in `substitutes`, with the switch reasons and rate limit wait. In this example, `substitutes.implement` lists `claude-writer` with model `write-model` and tool version `2.1.358`, and the empty review list is omitted.

Each list is optional and holds up to four model selections. Supply at least one substitute. Use an ID only once per role, including the current choice. Each selection pins its own tool version and may use the registry's default model. Factory validates every listed entry, role, model and isolation requirement before dispatch. It checks the live tools and models of the selected pair before work. A switch clears cached compatibility checks.

Use plain implementation and patch review. A substitute cannot preserve the permissions and context of reports, planning, hidden scenarios, review with files, parallel reviewers, bound agents, extension gates, skills or MCP tools. Factory refuses these combinations and refuses fallback lists inside routing profiles. See [provider roles](provider-roles.md) for the tool permissions of each profile.

## When a switch is allowed

Factory uses the configured retries for retryable failures. A limit pauses the adapter immediately. It recognizes the following reasons.

| Audit reason | Evidence |
| --- | --- |
| `not_installed` | The probe could not find the executable. Other I/O errors do not qualify. |
| `signed_out` | The probe reports unavailable authentication, the synthetic compatibility check reports a required sign-in, or a failed call reports HTTP 401. Claude also reports `no_credential` in its failed result. |
| `unavailable` | A failed call reports HTTP 500–599. Claude also reports `connection_failed`. Codex can lose its connection or report exactly `Selected model is at capacity. Please try a different model.` |
| `rate_limited` | A failed result reports 429, Codex reports a recognized usage or rate limit, a generic adapter reports a rate limit, or the selected adapter already has an active pause. The wait rule below applies. |

Claude must report an error in the final result. Claude assistant text and retry notices do not establish an outage. For Codex, Factory reads only top-level `error` and `turn.failed` events. It recognizes the leading status in `unexpected status NNN ` and can remove one exact `Reconnecting... N/M (...)` wrapper. Unrecognized messages from other CLI versions remain unknown failures. Model text, tool output, repository contents and stderr from role attempts cannot authorize a switch.

Factory lets Codex reconnect during a compatibility check, implementation or review. If Codex repeats the last recognized reconnect cause as its final error or exits while still reconnecting, Factory treats the service as unavailable. Progress or activity clears the reconnect state. A different final error is judged on its own. Waiting for the network until the timeout never triggers a switch.

A Codex login probe can report an unknown status even with an environment key. With fallback enabled, an unknown status forces a fresh synthetic check.

### Rate limits

Set `rate_limit_wait_seconds` from 0 to 604800. The default is 300. Factory switches only if the remaining wait is **strictly longer** than this setting, or the setting is zero. For a limited account, `until` is the latest of the pause deadline, the next check and a plausible reset. The account stays closed even when the check is due. Factory tries an approved substitute before claiming a queued run. A wait needs a [successful check](local-audit.md#waiting-for-a-provider) only for work that still needs that account.

Factory uses future resets up to 35 days away to schedule checks. When a call fails, the switch decision uses the later of `until` and a provider reset up to 366 days away. Claude can supply Unix seconds in `resetsAt` on the last rejected notice before a failed 429 result.

Codex limits end the attempt at the first matching error, even inside a reconnect notice. Alongside structured limits, Factory recognizes these messages from Codex CLI 0.180.0.

- `You’ve hit your usage limit.` followed by plan advice, or `You’ve hit your usage limit for Some Model. Switch to another model now` with the affected model’s name.
- The [recorded messages](../tests/fixtures/provider-events/codex-limit/) for workspace credits, workspace spend caps and exhausted API quota. These must match in full.
- HTTP 429, including `exceeded retry limit, last status: 429 `, and messages starting with `rate limit exceeded: `.

A stream limit ending in `Please try again in <seconds>s.` gives a Codex reset. Factory rounds decimal seconds up and ignores milliseconds, minutes and delays over 366 days. For scheduling only, Factory reads a plan or single-model limit ending in `try again at 2:53 PM.` or `try again at Jan 8th, 2027 2:23 PM.` using the host system zone when `TZ` is unset. A time alone means today. Up to two minutes late counts as now. Other past times and invalid dates are ignored. A different provider zone or a daylight saving change can make the estimate wrong. The first 429 notice can omit the delay, and Factory does not wait through retries to learn it.

Plan, model, workspace and quota limits start a 300-second pause. With the default wait of 300, that pause alone keeps the run waiting. A setting of 60 allows a switch while more than 60 seconds remain. Zero allows a switch even when the wait is unknown. A switch leaves the pause in force for every entry using that adapter.

## Independence and limits

Factory moves only forward through each list. IDs must differ. Adapters must differ unless the owner enabled `allow_same_adapter` and the models differ. The reviewer must be independent of the selected implementer and every implementer that completed an implementation attempt in this run.

When a new implementer conflicts with the reviewer, Factory looks for the next independent reviewer. It records both changes together, with `review_independence` as the reviewer's reason. If necessary it tries the next implementer. When no candidate can be reviewed independently, Factory holds the run and preserves any existing pause. Exhausting the failing role's list leaves the original failure or hold in place.

A refusal, HTTP 400 or 403, a forbidden operation, a tool or sandbox violation, a changed version, an unknown model, a malformed or incomplete response, cancellation, unconfirmed cleanup, a failed gate, a blocking review, a secret or an out-of-scope edit cannot trigger substitution. Budget limits cannot trigger it either. Attempts across all providers count toward the existing run, issue, project and day limits. Entry limits still apply to each entry separately. Metered compatibility checks still consume budget.

## Inspect and resume

Use `metaphor-factory run audit "$RUN"` to inspect `provider_switches`. Each row names the role, old and new IDs, reason, known wait, starting revision, failed attempt when present, first substitute attempt and time. A probe can fail before an attempt exists. The first role attempt adds a `substitute_started` event in the console. Factory prints each change on standard error and includes it in the pull request. The handoff names the active pair.

`console show` and `console approve` list each switch with the role, both provider IDs and the reason so you can check who did the work before confirming. Version 2 of the [signed run approval](approval-presence.md) covers those switch details and the provider ID, adapter and requested model of every completed implementation and review attempt through the approved review. Version 1 approvals remain valid without this protection. Check `covers_providers` in `run audit` for each proof.

A switch appears in the audit without stopping the run. If a substitute fails or hits a provider limit, the stop reason describes the last failure and notes the substitution. For `review_independence`, approve another independent reviewer under `providers.fallback.review` and register a new run.

The substitute receives fresh context at the last checkpointed commit, or the approved base before the first commit. A reviewer change keeps the implemented revision. Factory preserves unfinished tracked and untracked edits under `run-<id>-held-*/worktree` in the state directory. **Review these archives manually for retention and sensitive content.** Keep useful work before removing any archive.

If a provider check triggers a switch before the first checkpoint, Factory reuses a native baseline only when its inputs, receipt and log still match. A pass qualifies for either baseline mode. An ordinary nonzero exit also qualifies for `observe`. Other results and external checks run again. Progress shows `reused`, and `reused_from` in the new receipt points to the archived source. A fresh dispatch or a retry before the first checkpoint runs the baseline again.

After an interruption, use `metaphor-factory run resume "$RUN"` for a claimed run. Manual and automatic [limit releases](local-audit.md#provider-limits) keep the recorded choices and resume matching committed work. A pending switch archives the checkout and rechecks the providers. Factory can reuse finished review passes if the commit, prompt, policy and provider are unchanged. A provider CLI update alone does not invalidate a pass. The final synthesis always runs again. A provider switch invalidates saved passes. Earlier calls still count. A crash before a switch commits leaves the previous choice in effect. Restore the approved policy and registry if a recorded ID is missing or a pinned input changed. See [recovery](recovery.md) for process checks.
