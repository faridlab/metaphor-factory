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
