# Deploy a release and practise recovery

Deployments are optional. Factory starts no timer, queue job or background
deployment. Only an operator's `factory.json` can name targets. Keep it,
the state directory, stack settings, credentials and installed programs
outside Git and out of reach of providers and gates. Use one private state
directory and one target name per stack. Do not run other stack changes
during a deployment or recovery.

For continuous checks see [watching services](watching.md). Configure
optional [service recovery](service-recovery.md) and monitoring **before
preparing a release**. Adding those sections changes the operator file.
An optional `restart` argument list on the deployment, for example
`["/opt/tools/restart-app"]`, binds the operator program and arguments
to the deployment digest. It uses the same environment and time limit
as checks. Only incident recovery invokes it.

## Configure a target

Add this section alongside [releases](releases.md) **before preparing the
release**. Preparation binds the whole operator file. Configure the release's
`verify` program to retrieve the published files. Deployment repeats that
verification, even if you previously verified a download with `--folder`.

```json
{
  "deployments": {
    "staging": {
      "repository": "example",
      "kind": "test",
      "orcargo": "/opt/tools/orcargo",
      "settings": "/srv/example/orcargo.yaml",
      "environment": "demo",
      "services": ["app", "worker"],
      "checks": {
        "health": ["/opt/tools/probe", "ready"],
        "api": ["/opt/tools/probe", "api"],
        "browser": ["/opt/tools/browser-check"]
      },
      "error_rate": {
        "command": ["/opt/tools/probe", "error-rate"],
        "maximum": 0.01
      },
      "data_check": ["/opt/tools/probe", "data-digest"],
      "way_back": "propose",
      "practice_days": 14,
      "seconds": 600
    }
  }
}
```

- Set `kind` explicitly to `test` or `production`. On test targets Factory
  rejects the whole words `prod`, `production` and `live` in the environment
  name or settings path, ignoring case. Any non-alphanumeric character
  separates words. For example, `prod-east` is refused and `product-delivery`
  is allowed. One settings file can describe several environments. The
  marker check ignores its contents and only catches mistakes. Keep each
  environment's credentials separate.
- Install Orcargo 0.20.0 or newer. Use absolute, regular, single-link
  files owned by the operator or root with no group or public write access.
  Keep their parent directories trusted. Factory checks executable identities
  and settings before invocation. Orcargo handles all stack operations.
- List every service carrying the release version. Leave independently
  versioned services such as the database out of this list. Factory requires
  one running, healthy instance for each named service. All must report
  the same exact three-part version.
- Supply at least one named check. Each argument list runs directly in the
  settings directory with the operator's permissions, a fixed system PATH
  and HOME if available. Use trusted, read-only programs. Keep secrets out
  of arguments and output. A browser probe is an optional installed program.
  Exit zero on success. The optional error-rate program prints one finite
  nonnegative number in the same units as `maximum`.
- `seconds` limits each program to 1–86400 seconds. Reports and check output
  have a 1 MiB limit. Factory drains and discards logs from `backup`, `update`,
  `rollback` and `restore-drill` without a size limit.
  The settings file limit is 4 MiB. Arrange time for backup, restore
  and health checks. A timeout can leave an operation unfinished.
- Use `propose` for operator decisions or `automatic` for automatic database
  restoration on a test target. Configure Orcargo's backup, database restore
  and restore drill first. A restore can discard writes made after the backup.
  Orcargo's own automatic rollback can happen before Factory regains control.
  Omit that setting when every rollback requires a decision.

## Start and inspect

```sh
metaphor-factory deploy start staging --release "$RELEASE_DIGEST"
metaphor-factory deploy show staging
```

Use the digest from release approval. Factory checks the prepared record,
full checks, approval, tag and published artifact hashes. If the migration
comparison differs from the result saved at preparation, deployment stops.
Factory records the migration gate receipt hash when present.
For targets with watcher recovery,
the deployment receipt can also contain `release.migrations`. Factory compares
the release policy's migration paths in Git at the base tag and released
revision. If any configured folder has no regular file in the released
revision, Factory omits the field. Missing policy settings or a missing base
tag also leave it absent. For older records without a prepared comparison,
unavailable evidence also leaves the field absent. Otherwise a different
tree gives `changed`. Only `unchanged` permits incident rollback. The gate hash
alone proves no such comparison.

Factory takes a target lease and the shared Orcargo lease, checks the running version, readiness, holds and
history, then requires a new successful backup of the running version.
The release version must be strictly higher than the running version.
An existing backup cannot satisfy this step. Factory never ends a hold.

Approval and the initial version check use the named services even if
`status` reports `fail` because a backup is missing or old. Factory requires
`ok` or `warn` from `check` and from `status` after backup, update and
recovery. Receipts record the outcomes. A warning alone never triggers a
rollback.

Factory saves a started receipt before updating to the release version.
It checks the new history entry and runs status, the named programs and any
error-rate check. Inspect the JSON `state`. Only `verified` means the release
passed. `restored` means the previous version passed the recovery checks.
An update can fail before changing the database, or Orcargo may already
have gone back. Factory verifies the old version without repeating recovery.

If the result says `needs a decision` and includes a command, inspect the
change, backup time and failed checks. To accept the proposed restore, use
the **deployment** digest from the command. Confirm the database restore.
With [operator presence](approval-presence.md), supply `--operator` for both
`back` and `settle` on test and production targets. Without that section you can
omit the option and the original digest prompts still apply.

```sh
metaphor-factory deploy back staging --digest "$DEPLOYMENT_DIGEST" --operator "$USER"
```

A release hold blocks updates. Manual deployment rollback remains available
during a hold. Watcher recovery refuses holds and always keeps the current
database. Its returning receipt includes the incident and `database: "keep"`.
Factory rechecks history before asking Orcargo to roll back with database
restore and its normal safety backup. It repeats the version and program
checks on the old release.

## Production

Set `kind` to `production` and `way_back` to `propose`. Omit Orcargo's
`automatic` key completely. As a conservative check without a YAML parser,
Factory refuses production settings containing the word `automatic` or a
backslash, including in comments. This restriction covers the entire file
even when other environments share it.

```sh
metaphor-factory deploy approve primary --release "$RELEASE_DIGEST" --operator "$USER"
metaphor-factory deploy start primary --release "$RELEASE_DIGEST"
```

Approval, start and any restore require a human at an interactive terminal.
For `deploy approve`, `deploy back` and `deploy settle`, review the target,
versions and digest. Touch ID completes confirmation. In terminal mode or
without approval settings, type the requested digest once. Production
`deploy start` always asks for the **release** digest.

For a production [hotfix](hotfix.md), `deploy approve` requires one Touch ID
signature. Check every incident in the prompt. The signed statement and receipt
include `hotfixes` (incident, run, base and revision in run order) and
`expires_at` (signing time plus the shortest approval lifetime). A changed list
or expired approval requires a fresh signature. Start checks the operator,
enrolment, proof, release, environment, settings and running version. It checks
the list and expiry again after the prompt.

Factory checks Git and incident history even for an ordinary release, a merge
or a cancelled fix. A separate test target can stage the fix. Changing the
incident’s production target to test is refused. Only the original target
deploying the exact fix revision must still run the incident base. Otherwise
sign for the actual running version. The watcher measures recovery.

The local approval uses a private per-target HMAC key. It binds the target,
release, running version, settings and programs. It is consumed before
backup, even if a later step fails. Repeat approval for a new attempt.
Protect the entire state directory. Anyone controlling the operator account
or trusted executables can compromise local evidence.

## Practise on a disposable test target

```sh
metaphor-factory deploy due
metaphor-factory deploy practise staging
```

Start on the previous tagged version of the newest approved release.
Provide a `data_check` that prints a stable, nonempty single value of at
most 4096 bytes representing the data to protect. Stop other writers.
Practice explicitly authorizes an update and database restore even with
`propose`. Factory hashes the value before deployment, plants a failed
check after real checks pass, restores, verifies the old version, compares
the data and runs an Orcargo restore drill. Only `practised` counts.
The receipt includes elapsed milliseconds. The read-only due list includes
test targets with missing, failed, changed or expired practice evidence.
Run it at your preferred interval. Nothing starts automatically.

## Interrupted work

Keep `state_dir/deployments/TARGET` private and intact. It holds digest-named
snapshots, the current receipt, approvals and the latest practice result.
Receipts omit raw messages, login names, stack paths and check output.
With `approval` configured, keep the private approval and proof files too.
They contain operator names. Start moves `approval.json` to
`used-approve-deployment-DIGEST.json`. Manual recovery writes
`approve-way-back-DIGEST.json` or `settle-deployment-DIGEST.json` before
acting. These files are evidence only. A retry requires fresh confirmation.

The record's `confirmations` list retains each operation, confirmed digest,
method, key and signing time. `deploy show` checks these against the private
files and current enrolment. Read the top-level `confirmations` for verification
and any problems, and `approval` for a pending production approval. A missing
proof or retired key does not change the record digest.

Preserve the original settings and programs. Confirm that the earlier
processes have stopped and run `deploy show`. It can recheck the history and
run read-only probes. It never initiates a stack change.

A pending start, rollback or drill blocks another update. Factory compares
the earlier history and the exact new attempts. If evidence is inconclusive,
it reports `needs a decision` without a restore command. Inspect Orcargo's
history, service state, backups and data directly. Resolve any unfinished
operation with the stack owner. Recheck with `deploy show`. Never delete
the current receipt to force a retry.

After manual recovery, an operator can close a pending deployment on a test
or production target. Use the current deployment digest from `deploy show`.

```sh
metaphor-factory deploy settle staging --digest "$DEPLOYMENT_DIGEST" --operator "$USER" \
  --reason "Restored the previous version and checked the data"
```

Keep the reason to one nonempty line of up to 512 bytes without paths,
names or secrets. Factory scans it for secrets. Review the observed version
and reason. Confirm by Touch ID if required, otherwise repeat the digest
at the terminal. Settlement requires no unfinished
Orcargo attempt and healthy named services on one version. It also works
after a program or setting changed, and makes no stack change. Factory keeps the prior receipt and
records its digest, the reason, observed version and time. The `settled`
state clears the block without counting as verification or practice.

## Disposable host test

The ignored test changes a real test stack. Set `FACTORY_REAL_ORCARGO` to
the absolute Orcargo executable and `FACTORY_REAL_STACK` to a disposable
folder containing `orcargo.yaml` and an executable `data-check`. The latter
must read the stack's data, print a stable value and fail if it cannot read
it. Use environment `demo` with service `app` running 1.0.0, a healthy 1.1.0
and a broken 1.2.0. The test supplies synthetic release references, installs
1.1.0, tries 1.2.0 and checks for 1.1.0 with unchanged data. The release
fixture tests approval and published files separately.

```sh
cargo test --locked --offline real_orcargo_deployment -- --ignored
```
