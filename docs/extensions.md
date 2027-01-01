# Operator-approved skills and MCP tools

Without an `extensions` policy, skill references remain documentation. The default provider arguments and audit format stay unchanged. An explicit MCP request always needs approval.

Keep the operator configuration, extension policy, skills and server executable outside Git working trees. Use the existing [pinned agent imports](../README.md#choose-agents-for-implementation-and-review). An agent may request only names. The policy can narrow the operator's list. Factory refuses a request outside either list and identifies the missing permission. It never learns permissions from a prompt or tool answer.

## One read-only code graph query

The [sample configuration](code-graph/factory.json) registers a hypothetical local program for a single project. The [implementation agent](code-graph/agent.json) and [policy](code-graph/policy.json) both select `graph.lookup_symbol`. The sample contains no executable. Copy the files into an operator directory and adapt the relative paths to an independently trusted server and project. Paths resolve from the operator configuration.

1. Review the entire server catalogue, including descriptions, argument schemas and forbidden tools. Save the complete `result.tools` array in the format of [tools.json](code-graph/tools.json). Use a server with a stable, unpaginated catalogue. Ensure the executable can query only the intended project's read-only index. Factory checks the project's canonical path before a run. It cannot enforce what the executable does internally.
2. Run `metaphor-factory agent tools-hash tools.json` and set `tools_sha256` to the reviewed hash. This hashes compact JSON with sorted object keys and preserves array order. The example hash matches only the example catalogue. A changed description, argument schema or additional tool requires another review. Every allowed tool must declare `annotations.readOnlyHint` as true.
3. If changing the agent, update its version and SHA-256 in the configuration. Run `metaphor-factory --config factory.json plan --policy policy.json`. Check the effective skill pins, server, tool names and limits per role. A preview has no target checkout and starts no server.

Use an executable path and fixed arguments. The accepted arguments are `serve`, `mcp`, `stdio`, `--stdio`, `--read-only`, `--offline`, `--no-network` and `--mcp`. Do not put credentials in the command. The server runs in an empty temporary directory with only a fixed system search path. It receives no provider configuration, credentials or inherited environment. It runs as a supervised host process with the operator's OS access. Only register a program you trust.

## Text skills

Add a `skills` array to the operator's `extensions` object. Each entry has `name`, `version`, `path` and `sha256`. The path names a directory with a non-executable `SKILL.md`. Review all files and run `metaphor-factory agent skill-hash skills/callers` to calculate the pin. The hash includes each regular file's relative path and bytes in path order, each prefixed by its eight-byte big-endian length.

Set `"skill_refs": ["callers"]` on the agent and add `"skills": ["callers"]` to the policy's `extensions`. Only the root Markdown text enters the agent's prompt budget. Helper scripts are never offered or run. Files must be UTF-8 without NULs, at most 64 KiB each. The directory is limited to 256 entries and a 1 MiB framed manifest. Links are refused. The combined guidance limit is 64 KiB within the existing prompt limit. Changes to any file require a new operator pin.

## Provider and audit boundaries

Host Codex gets a single required stdio bridge via the `mcp_servers` override with explicit `enabled_tools`, strict configuration, ignored user configuration and ignored rules. Factory refuses a checkout with a project `.codex` entry. It does not persist trust. The invocation fails if the bridge cannot initialize. Claude Code 2.1.358 describes safe mode as disabling MCP and strict configuration as retaining built-in servers. Factory refuses Claude MCP requests and preserves the existing reviewer profiles. Compatibility checks, planning and local reports receive no broker.

The broker verifies the server catalogue before launching the implementation and again before each allowed call. It speaks newline-delimited MCP 2025-06-18, supporting initialization, ping, listing, sequential calls and cancellation. Server requests, including sampling, are refused. Frames are limited to 64 KiB. Set `response_bytes` from 256 to 65536, `timeout_ms` from 100 to 30000 and `max_calls` from 1 to 32 per provider attempt. Denied calls consume the budget. Cancellation, timeout, a protocol error or a changed catalogue ends the session. Factory stops the server process group when the session ends.

Only scanned text crosses back as untrusted data. A scanner finding withholds the result. The attempt's `mcp_calls` in the run audit lists time, agent, server, tool, outcome and byte counts (`in` and `out`). These records omit arguments and results. The scanner has the [usual limits](hostile-content.md).
