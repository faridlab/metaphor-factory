# Select checks for a change

Use `selection` in an operator-owned policy. The following example runs the
checks for a changed module, its direct users and an unconditional smoke test.

```json
{
  "version": 1,
  "selection": "affected",
  "graph": {"program": "/usr/local/bin/direct-users", "args": []},
  "gate_dependencies": {"client": ["core"]},
  "repeat_failed": true,
  "write_paths": ["core", "client", "tools"],
  "timeout_seconds": 120,
  "attempts": 1,
  "remediation": {"gate_attempts": 1},
  "gates": [
    {
      "name": "core",
      "inputs": ["core", "tests/core.rs"],
      "operation": {"kind": "native", "program": "cargo", "args": ["test", "-p", "core"]},
      "reuse": [
        {"program": "/usr/local/bin/cargo", "args": ["--version"]},
        {"program": "/usr/local/bin/rustc", "args": ["-vV"]}
      ]
    },
    {
      "name": "client",
      "inputs": ["client"],
      "operation": {"kind": "native", "program": "cargo", "args": ["test", "-p", "client"]}
    },
    {
      "name": "tools",
      "inputs": ["tools"],
      "operation": {"kind": "native", "program": "cargo", "args": ["test", "-p", "tools"]}
    },
    {
      "name": "smoke",
      "operation": {"kind": "native", "program": "cargo", "args": ["check", "--workspace"]}
    }
  ]
}
```

Each input is a repository-relative file or directory. The map lists the
gate names each gate directly depends on. Here a change under `core`
also selects `client`. A change under `client` alone does not select `core`.
Leave out inputs for checks that must always run. Baseline, Orcargo, proof
and remote CI checks retain their own mandatory execution paths. With these
options enabled, configured browser checks run on every candidate.

## Graph command

Install a trusted, read-only executable at an absolute path on the gate host
or in the worker image. Keep its code and configuration outside provider
control. Factory supplies the tested checkout as the working directory and a
JSON array of paths on standard input. It computes the diff against the
approved base after each implementation, including repairs. Renames include
both paths. For input `["core/src/lib.rs"]` an example response is

```json
{"complete":true,"entries":[{"file":"core/src/lib.rs","users":["client/src/main.rs"]}]}
```

Return exactly one entry per changed path, including an empty users array
when there are no direct users. Report `complete: false` if coverage is
uncertain, including for deleted files. The runner cannot discover an omitted
edge in a graph that claims completeness. Unknown fields, invalid paths,
missing entries, an unavailable command, a nonzero exit, output above 1 MiB
per stream or a timeout cause a full check without reuse. The time limit is
the shorter of 30 seconds and the policy timeout.

Unclaimed files and shared settings such as lockfiles, toolchains, build
scripts and test configuration also trigger a full check. Factory treats
common configuration formats including JSON, YAML and TOML conservatively.
Keep custom shared configuration outside module inputs so changes run
everything. Skipped receipts include the reason and the sorted paths
considered. A skipped gate cannot prove a criterion.

## Reuse and full runs

Only opt in to `reuse` for deterministic native tests. List version commands
for **all** tools the test uses. Each must succeed with nonempty standard
output and empty standard error. Include all source and test dependencies in the declared inputs.
Factory compares Git paths, modes and content IDs, the command and policy,
project, environment, slot, worker image and limits, and version output. A
hit references an earlier verified passing receipt in `reused_from`. Missing
or changed receipts force execution. Never declare environment checks as
reusable tests.

For the weekly run, pass `--full` to `run execute` or `queue enqueue`, or set
`"selection": "full"`. This bypasses graph selection and all gate reuse.
Policies using these options re-evaluate checks on resume. Policies without
the new options retain the previous `reuse_on_resume` behavior.

## Decide on failures

With the new policy options, Factory checks a repairable failure once on a
clean checkout of the approved base before spending a gate repair attempt.
It compares failed test names from Rust and pytest output when available.
A matching failure, or failures on both revisions with only pass/fail data,
holds the run. Inspect `run audit`, `queue decisions` and `console show`.

With `repeat_failed` enabled, Factory first repeats the failed test once on
the tested revision. A changed outcome or different failed tests holds the
run as unreliable. The original failure and repeat have separate receipts.
Use the registered tracker to preview the follow-up for each gate and test
identity. With no recognized test name the gate identifies the issue.

```sh
metaphor-factory findings unreliable "$RUN"
metaphor-factory findings unreliable "$RUN" --create
```

Only the second command creates backlog issues. Repeating it uses the
existing proposal marker. After resolving a hold, register a fresh run.
