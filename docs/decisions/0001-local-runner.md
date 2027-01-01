# 0001 · Local runner with DIT as the task owner

Status: accepted by the owner on 2026-12-30.

## Decision

The Factory is a standalone Rust command line program that one operator runs on their own machine.

- DIT owns tasks, dependencies, claims and the final task status. The Factory reads and updates them through the DIT command.
- A local SQLite database owns what happened during a run: attempts, reviews, gate receipts and approvals.
- A task runs in its own Git worktree. Every result belongs to one tested revision.
- A person approves each tested revision. Releases, deployments and pushes to protected branches need a separate owner decision.

## Reason

DIT, Git, Metaphor and Orcargo already solve their own part. A second task list or a central service would create two
sources of truth before the local workflow had proved its use.

## Consequences

- Execution history exists only on the machine that ran the task, unless it is exported.
- Several machines share work through DIT claims, not through a shared database.
