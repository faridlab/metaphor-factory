# Local reports

Use `rewrite.v1` for a behaviour inventory, `product.v1` for a requirement, `architecture.v1` for a decision or `security.v1` for a defensive code audit. All four end at `report_ready`. Factory checks DIT readiness without claiming or moving the issue. It reads regular text files from the clean base commit, checks the checkout again at the end and saves evidence outside the repository. These workflows do not produce commits, request implementation approval, publish comments or open pull requests.

Review only code you have permission to examine. **Never run attacks against a running system.** Choose offline checks that read the supplied files. Factory sends the task, scoped text and check results to the selected providers. Only use providers authorized for this material. The two provider positions in the existing policy select the first reader and the independent critic. Both receive a report prompt with tools disabled. The embedded agents come from this CLI.

Keep the operator policy and Factory state outside the project. Use a clean checkout at the full commit ID in `BASE`. Start with a ready `todo` issue and its registered run ID. For example, the task file could ask whether to render the local status page on the server or in the browser.

```sh
metaphor-factory plan --policy report.json
metaphor-factory run execute "$RUN" --workspace sample --project app \
  --environment local --base "$BASE" --policy report.json --task question.md
metaphor-factory run report show "$RUN"
```

Use `show` only in a private terminal. It reads the current report, decisions, receipts and issue references from the state database. The private `report-<run>.json` file is the initial snapshot. Use a fresh run for a new scope or an interrupted report. Each prompt must fit in 256 KiB. Narrow the inputs if needed. The initial scope must contain regular text files. Factory refuses missing inputs, symbolic links and sensitive names. Each provider reply must be one compact JSON object up to 32 KiB. Malformed JSON, oversized replies, secrets and control characters stop the run, even in an item that would otherwise be refused. The local summary shows a `refused` count. Use `show` to read the items and reasons.

## Product plans

Pass a short UTF-8 requirement file or the Markdown path of a DIT document, such as `docs/business/status.md` in the tracker checkout, to `--task`. The source issue must be ready in `todo`. The requirement can describe the need in one paragraph. Include its source, such as a user report, an error group or an owner decision. Name the committed files the analyst may read in `product.documents`.

```json
{
  "version": 1,
  "workflow": "product.v1",
  "attempts": 1,
  "timeout_seconds": 180,
  "write_paths": [],
  "product": {
    "documents": ["README.md", "src/pages.rs"],
    "allowed_paths": ["src", "tests"],
    "max_question_rounds": 2
  },
  "gates": [
    {"name": "test", "operation": {"kind": "native", "program": "cargo", "args": ["test", "--offline"]}}
  ]
}
```

The report has no write access. The gates are choices for future tasks and do not run during planning. Factory gives the analyst their names and copies selected definitions from the operator policy. Choose trusted commands and the appropriate gate isolation for the eventual implementation.

```sh
metaphor-factory run execute "$RUN" --workspace sample --project app \
  --environment local --base "$BASE" --policy product.json --task "$REQUIREMENT"
metaphor-factory run report show "$RUN"
```

The report contains either a plan or one to five scope questions. For questions, read the reasons, options and one-based recommendations. In an interactive terminal, copy the current `hash` and supply one text answer per question in order. Repeat `--answer` for additional answers.

```sh
metaphor-factory run report answer "$RUN" --policy product.json --hash "$QUESTION_HASH" \
  --operator "$OPERATOR" --answer "Only local readers need access"
metaphor-factory run report show "$RUN"
```

Factory saves the answers with the operator and time before asking the analyst again. The new call uses the original requirement, the same clean revision and the recorded owner decisions. If the call fails after saving, use `run report continue "$RUN" --policy product.json`. The default limit is two question rounds. Set it to zero to request a plan immediately.

Inspect the requirement document, rules, exclusions, assumptions, need and evidence. Check each task's description, acceptance criteria, paths, gates, dependencies and estimated lines. Factory checks that the three to ten tasks form an acyclic plan and orders them by prerequisites. It searches DIT for each title and keyword.

Factory selects **up to eight distinct issues per task**. Issues matching the rarest search term come first. Ties favor more matching terms, then sort by issue handle. Factory fetches each selected issue once across the plan. The independent reader receives a summary of up to 1,024 bytes per candidate, including a body excerpt when available. Only use a provider authorized to read that tracker.

The reader and the local report both receive `omitted_matches`, the count of distinct matches left out for each task. The plan hash covers these counts. Where the count is positive, a `new` verdict is provisional. Check the remaining DIT matches before approving because an existing issue may already cover the work.

Review the candidates and reasons in `verdicts`. A `same` verdict links an existing issue. A `related` or `new` task can be created if it has evidence. Tasks without evidence and tasks waiting on drafts stay in `drafts`. Start a new run to revise a proposal. Approval authorizes the displayed task content for publication, including the evidence and write paths. Use the final plan's `hash` in a local operator terminal.

```sh
metaphor-factory run report approve "$RUN" --hash "$PLAN_HASH" --operator "$OPERATOR"
metaphor-factory run report create-issues "$RUN"
metaphor-factory run report export "$RUN" --output "$OUTPUT_DIRECTORY"
```

Approval only records the decision. Creation writes backlog issues with checkbox criteria, a local plan reference and DIT `blocked_by` relations. Rerun the same command after an interruption. Existing issues keep their status. The owner moves a backlog issue to `todo` when ready.

Export writes `requirement.md`, plus `<id>.md` and `<id>.policy.json` for each approved new task. Each policy requires review against the DIT criteria. Choose a fresh directory outside repositories. Use `--allow-repository` to explicitly permit a repository destination. Existing files are never replaced. Review the generated files before using them with `queue draft`.

## Rewrites and ports

Use `rewrite.v1` to list behaviour before replacing a component. Copy code or text only when its licence allows it. Never use customer data as sample input. Use synthetic examples approved by the operator. Describe real use in the task without including private records. Include the old implementation, tests, documents and any safe usage notes as explicit committed files.

```json
{
  "version": 1,
  "workflow": "rewrite.v1",
  "attempts": 1,
  "timeout_seconds": 180,
  "write_paths": [],
  "gates": [],
  "rewrite": {"files": ["old/render", "tests/render.sh", "docs/render.md"]}
}
```

Use the report execution command above with this policy. The first reader lists behaviours and the second independently searches the same files for omissions. Each item has an ID, description, file, line, importance, proposal and origin. Factory checks that the cited line exists at the report revision. The owner checks that it supports the statement. Invalid citations or duplicate IDs stop the report.

Inspect the merged list with `run report show`. To accept it, name each proposed change and drop exactly once. A change specifies a replacement statement. To decline any proposal, leave the report unapproved and start a fresh inventory with clarified scope.

```sh
metaphor-factory run report show "$REPORT"
metaphor-factory run report approve "$REPORT" --hash "$HASH" --operator "$OPERATOR" \
  --change spacing --drop obsolete
metaphor-factory run report progress "$REPORT"
```

Omit flags for categories with no items. Even a keep-only list needs approval. Use a different ready issue and ordinary implementation run for each vertical slice. In the example, replace the report ID and hash with the approved values. Use the same source checkout and a base that includes the report revision.

```json
{
  "version": 1,
  "attempts": 1,
  "timeout_seconds": 180,
  "write_paths": ["new", "tests/new"],
  "rewrite_slice": {
    "report": 1,
    "hash": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    "ids": ["title", "spacing"],
    "old_gate": "fallback"
  },
  "gates": [
    {"name": "fallback", "operation": {"kind": "native", "program": "sh", "args": ["tests/render.sh"]}},
    {"name": "replacement", "operation": {"kind": "native", "program": "sh", "args": ["tests/new/render.sh"]}}
  ]
}
```

The project controls the switch. Configure the mandatory native `old_gate` to select and exercise the old path. It must run afresh and pass on the tested revision. A slice runs every gate. A policy that selects affected gates must set `selection` to `full`. Factory blocks deletion or type changes of the inventoried files during a slice. Limit write paths to protect the fallback command itself.

The slice requires evidence for the selected keep and replacement statements alongside DIT criteria. Use the `criterion` hashes shown in the report for `review.criterion_gates`. The fallback check cannot prove replacement behaviour. The independent reviewer receives the original files, full list and patch and reports unlisted losses as `missing_behaviour` findings. Review findings never edit the inventory.

Progress shows each item's latest bound run. A current criterion proof counts as proven. Approved drops count as decided. Everything else stays open, including changes awaiting proof and unproven criteria with an accepted risk. Superseded runs, missing receipts, changed review details or a changed review checkout reopen the affected items. After the commit of a slice is part of the project's history, its worktree can be cleaned. Keep the artifacts until removal. Closing an issue has no effect.

### Comparing recorded input

An operator can add a native check for each recorded input. Keep the regular UTF-8 fixture outside the repositories and provider worktrees. Record it yourself, review it for secrets and pin its SHA-256 in the operator policy. Never ask a provider to produce the recording. Use a trusted installed Factory executable and two deterministic programs that read stdin. Use wrappers for fixed arguments. For example, replace the paths and digest in this gate.

```json
{
  "name": "title-parity",
  "operation": {
    "kind": "native",
    "program": "metaphor-factory",
    "args": ["compare", "--old", "./old/render", "--new", "./new/render",
             "--fixture", "/fixtures/title.txt",
             "--sha256", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"]
  }
}
```

Use trusted local checks with a gate timeout above 60 seconds. The helper checks the pin and scans up to 64 KiB of input before launching either program. Both receive the same bytes. It compares exit codes, stdout and stderr exactly, including whitespace. A timeout after 30 seconds per program, incomplete capture or a mismatch fails the gate. Diagnostics identify the mismatch without printing the input or output.

### Retiring the old path

Integrate every proven slice with its approved commit in the checkout history. Recheck progress. When no items remain open, register a separate removal run on a new ready issue. In an operator terminal authorize that run at the clean integration revision.

```sh
metaphor-factory run report approve-removal "$REPORT" --run "$REMOVAL" \
  --hash "$HASH" --base "$BASE" --operator "$OPERATOR"
```

For that run, keep `report` and `hash` in `rewrite_slice`, replace `ids` and `old_gate` with `"remove": true`, allow the retired paths in `write_paths` and supply the checks for the replacement. Execute it with the authorized base. Factory checks the proofs again before removal and at normal run approval. The separate authorization applies only to that run, list and base. Only policies that reference the list enforce these protections.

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

Only this command creates DIT issues. It creates backlog tasks for an approved product plan or accepted architecture option, or neutral backlog references for open security findings. It refuses rejected proposals and skips closed findings. Each issue links to the local report. Repeating the command uses saved issue handles and searches DIT for a stable marker if a receipt was lost. Keep security titles, locations and attack paths out of tracker discussions, notifications and pull requests.
