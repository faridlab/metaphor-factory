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

## Parallel work inside one run

The optional policy section below allows up to three simultaneous checks
within one gates step. It also requests two independent read-only review
passes on each patch or file group. Omit `reviewers` to keep one reviewer.

```json
{
  "parallel": {
    "max": 3,
    "reviewers": ["correctness", "compatibility"],
    "reservation": {"tokens": 12000, "cost_usd": 0.50}
  }
}
```

`max` ranges from 1 to 4. Omitting the section or using `{"max":1}`
keeps the original serial workflow. Separate workflow steps, implementation,
planning, approval, tracker updates and integration stay in sequence.

Factory batches adjacent trusted local native gates in policy order. Each
gets a disposable checkout of the tested commit with its own Git metadata.
Generated files, including ignored files and dependencies installed in the
original checkout, are absent. Allow space for up to `max` extra copies on
the state volume. Factory checks free space before the batch and after
each checkout. A local command still has the operator's host permissions.
Use only trusted commands and keep inputs in the tested tree or in
explicitly approved external locations.

Declare every shared service, directory or other external dependency in
the gate's `resources`, for example `["port:8080", "database"]`. This
includes any shared slot variables that lead two gates to the same files
or service. A shared name ends the batch even if its host count is larger
than one. Each batch takes its permits together and releases them after
all processes stop. Orcargo, baseline comparisons, reproduction and
refactoring proofs, browser walks, migrations, hidden scenarios and
container gates stay serial. Container cleanup and mounts belong to the run.

With parallel work enabled, Factory adds `rust-build` for visible Cargo
and rustc commands. Add it explicitly to scripts, aliases and other
commands that can build Rust behind the scenes. This allows one build per
run and at most three across runs sharing the same state database. Use the
host's build limiter as well for builds outside this store.

A mandatory failure stops the other running process groups and waits for
them to exit. Receipts follow policy order. A stopped gate has outcome
`unavailable` and failure reason `cancelled`. Only passing receipts that
match the original revision, policy, environment and slot can be reused
when `reuse_on_resume` is enabled. An interruption before a batch writes
its receipts causes those checks to run again.

Supply two to `max` distinct review focus names of up to 32 characters.
These name independent sessions of the same approved review provider and
model. Each receives the same revision and a focus in its prompt. Each
session must satisfy the normal evidence and resolution checks. Factory
keeps findings in policy order, joins matching identities at the highest
reported severity and records their sources in `reviewers`. See
`review.unique_findings` in `run audit` for each focus's contribution.

The optional `reservation` gives a positive token and USD estimate per
session. Factory counts running estimates against both operator and
provider limits before starting new calls. Reported usage replaces the
estimate when the attempt finishes. Estimates cannot cap a live call.
Without estimates, any token or price limit makes the review passes run
one at a time. See [provider limits](local-audit.md#provider-limits).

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

### Secret-like variables

A host gate can list an exact name such as `TEST_TOKEN` in `allow_sensitive`
to receive a shell variable whose name would otherwise be withheld. List the
name in the same gate's `environment_variables`. Use distinct shell variable
names with the same case as in the shell. The exception applies only to that
gate. Container gates and private `security.v1` checks refuse the option.

Factory checks `allow_sensitive` names case-insensitively and refuses the
following names.

- Claude and Codex adapter sign-in settings and names containing `ANTHROPIC`,
  `CLAUDE`, `OPENAI`, `CODEX` or `PRIVATE_KEY`.
- Names starting with `GEMINI_`, `MISTRAL_`, `GROQ_`, `OPENROUTER_`, `ZAI_`,
  `ZHIPU_`, `XAI_`, `DEEPSEEK_`, `COHERE_`, `TOGETHER_`, `HF_` or `HUGGING`.
- Names starting with `AWS_`, `AZURE_`, `GOOGLE_`, `GCP_`, `GCLOUD_`,
  `CLOUDFLARE_`, `DIGITALOCEAN_`, `CF_`, `ARM_`, `ALIBABA_`, `ALICLOUD_`,
  `OCI_`, `HCLOUD_`, `VERCEL_`, `NETLIFY_`, `HEROKU_`, `GITHUB_`, `GH_`,
  `GITLAB_`, `BITBUCKET_`, `GITEA_` or `FORGEJO_`.
- The exact names `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, `SSH_AUTH_SOCK`,
  `SSH_ASKPASS` and `GIT_ASKPASS`.

This list covers known names. Factory accepts a credential under another
name, such as `DATABASE_URL` with a password or `APP_TOKEN`. The operator
decides whether to name it in `allow_sensitive`.

The plan lists the allowed names and warns that the gate receives those
secret-like variables when present. The gate receipt lists forwarded names in
`environment_variables`. Factory masks exact value lines of 8 bytes or more
in gate output and diagnostics. It does not search for a line shorter than
8 bytes, even if the full value is longer. Masking of credential assignments
such as `TEST_TOKEN=7` still applies.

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
only three. Other resources require an explicit count in serial policies.
When parallel work is enabled they default to one. All names are taken
together for one gate invocation and released when it stops. A waiting gate
holds no named permits. Gates using a slot or named resources also check
available space on the state volume and memory when reported. Linux uses
`MemAvailable`. macOS uses free and inactive pages from `vm_stat`. These are
point-in-time checks. Omitted thresholds default to zero.

Follow `resource_wait` events with `console follow <id>`. Attempt zero means
the first provider has yet to start. When Factory obtains the reservation,
`resource_acquired` reports the time since the first wait, even if the
reason changed. A cancelled wait has no acquisition event. This time is
separate from the check duration and does not count against the gate
timeout or [provider limits](local-audit.md#provider-limits). Use
`run cancel <id>` to cancel an active wait.

Once the command starts, a build wrapper waiting for a slot or Cargo
waiting for a file lock uses the gate timeout. Factory cannot measure
those waits separately or extend the limit. Declare the shared resource
on the gate, for example `"resources":["rust-build"]`, and set its count
to the available capacity so Factory can wait before starting the command.
Other processes outside Factory can still hold locks.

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
