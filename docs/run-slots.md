# Separate resources for local runs

Add a `slot` to an operator-owned workflow policy when gates start local services.
Factory reserves one range for the run before baseline checks or implementation.
All checks and repair rounds in that run share it. Factory attempts cleanup
after review, failure or cancellation, before DIT publication and the
separate Metaphor completion check. The repository writer and Orcargo
locks still apply. Runs in independent repositories can use the same pool.

This example policy offers four ranges of eight TCP ports, starting at 24000.
The two optional commands are examples of installed, trusted operator programs.
Omit them for projects without external resources.

```json
{
  "version": 1,
  "write_paths": ["src"],
  "timeout_seconds": 120,
  "attempts": 1,
  "slot": {
    "first_port": 24000,
    "ports_per_slot": 8,
    "count": 4,
    "prepare": {
      "program": "/opt/fixture/bin/prepare",
      "args": [],
      "environment_variables": ["FACTORY_DB_PREFIX", "FACTORY_COMPOSE_PROJECT"]
    },
    "remove": {
      "program": "/opt/fixture/bin/remove",
      "args": [],
      "environment_variables": ["FACTORY_DB_PREFIX", "FACTORY_COMPOSE_PROJECT"]
    }
  },
  "gates": [
    {
      "name": "web tests",
      "operation": {"kind": "native", "program": "./scripts/web-test", "args": []},
      "resources": ["rust-build", "web-test"],
      "environment_variables": [
        "FACTORY_PORT_START", "FACTORY_PORT_END", "FACTORY_DB_PREFIX",
        "FACTORY_CACHE_DIR", "FACTORY_TEMP_DIR", "FACTORY_COMPOSE_PROJECT"
      ]
    }
  ]
}
```

## Gate variables

List only the names a gate needs in its `environment_variables`. Generated
values override shell values for these names. Wire them to your tools in the
gate script. Factory does not change tool defaults or provide connection URLs.

| Name | Value |
| --- | --- |
| `FACTORY_PORT_START` | First TCP port, inclusive |
| `FACTORY_PORT_END` | Last TCP port, inclusive |
| `FACTORY_DB_PREFIX` | Run mark followed by an underscore |
| `FACTORY_CACHE_DIR` | Absolute private cache directory |
| `FACTORY_TEMP_DIR` | Absolute private temporary directory |
| `FACTORY_COMPOSE_PROJECT` | Exact run mark for `docker compose -p` |

The mark starts with `mf`, a random 24-digit lowercase hexadecimal store ID,
an underscore and the decimal run ID. The database prefix takes at most 47
bytes. Use a fixed short suffix such as `web` and stay within PostgreSQL's
63-byte limit. Never truncate the mark.

Factory checks for overlap with every reservation in the same SQLite store
and probes each candidate TCP port on `0.0.0.0`, `127.0.0.1`, `::` and `::1`.
It closes each listener before the next bind. Factory skips an IPv6 probe
only when the address family or address is unavailable. A busy port or
any other bind error rules out the whole range. Another
program can take the port between the check and the service starting.
Have the gate fail on bind errors. Never stop the other program. Use one
state directory for concurrent runners on a host. Independent stores do
not share reservations or counts.

Use `slot` only with local gates and no `unattended_worker`. Factory rejects
a slot before claiming work if the policy sets `"gate_isolation": "container"`
or a configured worker forces container gates, even with `"trusted_local"`.
[Container gates](continuation.md#isolated-workers) have no network access
and cannot see the slot's cache or temporary directory.

For container builds, omit `slot` and keep the gate's `resources` list.
Factory enforces shared counts such as `rust-build` on the host. The plan
shows `gate_isolation`, any local `slot` and the named `gate_resources` for
each gate that requests them.

## Operator limits

Set shared gate limits under `resource_limits`. Use the same settings for all
runners sharing a store.

```json
{
  "resource_limits": {
    "counts": {"rust-build": 3, "web-test": 2},
    "min_free_disk_bytes": 10737418240,
    "min_free_memory_bytes": 2147483648
  }
}
```

Each listed gate resource costs one unit. Counts must be positive.
`rust-build` defaults to three and can be lowered. Higher values still allow
only three. Other resources require an explicit count. All names are taken
together for one gate invocation and released when it stops. A waiting gate
holds no named permits. Gates using a slot or named resources also check
available space on the state volume and memory when reported. Linux uses
`MemAvailable`. macOS uses free and inactive pages from `vm_stat`. These are
point-in-time checks. Omitted thresholds default to zero.

Follow `resource_wait` events with `console follow <id>`. Attempt zero means
the first provider has yet to start. Waiting does not count against the
gate timeout or [provider limits](local-audit.md#provider-limits). Use
`run cancel <id>` to cancel an active wait.

The plan lists each gate's requests under `gate_resources`. A provider
limit, provider pause or workflow hold releases the slot and shared resources
when the run stops. A restart reserves a fresh slot and prepares it again.
The same port range can be assigned again after cleanup.

## External data and recovery

Use absolute program paths outside the checkout. Commands start in `/` with
the usual safe gate environment and only the listed slot variables as extras.
Each command must request the database prefix or Compose project. Keep
credentials outside Factory and its policy. Have the operator program use
its own local access to clone a clean test template into the exact marked
name. Refuse an existing database or project, and never use a development
database. Pair preparation with removal for anything that survives the run.

The operator owns the commands and their safety checks. Verify ownership
before deletion, drop only the exact marked database and target containers
only by the exact project or run label. Never enumerate by prefix. Removal
must tolerate partial preparation and repeated calls. Factory does not
inspect SQL or enforce what an arbitrary host program does.

Each command gets the policy timeout and a private gate receipt under
`artifacts/run-<id>/slot-prepare.json` or `slot-remove.json`. Removal runs
even after failed preparation or cancellation. Factory checks the recorded
paths and directory identities before deleting the two run directories.
It does not follow symlinks. If the runner stopped between creating a folder
and recording its identity, recovery removes it only if it is a real, empty
directory owned by the user running recovery.

A cleanup failure keeps the slot reserved. Factory reports cleanup pending
on stderr and in the progress events. The original run failure or completed
review and its evidence remain available. Approval waits until cleanup
succeeds. Check `run audit <id>` for `slot.recovery_required`.

If Factory refuses a folder, inspect the path named in the error. Check its
owner, contents and identity before restoring the original directory or
moving unrelated data to safety. After confirming the runner and its
processes have stopped, retry with `run recover <id> --confirmed-stopped`.
Successful recovery releases the slot without repeating the review.
See [recovery](recovery.md) for details.
