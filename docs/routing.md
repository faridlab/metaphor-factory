# Route a change by profile

Routing is optional. Without `routing`, Factory uses the policy's existing agents, provider arguments, review passes and repair limits. Local reports keep their fixed roles. Factory ships no model choices for the three profiles because comparable measurements are still missing.

## Choose the profiles

Run the [benchmark](benchmark.md) on representative, sanitized tasks. Compare pairs on the same cases, revisions and repetition counts. Check hidden tests and scope first. For review, compare planted faults found and false findings. Then compare time and reported cost for the candidates meeting your quality bar. Check for missing usage before treating a candidate as cheaper.

For example, if a faster writer passes the same small cases and stays in scope, copy its measured `current` pair into `routing.economy.providers.current`. Use the pair that held up on mixed tasks for balanced. If an extra review pass found real defects on larger tasks, put those review focuses in quality. Repeat the benchmark when tool versions change. The bundled scripted examples only test the measurement process.

Add the following fields to a change policy. Replace the illustrative provider IDs, versions and effort with measured settings. Here each provider ID refers to an entry with a model in the [operator registry](../README.md#select-provider-versions). You can also set `model` on each role. Keep agents, providers, reviewers and remediation inside the profiles. The policy's `parallel.max` still bounds concurrency.

```json
{
  "parallel": {"max": 2},
  "routing": {
    "task_size": "small",
    "sensitive_paths": ["src/billing"],
    "allow_fallback": false,
    "economy": {
      "agents": {"implement": "backend-engineer", "review": "code-reviewer"},
      "providers": {"current": {
        "implement": {"provider": "fast-writer", "accepted_tool_version": "1.0", "effort": "low"},
        "review": {"provider": "reader", "accepted_tool_version": "2.0"}
      }}
    },
    "balanced": {
      "agents": {"implement": "backend-engineer", "review": "code-reviewer"},
      "providers": {"current": {
        "implement": {"provider": "writer", "accepted_tool_version": "1.0"},
        "review": {"provider": "reader", "accepted_tool_version": "2.0"}
      }},
      "remediation": {"gate_attempts": 1, "review_rounds": 1}
    },
    "quality": {
      "agents": {"implement": "backend-engineer", "review": "code-reviewer"},
      "providers": {"current": {
        "implement": {"provider": "writer", "accepted_tool_version": "1.0", "effort": "high"},
        "review": {"provider": "reader", "accepted_tool_version": "2.0"}
      }},
      "reviewers": ["correctness", "security"],
      "remediation": {"gate_attempts": 2, "review_rounds": 2}
    }
  }
}
```

An omitted or empty `reviewers` list means one ordinary review. Two to four distinct focuses use the existing independent passes with the same review agent. Omitted repair limits are zero. Workflow limits can tighten the selected limits. For example, the shipped refactoring workflow disables repairs.

## Check the decision

```sh
metaphor-factory plan --policy policy.json --root . --base HEAD
```

Use the same repository and commit as the run. The defaults are the current directory and HEAD. Factory reads the committed tree without starting providers. It counts distinct files under the writable paths and the folders that directly contain them, excluding the repository root. An absent target counts as a proposed file. Overlapping paths count once.

| Fact | Minimum automatic profile |
| --- | --- |
| Small feature | economy |
| Medium task, bug fix, refactor or custom workflow | balanced |
| More than 3 files or 1 folder | balanced |
| Large task, more than 12 files or 4 folders | quality |
| Sensitive scope | balanced, even with an override |

The highest applicable minimum wins. Set `task_size` to `small`, `medium` or `large`. Factory retains its sensitive name checks and also checks path components for auth, permission, security, credential, password, secret, token and migration, ignoring case. The operator can add repository-relative prefixes in `sensitive_paths`. A prefix inside the writable scope counts even before it exists. A newly discovered sensitive path outside the expected files or explicitly sensitive roots holds the run for owner review. Check the scope and register a fresh run with the sensitive path declared.

To override the automatic choice, add `"override": {"profile": "quality", "operator": "owner", "reason": "Check concurrency across two callers"}` inside `routing`. The operator supplies the attribution. Keep the reason free of secrets. A sensitive economy override blocks dispatch.

The plan lists facts, reasons, rejected profiles and effective settings. Missing registry IDs, incompatible provider assignments and IDs listed in `routing.unavailable_providers` count as unavailable. Only `allow_fallback: true` permits the next available higher profile. If none qualifies, the plan shows the rejections and execution stops. Live installation, authentication, version and model checks still run at dispatch. A failed live check stops the run. Declare the unavailable ID and preview a new run to change the route.

`routing.allow_fallback` selects a higher profile before dispatch, while [provider fallback](provider-fallback.md) changes a role within a run and cannot be configured inside a routing profile.

Execution prints the decision on stderr and saves it in the checkpoint. Use `run audit` to inspect the selected profile and any override. Resume checks the pinned facts, policy, providers, agents and workflow before continuing.

## Compare finished runs each month

```sh
metaphor-factory health profiles --month 2025-02
```

The read-only report groups routed runs by the UTC month of their last finished attempt. It includes approved runs, changes required, failures, cancellations and unreproduced bugs. Pending approvals and holds are excluded. Acceptance without change means owner approval with no repair round or predecessor run. Repairs use the highest round number minus one. Findings count each recorded review round, or the final review for runs without round receipts. Seconds span the first attempt start through the last finish, including waits between calls. Cost sums available USD amounts and stays null when none were reported. Check `attempts_without_cost` for partial coverage.

Groups under ten runs show `too_small: true`. This is a screening threshold. Compare similar tasks and profile definitions before adjusting a policy. The report never changes defaults.
