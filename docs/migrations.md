# Prove a migration in both directions

Add `migrations` to a version 1 operator policy alongside the ordinary gates. Without this section there is no migration step, prompt text or change to the policy digest. The example uses a project adapter installed by the operator.

```json
{
  "migrations": {
    "paths": ["db/migrations"],
    "engine": "sqlite",
    "paired": true,
    "require_rls": false,
    "apply_all": ["/opt/project/bin/check-db", "base"],
    "apply_one": ["/opt/project/bin/check-db", "up"],
    "rollback_one": ["/opt/project/bin/check-db", "down"],
    "load_data": ["/opt/project/bin/check-db", "generate", "10000"]
  }
}
```

Keep the policy, executables, scripts, credentials and client configuration outside the repository. Use this with trusted local gates on a disposable host. The offline container worker cannot run host database commands. The adapters run with the operator's permissions. A cleared environment does not confine malicious code. Restrict network and filesystem access independently and use only a dedicated test server and role. Never use a shared database or a production copy.

## Files and review

When integrating after the target moves, add a [shared migrations rule](moved-target.md#shared-files) to catch duplicate or out-of-order numbers before replay.

Each path is a repository-relative migration directory. Keep unrelated files out of it. Factory compares the base and tested Git trees after every implementation commit. Editing, moving or removing any released file holds the run. Append migrations in increasing filename order with unique numeric versions. Keep numbers zero-padded. Factory recognizes `name.up.sql` and `name.down.sql` pairs automatically. Set `paired` to require them even in a new directory. For one-file migrations such as Laravel, omit `paired`. Both directions receive the same file.

Changes under these paths require the additional runner gate named `migrations`. The round's `migration-assessment.json` records the static result even on a hold. SQL findings include the path and line. Reviewers see them with the check assessment. Destructive down statements are advisory. Enable `require_rls` for a warning when a created table lacks a matching enable statement in the same file. This cannot prove that policies correctly isolate companies. The reader recognizes a subset of DDL. It reports unknown effects for unsupported statements, procedural bodies, unreadable text and non-SQL migrations.

## Adapter contract

Factory passes each command as an argument vector. Use an absolute executable. No implicit shell, path substitution or repository command discovery occurs. The working directory is a private staging area containing committed migration files at their original relative paths. The environment starts empty with a fixed system PATH. The adapter must fail on errors and use only the supplied target. Disable dotenv, connection overrides, client startup files and script directives that can switch connections or run local commands. For SQL files use a driver that submits SQL directly. For a framework use an operator-installed adapter configured to read the staged directory.

* `FACTORY_DATABASE` is the absolute SQLite file or PostgreSQL database name. PostgreSQL also receives `PGHOST`, `PGPORT`, `PGUSER` and `PGDATABASE`.
* `apply_all` sees only base migrations and applies them in order. Handle an empty base.
* On the populated pass, `load_data` generates synthetic rows after the base. Include realistic volumes, nulls, different companies, boundary values and relationships. Omit this command only for simple schemas. The fallback tries 1,024 default inserts per empty table. Constraints may require a project generator.
* Factory adds one migration at a time. `FACTORY_MIGRATION` names the staged relative file for `apply_one`, then `rollback_one`, then `apply_one` again. Each successful reapplication is the starting point for the next migration.

The gate repeats the whole sequence on separate fresh databases. It checks for lost rows on the first up, compares rollback with the preceding state, and compares reapplication with the first up. Each comparison covers schema and per-table counts, including framework bookkeeping tables. A step with no observable change cannot prove rollback. Counts cannot detect changed values, a delete followed by a replacement, or the correctness of a backfill. Schema comparisons cover SQLite catalog definitions and the PostgreSQL objects listed in `src/workflow/migrations/snapshot.sql`. They do not cover every server object, privileges or sequence positions. Synthetic data cannot reproduce production traffic, skew or lock contention.

## PostgreSQL and recovery

Change `engine` to `postgres` and add this object inside `migrations`. Point `bin` at the directory containing psql, createdb and dropdb.

```json
"postgres": {
  "host": "127.0.0.1",
  "port": 55432,
  "user": "factory_test",
  "bin": "/usr/lib/postgresql/16/bin"
}
```

Use a loopback IP literal or absolute socket directory. The role needs CREATEDB, access to the maintenance database `postgres` and passwordless or client-managed noninteractive authentication. Do not put passwords in arguments. Factory uses template0 and a fresh run-prefixed database name. It stores the reservation before creation. Recovery checks the original policy digest, random database comment and recorded OID, or the SQLite directory and file identities. It refuses ambiguous ownership. If interrupted, first confirm that all runner processes have stopped, restore the original policy if necessary, then run `metaphor-factory run recover <id> --confirmed-stopped`. If creation stopped before PostgreSQL recorded the comment, have the operator verify ownership independently before removing any leftover database.

Gate logs contain step durations, counts and failure summaries. Raw command output and arguments are discarded. PostgreSQL lock waits are sampled from active waits in pg_locks where waitstart is available. The maximum observed wait is a lower bound. Short waits can be missed. SQLite and runs without a usable sample say `not measured`.

For the ignored test, use an isolated local cluster on 127.0.0.1 port 55432 with the role above and pg_config on PATH. Run from the Factory checkout.

```sh
~/.local/bin/cargo-gate migration-proof test --locked --offline --lib workflow::migrations::tests::postgres_round_trip -- --ignored --exact
```
