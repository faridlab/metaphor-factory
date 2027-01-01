# Local reports

Use `architecture.v1` for a decision or `security.v1` for a defensive code audit. Both end at `report_ready`. Factory checks DIT readiness without claiming or moving the issue. It reads regular text files from the clean base commit, checks the checkout again at the end and saves evidence outside the repository. These workflows do not produce commits, request implementation approval, publish comments or open pull requests.

Review only code you have permission to examine. **Never run attacks against a running system.** Choose offline checks that read the supplied files. Factory sends the task, scoped text and check results to the selected providers. Only use providers authorized for this material. The two provider positions in the existing policy select the first reader and the independent critic. Both receive a report prompt with tools disabled. The embedded agents come from this CLI.

Keep the operator policy and Factory state outside the project. Use a clean checkout at the full commit ID in `BASE`. Start with a ready `todo` issue and its registered run ID. For example, the task file could ask whether to render the local status page on the server or in the browser.

```sh
metaphor-factory plan --policy report.json
metaphor-factory run execute "$RUN" --workspace sample --project app \
  --environment local --base "$BASE" --policy report.json --task question.md
metaphor-factory run report show "$RUN"
```

Use `show` only in a private terminal. It reads the current report, decisions, receipts and issue references from the state database. The private `report-<run>.json` file is the initial snapshot. Use a fresh run for a new scope or an interrupted report. Each prompt must fit in 256 KiB. Narrow the inputs if needed. The initial scope must contain regular text files. Factory refuses missing inputs, symbolic links and sensitive names. Each provider reply must be one compact JSON object up to 32 KiB. Malformed JSON, oversized replies, secrets and control characters stop the run, even in an item that would otherwise be refused. The local summary shows a `refused` count. Use `show` to read the items and reasons.

## Architecture

Name the documents and code files that support the decision. The committed Markdown template must contain exactly one `{{report}}` marker where the decision text belongs.

```json
{
  "version": 1,
  "workflow": "architecture.v1",
  "attempts": 1,
  "timeout_seconds": 180,
  "write_paths": [],
  "gates": [],
  "architecture": {
    "documents": ["docs/interface.md", "src/pages.rs"],
    "template": "docs/decisions/template.md"
  }
}
```

The architect proposes alternatives, the critic challenges the deciding assumption and the architect reconsiders the choice. The report keeps all three responses. Factory checks option IDs, costs, risks, the recommendation, tasks and file and line citations. The proposal and final report each need valid options and at least one verified link. Factory keeps incorrect file or line citations in the local `refused` list with the stage and reason. Only verified citations reach the critic and the draft.

Inspect `report-<run>.md` in the state directory. The owner can copy it into a new decision record and adjust the repository-relative links for the destination. Existing records remain untouched.

Choose one option by its exact ID or reject the proposal. The decision is final. Factory keeps the operator, reason and time even on rejection.

```sh
metaphor-factory run report decide "$RUN" --accept html --operator "$OPERATOR" --reason "The page only shows status"
```

To reject instead, replace `--accept html` with `--reject` and give the reason for rejection.

## Security

Replace the example revision with the full base commit. The ordered `checks` list must match every configured gate. Each native gate gets a fresh temporary copy containing only the specified folders, without Git metadata. Choose checks appropriate to those files, such as a dependency audit with a local advisory database, a secret scanner with redacted output and static analysis. A nonzero exit is evidence for review. A missing command, timeout or incomplete capture stops the audit.

```json
{
  "version": 1,
  "workflow": "security.v1",
  "attempts": 1,
  "timeout_seconds": 180,
  "write_paths": [],
  "gate_isolation": "container",
  "security": {
    "revision": "0123456789abcdef0123456789abcdef01234567",
    "folders": ["src"],
    "checks": ["syntax"]
  },
  "gates": [
    {"name": "syntax", "operation": {"kind": "native", "program": "node", "args": ["--check", "src/index.js"]}}
  ]
}
```

The example requires the offline worker and an image with Node installed. With trusted local gates the host still grants the operator's file and network access. Only use trusted offline commands on the host. Do not use live targets, repository-writing commands, service credentials or untrusted project scripts.

The auditor gives severity, title, file, line, attack path and proof. An attack path describes the failed control, precondition and impact. Factory puts findings with a missing or blank attack path, an out-of-scope file or an invalid line in the local `refused` list with a reason. These items receive no finding ID and stay out of open counts, critic prompts, notices and tracker tasks. The critic must address every remaining high finding. A disproved finding remains visible with its reason.

To verify a repair, check out a clean descendant commit in the original checkout and supply the original policy unchanged.

```sh
metaphor-factory run report recheck "$RUN" --finding 1 --revision "$FIXED" --policy report.json
```

To mark a finding fixed, the focused reviewer must confirm the repair and cite a changed line within scope. For a pure deletion, cite the surviving line immediately before or after the deletion in the original file. If the file was deleted, cite its original path and line. Factory checks the deletion against Git, even when the last file in a scoped folder is gone. Unrelated lines and owner statements cannot close a finding.

A valid negative review returns `"fixed": false` and `"status": "open"` under `recheck`. The finding stays open. Every valid review adds a receipt with the revision, provider attempt, proof and diff digest to `receipts`. The latest one is also available as `receipt`. An invalid reply returns an error and leaves the finding and its receipts unchanged.

## Follow-up issues

```sh
metaphor-factory run report create-issues "$RUN"
```

Only this command creates DIT issues. It creates backlog tasks for the accepted architecture option or neutral backlog references for open security findings. It refuses rejected proposals and skips closed findings. Each issue links to the local report. Repeating the command uses saved issue handles and searches DIT for a stable marker if a receipt was lost. Keep security titles, locations and attack paths out of tracker discussions, notifications and pull requests.
