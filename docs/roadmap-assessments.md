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

## Repository knowledge retrieval

DIT #34 · Keep repository search, DIT context and approved briefs as the retrieval baseline.

| Question | Result from the existing tools |
| --- | --- |
| What must the Etalase walkthrough prove? | Search in the approved Reelay widget guide found the CSP directives and the expected guest HTTP 201 with the fixture store. DIT #5 connects that guide to the tested revision and approval. |
| Which runtime and test command does Serpa require? | Its package manifest names the Node floor, pinned pnpm and Vitest script. The DIT #6 context page returned the versioned issue and readiness envelope, which leads to the run and rerun evidence. |
| Which code records approval, and who calls it? | DIT symbol search located `Store::approve`. DIT users returned no result for the bare method name. A repository text search found its CLI caller and the workflow and supervisor tests. |
| Where is the reason for requiring Orcargo in the pilot? | The MVP decision names the preflight and health requirements. DIT #26 records the acceptance evidence. The Reelay brief map also passed its check for seven apps, so a brief can continue to link the relevant rules and project context. |

Use exact search for identifiers, paths and configuration. Use DIT for ownership and decision history, the code index for relationships it can resolve, the brief for task context, and architecture decisions for rationale. Keep revision and path references with any answer.

Revisit semantic retrieval when repeated questions span repositories and the baseline fails to find the right decision or takes appreciable operator time. Collect real questions and expected source locations, then compare source accuracy, time to a usable answer, and scope leakage. Index only approved roots at identified revisions. Exclude credentials and local artifacts by default and expire results when the indexed revision changes.

## Team collaboration and remote execution

DIT #35 · Adopt shared task coordination when a team needs it. Keep Factory execution local for the current workloads.

| Option | Deployment and access tradeoffs | Revisit when |
| --- | --- | --- |
| Local Factory and team DIT | One operator retains the checkout, provider credentials, worktree and local evidence. DIT can coordinate ownership and comments across people. The installed DIT supports a team server behind a reverse proxy, with signed-in aliases and changes attributed to those aliases. A shared tracker needs its own access decisions and owners should share redacted receipts from local runs. | A second operator needs shared claims or approvals across the same tracker. Trial a shared DIT workspace before adding remote execution. |
| One remote worker | A dedicated host can provide an isolated test runtime and stable network. It introduces a worker identity, an access-controlled queue, a separate credential store, artifact transfer, and failure modes when the worker disconnects. Bind each lease to a checkout, revision, target and policy. Require idempotent dispatch, cancellation acknowledgement and a verified return path for evidence. | A recurring gate needs a dedicated environment, a local host cannot keep up, or work is repeatedly lost during operator handoff. Measure the delay or failure rate on a single-worker trial. |
| Distributed workers and self-hosted control plane | A central scheduler adds routing, identity management, worker upgrades, audit retention, backups and tenant isolation. Use project-scoped access and separate permissions for task editors, runners, reviewers and approvers. Keep human approval bound to a revision and make every worker and target explicit. | Multiple teams have sustained queue contention and a single worker cannot meet the measured need. Require a funded operator, an access and recovery drill, and an accepted isolation design. |

The approved Reelay and Serpa runs used local worktrees and different checks. Both returned evidence and approvals without sending work to another host. A remotely viewed task board and remote execution have different access requirements. Keep the terminal console local while team demand is limited to coordination and shared evidence.

## Visual workflow builder

DIT #36 · Keep versioned policy files and the terminal console. Consider a read-only workflow view before authoring.

Reelay × Etalase used two environment health checks followed by native widget checks and a browser and Morse walkthrough. Serpa used native lint, build and test gates. Both used the same implementation, checks, independent review and approval sequence. The differences fit the current policy file and do not establish a demand for editing graphs.

An operator could use a workflow view to explain why a gate is holding the run, compare gate sets for two environments, or show a reviewer the path from a tested commit to approval. The console already displays run phases, gate receipts and approval. Trial a read-only graph for explaining dependencies once there is a real workflow that the console cannot describe clearly.

A future edit model needs versioned definitions with stable step IDs, typed inputs and outputs, dependencies, declared permissions, timeouts and retries. Runtime records need to identify the exact definition and policy digest, revision, environment, gate receipts and actor. Validate cycles, missing references, incompatible inputs and unauthorized steps before execution. Require mandatory gates and independent review on each path to approval. An editor should preview the policy diff and validate it through the same entry point as a file change.

Revisit visual authoring when operators repeatedly maintain materially different dependency graphs. Measure time to author and review a change, errors detected before execution and whether operators can reproduce the resulting definition from Git. Establish the graph contract and exercise it through the CLI first.
