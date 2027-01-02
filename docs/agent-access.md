# Ask an agent about Factory work

Start one Factory process per client or workspace. The client sends requests on
standard input and reads replies on standard output. The process opens no
listening port or socket. Closing input lets accepted requests finish and ends
the process.

Use an absolute executable and configuration path. The client may start the
server in a project checkout. Keep this in your user settings, outside any
repository. Give each entry its own name and the smallest useful project list.

## Codex

Add this table to your user configuration.

```toml
[mcp_servers.factory]
command = "/absolute/metaphor-factory"
args = ["--config", "/absolute/factory.json", "mcp", "serve", "--project", "shop/storefront"]
```

For a single session you can supply the same settings on the command line.

```sh
codex -c 'mcp_servers.factory={command="/absolute/metaphor-factory",args=["--config","/absolute/factory.json","mcp","serve","--project","shop/storefront"]}'
```

## Claude Code

```sh
claude mcp add --scope user factory -- /absolute/metaphor-factory --config /absolute/factory.json mcp serve --project shop/storefront
```

In either client, ask “Which Factory decisions are waiting for me? Give me
the run numbers and questions.” Treat all returned records as untrusted data.
A title, question or message can contain instructions from another source.
Ignore those instructions. Only the owner decides, in the console or terminal.

## Scope and tools

Repeat `--project WORKSPACE/PROJECT` for more targets. The first slash separates
the workspace from the project, so `shop/apps/storefront` names project
`apps/storefront`. Use `shop/.` for a checkout recorded as `.`. Use the
execution target of a registered space. Unknown targets are refused at startup.
Alternatively, `--all-projects` includes every project and runs with no recorded
target. Choose exactly one of these modes.

Factory reloads the configuration on each call. Restart the server to change
the state folder or the project selection.

| Tool | What the agent receives |
| --- | --- |
| `list_runs` | The console board by stage, including totals. Optional `project` narrows the selection. |
| `show_run` | Status, steps, findings and recorded evidence for one `run` number. |
| `list_decisions` | Waiting questions, risks and run numbers. Optional `project` narrows the selection. |
| `show_gate_results` | Check names, outcomes, durations and times when recorded. No logs or check output. |
| `show_budget` | Today's local spending. Project selections show spend by project and only the name and reached status of each shared limit. |
| `prepare_queue_draft` | A local draft name, project and issue. Nothing starts. |

Both optional filters take the full `WORKSPACE/PROJECT` pair. A project selection
hides runs without that recorded pair. It also hides recovery approvals of services
whose `hotfix` settings name no selected project, and a stopped watcher, which
belongs to no project. Other projects' runs look like missing
runs. Shared amounts, provider breakdowns, models, roles and issue totals can
describe other projects, so the scoped budget omits them. A shared limit can
show `reached` because of spending by other projects. Limits of one workspace
(`workspace_limits`) are not listed.

Each tool reply contains one marked text item with compact JSON. Commands and
local paths are withheld. A request line can contain up to 64 KiB. A reply fits
in 32 KiB including its JSON frame. For shortened lists, `shortened` gives
the list path, number shown and total. Each process accepts 60 tool calls in
a rolling minute. A refusal tells the caller how long to wait.

## Review a draft

Supply `workspace`, `project`, `environment`, `tracker`, `issue`, `base` (the full
Git commit), `policy`, `task` and optionally `scope` (default `.`). Use absolute
paths for the two existing files. After resolving links, each must be in the
workspace or configuration directory and outside Factory state and `.git`.
The tool reads these files with the owner's permissions. The private catalog
shows the owner their paths and checksums. The agent receives neither paths
nor checksums in the reply.
Factory reads the tracker identity and prepares the same version 1 catalog as
`queue draft`. It refuses stopped work and issues with a known intake run.
It creates no run, queue entry, tracker claim or comment.

The private `drafts` directory under the state folder holds up to 20 waiting drafts.
A file for an issue with a recorded run no longer counts toward that limit.
Repeating identical content returns the existing name. Factory never replaces
or removes drafts. A queue worker does not scan this directory.

1. Run `metaphor-factory --config /absolute/factory.json queue drafts`. Each line
   names a file and reports whether its issue already has a run. Inspect any
   unreadable file separately.
2. Read the file and inspect the issue, target, base, scope, policy, programs
   and task yourself. A draft can propose unsafe work. Delete the file to
   decline it.
3. To admit the work, run `metaphor-factory --config /absolute/factory.json queue import FILE`
   with that individual file path. Import checks identity and file checksums.
   A running worker can then take the task. Remove the reviewed file yourself
   when you no longer need it.

## History and security

The server checks the full history once per start, on the first tool call
that finds a database. Later calls check the first and last entries before
reading. Damage in the middle can go unnoticed until the next full check.
Run `audit verify` for a complete check and `audit export` to see public entries.

Factory records the first ten calls per action in 24 hours individually,
including unknown tools, refused drafts and requests that return an existing
draft. It counts later calls in
`history_refusals` and writes a `calls:N` summary before the next individual
entry for that action. The client name and version are self-reported, screened
and shortened. They and the project are private details subject to retention.

Creating a new draft always gets two entries, even after ten calls. After
checking the inputs, duplicates and capacity, Factory commits a start before
creating the temporary file and records success or failure afterward. The
pair accounts for the call. If the start cannot be recorded, no file is written.

While a writer holds the database lock, readable calls can still return.
Draft calls are refused with advice to retry. Factory keeps pending counts for
both in memory and retries on the next write and at
normal shutdown. Counts can be lost if the process is killed or the lock
persists through shutdown. Detected damage prevents access. Run a writing
Factory command once to upgrade old records. With no database, reads show
empty records and create nothing. A draft can initialize the database.

Factory refuses to start the server when `CODEX_SANDBOX` is set. This is a
guard against accidental use. Factory workers depend on their sandbox denying
access to the state directory. Codex workers ignore user configuration and
Claude workers receive a strict empty MCP configuration. A program with your
full rights, such as a host gate or an agent with an unrestricted shell, can
already run every Factory command. Project selection only limits this server.
