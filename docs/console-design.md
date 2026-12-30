# Factory operator console

DIT #27 · Proposed design for owner review

The operator starts from a DIT issue, locates its workspace and target, and follows the run through checks, review, and approval. Use a local terminal console in Metaphor Factory. Metaphor can expose the command from its existing launcher when the Factory command and version are available.

## Existing interfaces

DIT owns the issue board, dependencies, ownership, comments, and task edits. Its CLI exposes `board`, `ready`, and `issue show`. Its local browser UI gives an operator the editable board. Metaphor discovers projects from `metaphor.yaml` and emits versioned project metadata. Its terminal UI already builds command menus from the CLI manifest and confirms operations before spawning commands. Orcargo supplies health evidence for an explicitly configured target.

## Views

| View | What the operator sees | Action |
| --- | --- | --- |
| Projects | Workspace, project, checkout, available environments, latest runs and gate results | Choose a project and open its task or execution view |
| Environments | Selected project, named target, approved scope, runtime capabilities, and latest Orcargo receipt with its time | Inspect configured checks and their status |
| Tasks | DIT tracker and issue number, owner or claim, status, blockers, acceptance criteria, and linked runs | Open issue details in DIT or inspect a registered run |
| Agents | Implementer and reviewer roles, provider availability, effective permissions, instruction references, active run and recent outcomes | Inspect the role and capability details |
| Executions | Run ID, attempt state and time, gate outcomes, tested Git revision, changed paths, findings, approval status and local artifacts | Follow events, request cancellation for an active run, or approve a reviewed revision |
| Settings | Effective config and policy paths, workspace mappings, write paths, allowed gates, timeouts and retry bounds | Locate the operator-owned config and see validation errors |

The landing view lists pending approvals, active attempts and blocked tasks. Each row includes its workspace and DIT reference. A task and a run can have different statuses. Show both together so an operator can tell whether a completed provider step still needs a gate, review, or approval.

## Approval flow

```mermaid
flowchart LR
  Issue["DIT task and owner"] --> Target["Metaphor project and Factory target"]
  Target --> Run["Factory run and attempts"]
  Run --> Gates["Native and Orcargo gate receipts"]
  Gates --> Review["Review of the tested commit"]
  Review --> Approval["Operator confirms exact revision"]
  Approval --> Issue
```

Run details group events by attempt and show elapsed time from Factory timestamps. Return bounded event pages with a cursor so reconnecting can continue from the last event. Use the existing redacted events and structured receipts. Provider transcripts and secret values stay outside these views.

The review view shows the diff, exact revision, failed or unavailable evidence, findings as supplied by the reviewer, and policy identity. Approve opens a confirmation with that revision, target and operator. Invoke the same approval function as the CLI. If evidence becomes stale or the checkout changes between display and confirmation, surface the rejection and refresh the view. DIT completion remains explicit through the workflow.

Cancel applies to the active local execution owned by the console session. Display cancellation requested until the runtime records its outcome. If the active process cannot be confirmed after restart, show the recovery hold and the operator command. Never display a successful cancel before the runtime records it.

## Implementation contract for #28

- Build a read-only snapshot from Factory state, DIT, and the Metaphor registry. Keep source and observation time for each status. Distinguish missing access, unsupported checks, stale receipts and failed checks.
- Keep the current CLI as the authority for validation, scope, recovery and approval. Add the consolidated run lifecycle view here, as identified in DIT #26.
- Verify the operator can move from a task to its owner, environment and agent roles, follow one live run, cancel one fixture run, and approve the same reviewed revision through the console. Verify that stale evidence and outstanding findings hold approval through both entry points.
- Keep a textual view suitable for narrow terminals and command output without an interactive TTY. Use explicit selections and confirmation text for actions.

Local read-only project and settings views, DIT links, and execution controls are the first slice. Configuration editing, provider routing, actor management, browser access and the workflow editor can be reviewed with their roadmap issues.
