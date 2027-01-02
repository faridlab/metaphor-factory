# Unreleased

- Registered spaces can inherit [workspace rules](workspaces.md#set-workspace-rules). Use `space rules WORKSPACE/SPACE` to see their sources. Factory enforces protected paths, the stricter review threshold and required dependency review. Runs keep their starting rules through resume and integration.
- `clean` and `clean --apply` now summarize path counts and bytes by action and reason when they list paths.
- [Review repairs](local-audit.md#review-repairs) can correct tests this run added under the same rules as gate repairs. Bug fix and refactoring runs keep tests locked. Stops identify the repair and file. The full finding stays in `round-N/review-details.json` under the run's artifacts.
- Factory checks for weaker comparisons and functions moved into tests across rounds. Line and token checks can be fooled, so reviewers see the corrected paths. New files no longer trigger the discarded error hint.
- Gate repair prompts explain how to rerun checks without edits for an unrelated failure.

- The optional [local service](service.md) keeps the read-only console, app and JSON data available after the terminal closes.
- `run audit` and each `console usage` group now show how many started calls lack a known cost (`without_cost`) and whether the cost is complete (`cost_complete`). [Progress and usage](local-audit.md#progress-and-usage)

- Optional [team handovers](teamwork.md) return incomplete reports before commit and record how reviewers settle disagreements. Schema 55 stores private messages for `run messages`.

- [Small review findings](local-audit.md#settling-small-findings) can get a second opinion with `remediation.settle_calls`. This is off unless the policy sets it. Policies from `policy init` now allow one review repair and two such calls. Existing policies do not change. Review totals and sensitive outcomes are visible before approval. Schema 52 stores private evidence and each new dismissal enters protected history.

- [Protected history](protected-history.md) links sensitive actions across runs. Use `audit verify` to check tracker references and `audit export` to save the public chain.
- Implementation prompts now list write paths and protected checks, including with custom prompt bodies.
- Ordinary edits outside the write paths can be undone before staging using the gate repair budget.
- Run, queue and console views show a safe stop reason and next step, including the failing gate, protected path or scan location when safe. The patch view locates uncommitted work.
- A lost shared tracker claim no longer appears as a pending failure publication.
- Tracker comments distinguish blocking findings from a passing review. Commands use `"$FACTORY_CONFIG"` for private configuration paths and keep ordinary relative paths.
- A substitute implementer keeps the remaining repair budget and gets its own chance to undo an outside edit.
- Stop reasons identify a failed substitute or a missing independent reviewer.
- Implementation plans show the blocking review severity.
- Tests that call signed-in providers need their own name in `FACTORY_LIVE_TEST`. `--ignored` alone no longer starts them.

Factory lets Codex finish through recognized reconnect notices and reports connection loss when Codex gives up or exits while reconnecting.

Native, Orcargo, and Metaphor completion checks now start with an allowlisted host environment. To migrate a policy, run `metaphor-factory plan --policy policy.json --check-environment` from the environment where the checks normally run. It lists variable names filtered from that shell for each check.

Add required project-specific names to that gate's `environment_variables` array. Use `completion_environment_variables` at the policy root for `metaphor done`. Orcargo uses the array on its own gate entry. Plans flag secret-like names that will be withheld. Receipts contain names of forwarded extras. Values stay out of the plan and receipt.

For the Reelay pilot, keep the existing literal fixture assignments in the `env` command arguments or fixtures. For Serpa, make the pinned Node and pnpm visible on `PATH` and declare any additional local tool configuration by name on the relevant gate.

Host gates can opt into forwarding an eligible secret-like variable by exact name with `allow_sensitive`. Plans warn about the exception, and Factory masks lines of forwarded values that are 8 bytes or longer in gate diagnostics. [Gate variables](run-slots.md#gate-variables)
