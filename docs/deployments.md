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

## Release in stages

Without `stages`, everyone gets the release at once. The `plan` in
`approve`, `start` and `show` explains how the target releases changes.
Factory also prints the plan before approval and start. It stays outside
the deployment receipt.

Orcargo updates services. It cannot split requests. Set up a proxy and
two sides first. Use separate version settings. Only the new side uses
Orcargo's `version_setting`. List only that side in `services`, for example
`["app"]`. The old side keeps serving requests and writing to the **same
database**. Every migration must work with both versions. Check the plan
for changed or unknown migration files. Omit Orcargo's automatic rollback
and escaped keys, even on test targets. Factory controls the way back.

Add this object inside the deployment target.

```json
{
  "stages": {
    "shares": [5, 50],
    "share": ["/opt/tools/traffic"],
    "measure": ["/opt/tools/measure"],
    "minimum_requests": 200,
    "maximum_errors": 0.02,
    "observe_seconds": 120,
    "switch": "new-checkout"
  }
}
```

Choose one to ten increasing whole percentages from 1 to 99. Factory adds
100 at the end. Set a positive minimum request count (up to 4294967295),
an error fraction from zero to less than one and a window of 1–900 seconds.
Keep it short. Observation holds both the target and shared Orcargo leases.
The optional `switch` is a public label. After verification, `deploy show`
offers a `cleanup` title and text for its removal. It creates no ticket.

### Supply two programs

Use the same ownership, argument lists, environment and `seconds` limit
as checks. Factory hashes both programs into the configuration. Only
`share set` may change the stack. Exit zero on success. The following
arguments follow the configured ones. Print exactly the fields shown.

* `share show` prints the real versions on the old and new sides and
  the actual percentage sent to the new side, for example
  `{"previous":"1.0.0","version":"1.1.0","share":5}`.
  Use three-part versions and a whole percentage from 0 through 100.
* `share set PREVIOUS VERSION SHARE` must be safe to repeat. For zero,
  bring the old side to PREVIOUS first, then send every request there.
  The new side may still run the earlier release. Factory checks with
  `show` after every change. Before an update all requests must already
  reach the current version. Factory sets zero before installing VERSION.
* `measure VERSION SINCE` prints counts for the new side since the given
  Unix second, for example `{"requests":400,"errors":3}`. Use nonnegative
  whole counts. Errors cannot exceed requests. Count wrong results even
  when the containers are healthy.

### Decide at each step

Start authorizes only the first share. Factory checks the update at zero
and then tries that first share. It polls about every five seconds or at
the end of a shorter window. More errors than `maximum_errors` times the
larger of the request count and the minimum prove harm immediately.
A failed deployment check also means harm. Too few requests, a missing
or invalid measurement or an unconfirmed share means `unknown`. Only the
end of the window can establish health.

On harm, Factory proposes a return. Only a test target with
`way_back: automatic` returns during start or widening. Production waits
for the owner. **When the command ends, nothing widens or goes back on
its own as part of the rollout.** Keep the watcher running. It reports
incidents and leaves a staged decision to you.

```sh
metaphor-factory deploy show staging
metaphor-factory deploy widen staging --digest "$DEPLOYMENT_DIGEST" --operator "$USER"
```

Use the latest deployment digest. Each wider share, including 100, needs
a separate decision at an operator terminal, even on test. Use the same
confirmation as `deploy back`. Supply `--operator` when approval is configured.
Read the old and new shares and the fresh measurement. Widening an unknown
stage requires confirming **UNKNOWN** and its reason. Factory measures
again after confirmation. If it finds harm, the share stays where it is.
Run `deploy show` to review the return. A hold, changed history, settings or
traffic can prevent widening. Inspection measures again and can change
the digest. It never moves traffic.

| Receipt or observation | Next step |
| --- | --- |
| `started`, no update in history | Run `deploy show`. Check that nothing is running. After manual checks use `deploy settle`. |
| Updated, no stage recorded | Run `deploy show`, then sign for the first share with `deploy widen`. |
| Stage saved, share still at the earlier value | Run `deploy show`. It drops the unset stage and keeps any confirmation. Sign again with `deploy widen`. |
| Share set, timing or measurement missing | Run `deploy show`. It uses the stage start if the set time is missing. |
| Orcargo history is unreadable or does not match a staged deployment | The phase and digest stay unchanged. No command is offered. Run `deploy show` again. If history still does not match, return by hand and run `deploy settle`. |
| `staged` below 100 | Review `deploy show`. Use `deploy widen` for one step or `deploy back` to return. |
| `staged` at 100 with unknown health | Wait for more requests and run `deploy show` again or use `deploy back`. |
| Traffic differs from the receipt | Use `deploy back` or return manually and use `deploy settle`. |
| `proposed` | Review the evidence and confirm `deploy back`. |
| `returning` | Run `deploy show`. If history proves only the update, confirm `deploy back` again. A proven rollback needs only recovery checks. |
| `blocked` | Check history, both sides and the database. Recover manually, then use `deploy settle`. |
| `verified`, `restored` or `settled` | Inspect `deploy show`. No further stage is due. |

A staged return first requests zero, then runs
`rollback --database keep -y`. Even if routing fails, the rollback can
stop the faulty version. Factory requires all requests to reach the
previous version before it reports recovery. Practice is the exception.
It stays at zero and still restores data and runs the drill. Stop other
writers and use disposable data.

If configuration changes between stages, put the original settings and
programs back or return by hand and settle. Settlement checks that all
requests reach the observed version. This means zero with that version
on the old side, 100 with it on the new side, or that version on both.
If you removed `stages`, **check the share yourself before settlement**.
Factory can no longer check routing.

## Start and inspect

```sh
metaphor-factory deploy start staging --release "$RELEASE_DIGEST"
metaphor-factory deploy show staging
```

Use the digest from release approval. Factory checks the prepared record,
full checks, approval, tag and published artifact hashes. If the migration
comparison differs from the result saved at preparation, deployment stops.
Factory records the migration gate receipt hash when present.
For targets with stages or watcher recovery,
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
the **deployment** digest from the command. Check whether the command keeps or restores the database.
With [operator presence](approval-presence.md), supply `--operator` for
`widen`, `back` and `settle` on test and production targets. Without that section you can
omit the option and the original digest prompts still apply.

```sh
metaphor-factory deploy back staging --digest "$DEPLOYMENT_DIGEST" --operator "$USER"
```

A release hold blocks updates. Manual deployment rollback remains available
during a hold. Watcher recovery refuses holds and always keeps the current
database. Its returning receipt includes the incident and `database: "keep"`.
Factory rechecks history before rollback. On a target without stages,
manual rollback requests database restore and the normal safety backup. It repeats the version and program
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
For `deploy approve`, `deploy widen`, `deploy back` and `deploy settle`, review the target,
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
`used-approve-deployment-DIGEST.json`. Widening writes
`widen-deployment-DIGEST.json`. Manual recovery writes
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

For the staged test, set `FACTORY_REAL_ORCARGO` and
`FACTORY_REAL_ROLLOUT_STACK`. Use a disposable folder with `orcargo.yaml`,
environment `demo`, service `app` at 1.0.0, executables `traffic` and
`measure`, and an `address` file with the loopback URL.
Provide a good 1.1.0 and a 1.2.0 that passes health checks but fails
requests. The test sends real requests and leaves both sides at 1.1.0.

```sh
cargo test --locked --offline real_staged_deployment -- --ignored --nocapture
```
