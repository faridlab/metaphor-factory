# Metaphor Factory

Metaphor Factory is the planned local orchestrator for software development across existing Metaphor and Logia workspaces. It coordinates provider runs, quality gates, evidence, and human approval using DIT and Orcargo.

Planning lives in the Metaphora workspace under `docs/proposals/ADCC.md` and `docs/proposals/software-factory-handoff.md`. Tasks and checkpoints live in the separate `metaphor-dit` workspace. Run `dit -W metaphor-dit list` to find the work queue.

The MVP decision and implementation scope are tracked in DIT issue #2.

## Local run history

Create `factory.json` with a configuration version and a local state directory. A relative state directory is resolved beside the configuration file.

```json
{
  "version": 1,
  "state_dir": ".metaphor-factory"
}
```

```sh
cargo run -- check-config
cargo run -- run register --tracker metaphor-dit --issue 13
cargo run -- run show 1
```

Registration stores a run linked to the supplied DIT reference in SQLite. It prints the assigned ID and emits a JSON event on stderr. Use the returned ID to reopen the record. Provider execution and DIT state updates are separate workflow steps.

`run attempts <id>` reads persisted execution outcomes and event names. The store retains neither prompts nor raw provider output. If the runner stopped before recording an outcome, check that its earlier provider processes have stopped before running `run recover <id> --confirmed-stopped`.

## Resolve a project and environment

Extend the same configuration file with approved workspace roots and named environments. A `metaphor` workspace selects a project by name from its manifest through the Metaphor CLI. A `git` workspace selects a checkout by path relative to its approved root. Use `.` for the workspace checkout itself.

```json
{
  "version": 1,
  "state_dir": ".metaphor-factory",
  "workspaces": {
    "shop": {
      "root": "./shop-workspace",
      "source": "git",
      "environments": {
        "local": {
          "orcargo": { "config": "deployment/orcargo.yaml", "environment": "dev" }
        }
      }
    }
  }
}
```

```sh
cargo run -- resolve --workspace shop --project apps/storefront --environment local
```

Resolution checks the checkout roots and reports whether an Orcargo configuration is available. It reads project metadata without starting the environment or running operational checks.
