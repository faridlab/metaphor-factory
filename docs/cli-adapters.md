# Register a CLI

For the built-in adapters, see [provider roles and the required live probes](provider-roles.md) before enabling Claude Code implementation or Codex review.

Copy the [OpenCode entry](opencode.json) into the `providers` array in the operator's `factory.json`. Keep the configuration and the real executable outside Git, as regular files without links. Replace the example executable with its absolute path. Keep the reviewer entry and any other providers you need. An explicit array replaces the built-in list.

The example targets OpenCode **1.17.9**. Its version and help confirm `run --pure --format json --model provider/model`. **The event mapping and stdin behavior have not been verified with a live model.** The example assumes a `step_start` session, a `text` part and a `step_finish` with reason `stop`. Tool steps may precede the final answer. Check the mapping with the opt-in test below before using real work.

Set both `model` and `cli.models` to the identifier of a model already configured in OpenCode. Keep credentials in the tool's sign-in profile. Factory never installs, downloads or starts a model. Verify the tool's own configuration, startup behavior, project plugins and permissions before allowing it to run on the host.

Select the approved name in the [policy's provider pair](../README.md#select-provider-versions). For example, use this as `providers.current.implement` and keep a separate reviewer.

```json
{"provider":"opencode","accepted_tool_version":"1.17.9"}
```

An explicit model must appear in the operator list. Generic providers do not accept effort overrides. The current definition, including its CLI arguments, enters the execution fingerprint. Generic profiles repeat the synthetic compatibility check instead of caching it. That check makes a model call. Use `check-config` for configuration validation only.

## Define another CLI

Choose a new ID and set `adapter` to `generic`. Set `roles` to the supported subset of `implement` and `review`. Supply the following fields in `cli`.

| Field | Meaning |
| --- | --- |
| `version_args`, `versions` | Arguments for the same executable and exact accepted trimmed stdout values. The command must succeed. |
| `models` | Approved model identifiers. Set the entry's top-level `model` for a default. |
| `arguments` | One array per supported role. Each element is one literal argument or one complete placeholder. |
| `input` | `stdin` sends the prompt then closes the pipe. `file` writes a private temporary file and closes stdin without sending bytes. |
| `output` | `json_lines` requires `events`. For `final`, omit `events`. |
| `environment` | Names to inherit from the operator environment. Everything else is cleared. Credential-like names and proxy settings are refused. |
| `isolation` | `unknown` on the host or `container` with an offline worker receipt. |

Include `{model}` exactly once. Include `{prompt_file}` once for file input, and `{endpoint}` once when using a local endpoint. A review command can take `{review_schema}` for the same JSON schema the built-in reviewer receives. Factory performs no shell expansion. A policy cannot supply a command, arbitrary argument, environment value or event matcher.

For example, a CLI returning plain text can use these options in place of the OpenCode arguments, input, output and events.

```json
{
  "arguments": {"implement": ["write", "--model", "{model}", "--input", "{prompt_file}"]},
  "input": "file",
  "output": "final"
}
```

Final mode emits only a synthetic start and completion. It accepts one nonempty UTF-8 document up to 1 MiB, including embedded newlines. A nonzero exit fails the call.

In JSON lines mode each event must be a newline-terminated JSON object up to 1 MiB. Use JSON pointers for `kind`, `session`, optional `model`, and `output`. Set `started`, `completed` and `failed` to distinct event names. Optional names are `progress`, `rate_limited`, `activity` and `text`. An activity reads the neutral activity name from the `action` pointer and optionally a `path` pointer. A text event saves the latest output for completion. Without it, completion carries the output. An optional `reason` pointer enables the OpenCode step convention. Other event names increment the adapter's unknown count and are ignored. Malformed lines fail the attempt. Both modes use the shared timeout, cancellation, cleanup and audit paths.

Factory builds and validates implementation handoffs from the actual changes and gate evidence. A generic reviewer receives the patch in its prompt in an empty directory. Its output must be the strict review JSON, including criteria and resolutions when requested. Use built-ins for specialist assignments, hidden scenarios and reports. Generic reviewers cannot perform filtered file review, parallel review or planning. Authentication and usage stay unknown. Token and cost limits refuse generic calls. Attempt, session and time limits remain available.

## Local models and isolation

Set `min_free_memory_bytes` to a positive minimum for a local model. The example uses 14 GiB. Adjust it for the **free** memory needed at call time, including whether the model is already resident. Unknown or insufficient free memory holds the call. Factory allows one local call at a time per shared state directory, including compatibility checks.

For a client that accepts a server URL, set `endpoint` and include `{endpoint}` in the role arguments. Use a numeric loopback address with an explicit port such as `http://127.0.0.1:8080`. A memory minimum is required. OpenCode's `--attach` expects an existing OpenCode server. For an OpenAI-compatible model backend, configure its local provider in OpenCode itself. Factory cannot inspect that provider's destination.

**A loopback argument does not prove that a host tool makes no external connections.** Host tools can access host files and networks. Use a network-blocked environment for private work. A separate remote reviewer can still receive a patch. Check every provider and gate.

Set `require_provider_isolation` to `true` in the policy or the operator's workspace entry to reject unverified CLIs before dispatch. Container gates and unattended workers also refuse unknown generic isolation.

1. Configure the [offline worker](continuation.md#isolated-workers) with a trusted pinned image containing the CLI at the registered absolute path. The image must support the worker checks and `/bin/cat /proc/net/dev`. Use `isolation` set to `container`, `input` set to `stdin`, and an empty `environment` array. The worker supplies its own scratch home and temporary directory.
2. Run `metaphor-factory check-isolation opencode` using that configuration. Factory checks the worker, verifies that only loopback is visible and probes the CLI version inside the image. It saves a receipt under the operator state directory after cleanup succeeds.
3. Put the returned `receipt` on the provider entry next to `cli`. Remove it and repeat the check after changing the entry or worker. Factory runs the CLI with `--network=none` and never falls back to a host process. Container loopback cannot reach a separate host server. Use a self-contained offline client and model already available in the image.

## Opt-in verification

Both ignored tests request one small change to a temporary guide. Run them only after approval.

- For OpenCode, block external traffic independently, provision the local provider, and set `FACTORY_OPENCODE`, `FACTORY_LOCAL_MODEL` and `FACTORY_MIN_MEMORY` (bytes). Run `cargo test --locked --offline --test provider_contract live_opencode_documentation -- --ignored`. Verify the network block independently.
- For the worker, set `FACTORY_OFFLINE_CONFIG` to the absolute operator configuration path and `FACTORY_OFFLINE_PROVIDER` to a local entry with a checked receipt and default model. Run `cargo test --locked --offline --test provider_contract live_network_blocked_documentation -- --ignored`. This checks the offline worker invocation and resulting file.

Cargo's offline flag applies to dependency resolution only.
