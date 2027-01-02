# Unreleased

Factory lets Codex finish through recognized reconnect notices and reports connection loss when Codex gives up or exits while reconnecting.

Native, Orcargo, and Metaphor completion checks now start with an allowlisted host environment. To migrate a policy, run `metaphor-factory plan --policy policy.json --check-environment` from the environment where the checks normally run. It lists variable names filtered from that shell for each check.

Add required project-specific names to that gate's `environment_variables` array. Use `completion_environment_variables` at the policy root for `metaphor done`. Orcargo uses the array on its own gate entry. Plans flag secret-like names that will be withheld. Receipts contain names of forwarded extras. Values stay out of the plan and receipt.

For the Reelay pilot, keep the existing literal fixture assignments in the `env` command arguments or fixtures. For Serpa, make the pinned Node and pnpm visible on `PATH` and declare any additional local tool configuration by name on the relevant gate.

Host gates can opt into forwarding an eligible secret-like variable by exact name with `allow_sensitive`. Plans warn about the exception, and Factory masks lines of forwarded values that are 8 bytes or longer in gate diagnostics. [Gate variables](run-slots.md#gate-variables)
