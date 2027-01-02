# Choose who implements and who reviews

Factory defaults to Codex for implementation and Claude Code for review. Each built-in registry entry gets one role. You can opt into Claude Code for file edits or Codex for patch review independently.

**Before adding either new role to a registry, run the installation checks and live probes below and see them pass.** The project has not yet run the live probes for Claude Code 2.1.358 and codex-cli 0.180.0. Help text, startup events and offline fixtures alone cannot establish the write boundary or model support for the schema.

Use `agent duties` to inspect the [team roles and handovers](teamwork.md). The tester is Factory itself and uses no provider.

## Permission boundaries

| Role | Enforcement and inputs | Can run commands? | Network | Settings, hooks and MCP |
| --- | --- | --- | --- | --- |
| Codex implementer | Codex OS sandbox with workspace writes. Runs in the checkout. Certain runs use separately verified Factory filesystem profiles. | Yes, inside the sandbox. | The CLI needs API access. The workspace sandbox disables command network access and web search is off. | Ignores user config. The ordinary command does not disable all project configuration or hooks. Factory can supply an approved MCP broker on eligible host runs. |
| Claude Code implementer | Claude Code's restricted file tools in the worktree. Only Read, Grep, Glob, Edit and Write are requested. The CLI decides whether to allow edits and denies requests that need a prompt. | No. Factory gates run the tests. | The CLI needs API access. No web tools. | Restricted and safe modes ignore user and project settings and disable customizations. No MCP servers. Managed exceptions apply. |
| Claude Code reviewer | The default patch review disables tools and uses structured output. An existing, separate context profile can read a filtered copy. | No. | The CLI needs API access. No web tools. | Restricted and safe modes, no MCP servers. Managed exceptions apply. |
| Codex reviewer | Codex read-only OS sandbox, shell tools disabled. Factory supplies the patch through stdin and starts the CLI in a private directory containing only the review schema. | Shell execution is disabled. Factory rejects operation items, including tool calls and file changes. | The CLI needs API access. Web search is disabled and the decoder rejects web operations. | Ignores user config and rules. Disables apps, plugins, hooks, image tools, memory reads and subagents. Supplies an empty MCP server map. |

Claude Code has **no OS sandbox** in these profiles. Administrator-managed settings and managed plugin hooks can still apply. Factory checks the tools and configuration reported at startup and the names of tools used during editing. A permission denial can accompany a successful Claude result. Factory still checks the actual changes and runs the gates.

The Codex reviewer uses `exec --output-schema` with the same schema as Claude review. It accepts only message, reasoning and error items. Read-only access can permit host file reads. Factory supplies no checkout to this command, but the sandbox does not guarantee host file secrecy or the absence of every other Codex tool.

For both Codex roles, Factory records a reconnect notice as waiting when the top-level error contains only a type and message and follows the wording recorded from Codex CLI 0.180.0. It recognizes counted retries for a disconnected stream, an HTTP 5xx error, a high-demand message, or a WebSocket 404. It also recognizes the uncounted `Reconnecting... waiting for network` notice for a failed connection.

A [recognized Codex limit](provider-fallback.md#rate-limits) inside a counted notice ends the attempt immediately and pauses the adapter, even during a compatibility check. Factory does not wait for Codex to sleep and retry. Sign-in problems also end the attempt. Codex can wait for the network indefinitely, so Factory's time limit ends the attempt if the network never returns. If Codex gives up or exits while it is still reconnecting, Factory reports that the connection was lost. If a later CLI version changes the wording, Factory treats it as an unknown provider error and fails the attempt until the new wording is recorded and added.

Tool events describe activity after it starts. Rejecting an event cannot undo a side effect. Do not rely on the CLI to contain arbitrary symbolic links. Factory separately checks tracked links, and the live probe tests a link to a sibling file. No profile here guarantees isolation of the provider process from the network or confines independent host gates.

## Verify the installation

Use a checkout outside the system temporary directory. These ignored checks inspect Claude help, exercise Codex sandbox reads and denied writes, and verify that the strict reviewer command reaches the missing-sign-in check with an empty Codex home. They make no model calls.

```sh
cargo test --locked --offline --test provider_roles -- --ignored --test-threads=1 --nocapture
```

Run the following separately with the signed-in accounts. Replace both `<model>` placeholders with approved model IDs. Budget for about seven small provider calls (eight when all four tests run to completion). Cargo's offline flag only affects dependency resolution. Each provider call has a 300-second timeout.

```sh
FACTORY_LIVE_ROLES=1 FACTORY_CLAUDE_MODEL=<model> FACTORY_CODEX_MODEL=<model> cargo test --locked --offline --test provider_roles_live -- --ignored --test-threads=1 --nocapture
```

Check that all four tests ran without a skip message. They use disposable Git repositories under the current directory. Claude must edit the guide without changing a sibling, the link target, Git metadata or a random marker in the real home directory. The marker probe attempts a real write and cleans up the marker if it appears. Codex must leave both the repository and the target in its own directory unchanged, whether it returns a review or Factory stops a forbidden operation. Both reviewers must find an introduced defect, and each implementation and review pairing must complete a small fix.

To retain raw stdout, set `FACTORY_ROLE_CAPTURE_DIR` to a private directory outside Git. Review event lines, denial names and error diagnostics locally. Remove private data before sharing any capture. A model may decline an operation without trying it. Inspect the evidence before relying on a result, and repeat the checks after changes to the tools, models or managed settings.

## Opt in

An explicit `providers` array in the operator's `factory.json` replaces the built-in list. Keep any other entries you need.

```json
{
  "providers": [
    {"id":"claude-writer","adapter":"claude","roles":["implement"]},
    {"id":"codex-reviewer","adapter":"codex","roles":["review"]}
  ]
}
```

Only these exact single-role lists select the new profiles. Listing both roles keeps the original assignment for that adapter. Use separate entries for separate roles. Select the IDs in the execution policy and replace the example models and versions with the ones you verified.

```json
{
  "providers": {
    "current": {
      "implement":{"provider":"claude-writer","model":"write-model","accepted_tool_version":"2.1.358"},
      "review":{"provider":"codex-reviewer","model":"review-model","accepted_tool_version":"0.180.0"}
    }
  }
}
```

The IDs must differ. Using the same adapter twice requires `providers.allow_same_adapter` set to `true` and different models. Check `console agents` and follow the [provider version checks](../README.md#select-provider-versions). Claude compatibility checks disable all tools. Codex review uses the same read-only profile for compatibility and review.

With either new role, Factory refuses reports, hidden scenarios, planning, review with files, parallel reviewers, an agent bound to either role, extension gates, skills and MCP tools before claiming work. Use patch-only review. To approve substitutes for outages, configure [provider fallback](provider-fallback.md).
