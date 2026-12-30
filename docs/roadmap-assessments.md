# Factory roadmap assessments

The baseline is the accepted local Factory 0.1.0 package. Each assessment records a decision and the evidence that would justify implementing the feature.

## Parallel execution and routing

DIT #32 · Keep the sequential workflow and explicit provider roles.

The two approved documentation tasks are concrete candidates for overlapping work because Reelay and Serpa use different repositories and fixtures. The local audit reports the following wall-clock time for provider attempts.

| Workload | Implement | Review | Total provider attempt time |
| --- | ---: | ---: | ---: |
| Reelay × Etalase, DIT #5 run 2 | 65 s | 16 s | 81 s |
| Serpa admin, DIT #6 run 3 | 26 s | 12 s | 38 s |

For these two runs the serial sum was 119 seconds of provider attempt time. Perfect overlap of the two independent sequences would save at most 38 seconds on that measure. This is an upper bound, with gate duration, queueing, shared host load and operator review outside the measurement. Token usage, cost and remaining quota were unavailable. The sample provides no comparison of model quality or evidence for automatic routing.

The existing write lease, DIT claim and state-database execution lock provide the baseline. A parallel scheduler would require an exclusive writer per canonical checkout, a live DIT claim per issue, and leases for fixtures with shared volumes or ports. Keep gates and independent review ordered within each run. Grant one concurrency slot per provider and target initially, record wall-clock duration and contention, and use policy timeouts and attempt limits as the budget until a provider supplies reliable usage data. Keep monetary limits operator-defined.

If a provider is unavailable, hold the run and surface the reason. A future fallback must have an explicitly approved provider and equivalent role, context and permissions. Require a fresh review after an implementation changes. Revisit parallel scheduling when recurring independent tasks spend measurable time waiting and a controlled comparison shows lower end-to-end latency with the same gate, review and isolation outcomes.

## Extensions, MCP and CI

DIT #33 · Keep native command gates and existing integration contracts. Assess each proposed extension on its own demand.

| Integration | What exists | Candidate contract and reason to revisit |
| --- | --- | --- |
| Plugin SDK | Factory has typed provider adapters and explicit native and Orcargo operations. Metaphor already publishes a tool capability interface within its CLI. Reelay and Serpa passed gates using their own commands. | Reuse existing Metaphor operations where they fit. For an out-of-process Factory plugin, declare an API version, capabilities and required permissions. Send bounded requests and accept typed results tied to the workspace, target and tested revision. Revisit when at least two projects require the same capability and native commands duplicate significant glue. |
| MCP | Factory selects the role context and runs the reviewer with tools disabled. Committed rules, DIT and the tested diff covered both pilots. | Pilot a single allowlisted, read-only tool with named roles, argument schema, repository scope, bounded responses and redacted call records. Keep authentication in the operator-controlled server. Revisit when a recurring context question needs data unavailable through the existing local tools. |
| CI | Native checks already yield revision-bound receipts. Serpa has its own release workflow. Factory's browser and Morse checks use a local disposable fixture. | Accept a receipt from an operator-approved CI project and job. Verify repository, job identity, commit, policy, gate, outcome and artifact provenance. Keep a separate status for unavailable or stale evidence. Revisit when multiple branches require the same CI check before review or local execution becomes a repeated bottleneck. |

CI and MCP data remain inputs to the workflow. DIT completion still requires the current review and the operator's approval of the exact revision.
