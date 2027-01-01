# Gate and notification programs

Factory can run an installed program for one mandatory gate or for delivery to the owner. Existing gates, provider integrations, skills, MCP servers and notification commands keep their own interfaces. Nothing starts just because a program is registered.

## Install and check a program

Review the whole program and any tools it invokes. Keep the installed file, configuration and gate policy outside Git working trees, in directories only the operator can change. Use regular files without symlinks or hard links. From the repository root, install the [sample gate](../examples/extensions/template/README.md) in a private directory and calculate its pin.

```sh
mkdir -p "$HOME/.local/lib/factory"
install -m 700 examples/extensions/template/extension.py "$HOME/.local/lib/factory/sample"
shasum -a 256 "$HOME/.local/lib/factory/sample"
```

Use the installed absolute path and replace the placeholder with the 64 lowercase hex digits. Merge the entry into the operator's `factory.json`.

```json
{
  "version": 1,
  "state_dir": "state",
  "extensions": {
    "programs": [{
      "name": "sample",
      "kind": "gate",
      "command": "/opt/factory/sample",
      "sha256": "REPLACE_WITH_REVIEWED_SHA256",
      "interface": 1,
      "permissions": ["checkout"],
      "timeout_ms": 5000,
      "output_bytes": 8192
    }]
  }
}
```

Run these commands from the configuration directory.

```sh
metaphor-factory extension list
metaphor-factory extension check sample
```

The list shows the approved settings and a digest state of `verified`, `changed` or `unavailable`. Listing never starts programs. Checking starts the real installed program. It verifies the description, expects a passing synthetic run, then checks rejection of an unsupported interface and empty input. The synthetic checkout has an all-zero revision, `index.html` and `composer.json`. A notification gets a fixed test message. Programs should avoid real delivery or external calls when `check` is true. Use `notify test` for an actual test delivery.

Add this entry to the policy's `gates` array. The operation can specify only the registered gate name. Use the plan to inspect its pin, limits and grants. Factory refuses a missing or wrong-kind registration and gate-level environment overrides.

```json
{"name":"Entry page","operation":{"kind":"extension","name":"sample"}}
```

For a notification program, set `kind` to `notification` in its registration and select it in the operator configuration. For example, after installing and registering the local log example, set the following top-level option.

```json
{"notifications":{"channel":{"type":"extension","name":"local-log"}}}
```

## Examples

Each [example](../examples/extensions/) is a standalone Python 3 file. Set the indicated environment variable to an absolute path before starting Factory. Review and pin the wrapper after any local changes, including interpreter changes.

| Program | Kind | Grant these permissions | Behavior |
| --- | --- | --- | --- |
| [browser](../examples/extensions/browser/extension.py) | gate | `checkout`, `output`, `network`, `env:FACTORY_BROWSER` | Runs a Chromium-compatible executable headlessly on the copied index page with a temporary profile. Checks the exit status only. |
| [composer](../examples/extensions/composer/extension.py) | gate | `checkout`, `output`, `network`, `env:FACTORY_COMPOSER` | Runs Composer validate and audit with plugins and scripts disabled. Audit may contact package services. |
| [local-log](../examples/extensions/notification/extension.py) | notification | `append_log`, `env:FACTORY_LOG` | Appends one JSON line to a local file. Choose an operator-owned private path outside checkouts. |

Run `python3 tests/extension_examples.py` to exercise the examples using local stand-ins. The Rust integration tests in [program_extensions.rs](../tests/program_extensions.rs) cover misbehaving programs and the CLI.

## Interface 1

Every invocation is a fresh process with no arguments. Read one UTF-8 JSON object from stdin through EOF. Write one JSON object to stdout and exit zero. For an unsupported request version or empty stdin, exit 2 with empty stdout. Factory accepts only interface 1. An older executable still works if it speaks version 1 and lists it among its supported versions.

First Factory sends a description request in an empty private directory with only the system search path.

```json
{"interface":1,"method":"describe"}
```

The reply must match the registered name and kind. Every permission must appear in the operator grant. Duplicate or extra permissions prevent the run.

```json
{"interface":1,"name":"sample","kind":"gate","interfaces":[1],"permissions":["checkout"]}
```

The second invocation receives a run request. A gate gets the tested Git revision. A notification gets a scanned message instead of a revision. Only programs declaring `output` get an additional `output` field with an absolute temporary directory path.

```json
{"interface":1,"method":"run","check":false,"revision":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
```

```json
{"interface":1,"method":"run","check":false,"message":"Factory notification test."}
```

Both kinds return the same result shape. The only statuses are `passed`, `failed` and `unavailable`. The required findings array may be empty. Supply at most 16 findings with single-line text of 1 to 256 bytes. Optional paths must be safe relative paths of at most 256 bytes. A line number requires a path and starts at one.

```json
{"interface":1,"status":"failed","findings":[{"text":"Missing heading","path":"index.html","line":1}]}
```

Unknown fields, malformed replies, unexpected versions, nonzero exits, timeouts and excess output cannot pass. A gate becomes unavailable and holds the run. An explicit failure also holds the run. A notification succeeds only on `passed`. Other results use the existing [outbox retry and failure states](notifications.md). Programs cannot approve, skip a step, select checks or change policy through a reply.

## Enforcement and trust

- Factory checks the installed executable's path and SHA-256 immediately before every start. The pin covers the executable file up to 128 MiB. Protect its parent directories against replacement between verification and launch. Review interpreters, tools and dependencies separately.
- Factory clears the inherited environment and sets `PATH=/usr/bin:/bin`. Only `run` receives present variables that are both requested and granted as `env:NAME`. Use shell identifiers up to 64 bytes. Factory refuses PATH overrides and names blocked by its gate credential filter. Keep secrets out of all grants.
- A gate that declares `checkout` starts in a fresh copy of the tested commit's regular Git blobs. There is no Git metadata, checkout filter or untracked build output. Symlinks and submodules make the copy unavailable. Other runs start in an empty directory. Working and optional output directories have mode 0700 and are disposable. Contents of the output directory never count as evidence.
- Set `timeout_ms` from 100 to 300000. Description and run share the shorter of this budget and the gate timeout or three-second notification limit. Each invocation has a combined stdout and stderr limit of 256 to 65536 bytes, set by `output_bytes`. Factory discards stderr, checks paths and redacts finding text. It waits for the process group and stops it on timeout, cancellation or overflow. Unconfirmed cleanup requires normal interrupted-run recovery. Supervised programs also obey an emergency stop, so this channel cannot deliver while Factory is stopped.
- **Programs run as the operator without an OS sandbox.** The `loopback`, `network` and notification-only `append_log` permissions are declarations. Factory cannot enforce network destinations, read-only access, writes confined to the output folder, disk quotas or cleanup of processes that escape the group. Even a program with no grants can access host files. Use only trusted programs and data. The offline worker runs image-installed commands and cannot verify this host executable inside the image. Factory rejects extension gates in container mode.

The receipt records the tested revision, gate outcome, program name, approved digest, interface and sanitized findings. The optional `reuse_on_resume` applies only to deterministic programs granted at most `checkout` and `output`. Factory checks the installed digest and receipt identity before reuse. A changed file requires a fresh review and pin. Resuming a published review repeats these gates. Programs never participate in affected-test skipping.
