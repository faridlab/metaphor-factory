# Fix a monitored incident

A person or an agent can start a hotfix for an open incident with a DIT ticket. The watcher never starts one by itself. Starting puts an ordinary bug fix at the front of the queue. It grants no authority to deploy. The owner still reviews the run before delivery and approves the release. One Touch ID signature on `deploy approve` covers every outstanding hotfix in the production release. Check the incident numbers. The receipt and statement list each incident, run, base and revision in `hotfixes`, sorted by run. `expires_at` is the signing time plus the shortest `approval_seconds`.

## Set up

Keep the operator files and private state outside Git and out of reach of providers. This example uses the registered tracker `example`, a local delivery branch and a service whose committed `version.json` contains `{"version":"1.1.0"}`. Replace the example programs with your own [package tools](releases.md), [Orcargo configuration](deployments.md) and [probes](watching.md). Install the [approval helper and enrol a key](approval-presence.md). Configure everything before preparing the first release because the release binds the operator file.

`factory.json`

```json
{
  "version": 1,
  "state_dir": "state",
  "workspaces": {
    "sample": {"root": "src/example", "source": "git", "environments": {"local": {}}}
  },
  "approval": {
    "presence": "touch-id", "enrolment": "approval-files/keys.json",
    "key_file": "approval-files/signing.key"
  },
  "notifications": {"channel": {"type": "macos"}},
  "releases": {
    "example": {
      "checks": {"checkout": "src/example", "branch": "main", "policy": "full.json", "seconds": 3600},
      "rule": "semver", "tag_pattern": "v{version}",
      "version_file": "version.json", "json_pointer": "/version",
      "issues": "issues.json", "previous": "previous/example.tar.gz",
      "artifacts": ["example.tar.gz"], "build": ["./scripts/package", "--offline"],
      "tools": {"compiler": ["/opt/tools/compiler-version"]},
      "version_command": ["/opt/tools/package-identity"],
      "install": ["./scripts/test-install"], "upgrade": ["./scripts/test-upgrade"],
      "verify": ["/opt/tools/copy-published-files"]
    }
  },
  "deployments": {
    "primary": {
      "repository": "example", "kind": "production", "orcargo": "/opt/tools/orcargo",
      "settings": "/srv/example/orcargo.yaml", "environment": "primary",
      "services": ["app", "worker"], "checks": {"api": ["/opt/tools/probe", "api"]},
      "way_back": "propose", "practice_days": 14, "seconds": 600
    }
  },
  "watch": {
    "interval_seconds": 30, "probe_seconds": 10,
    "targets": {
      "primary": {
        "tracker": "example", "for_seconds": 90, "recover_seconds": 120, "settle_seconds": 600,
        "hotfix": {
          "workspace": "sample", "project": ".", "environment": "local",
          "policy": "hotfix.json", "approval_seconds": 900, "confirm_seconds": 300
        }
      }
    }
  }
}
```

The optional `hotfix` object belongs only in the watch target. Resolve its policy relative to the operator file. Use 60–3600 seconds for approval and at least `recover_seconds + interval_seconds` through 86400 for confirmation. The project must be the release checkout. The integration target must match its branch.

`hotfix.json`

```json
{
  "version": 1, "workflow": "bugfix.v1", "timeout_seconds": 300, "attempts": 1,
  "write_paths": ["src", "tests", "version.json"],
  "bugfix": {
    "test_paths": ["tests"], "gate": "regression",
    "runner": {"kind": "expected_text", "failed": "regression failed", "passed": "regression passed"}
  },
  "selection": "affected", "change_size": {"limit": {"lines": 120, "files": 5}},
  "dependency_review": {},
  "integration": {"mode": "local_branch", "target": "main", "branch_prefix": "factory/task-"},
  "gates": [
    {"name": "regression", "operation": {"kind": "native", "program": "./scripts/regression", "args": []}},
    {"name": "suite", "operation": {"kind": "native", "program": "./scripts/suite", "args": []}}
  ]
}
```

Use a regression harness that discovers new tests, exits nonzero on the reproduced failure and emits the matching text. Keep the full policy in `full.json` with all project checks, including every deferred gate under its original name. For this example use the same `version`, `timeout_seconds`, `attempts`, `write_paths` and `gates` as above. Update the local issue export with the incident ticket number, title and kind `bug` before preparing the fix.

## Run in order

Run the watcher continuously in its own session. The service must already have an approved Factory release, a matching local tag and an Orcargo deployment recorded in this state directory.

```sh
metaphor-factory check-config
metaphor-factory watch run
```

Use the incident number from watch status. Set RUN from start, REVISION from the reviewed run and DIGEST from the release record. The agent can run the queue, integrate the approved branch and prepare the release. The owner runs the approval commands and production start at a terminal.

```sh
metaphor-factory watch status
metaphor-factory watch show "$INCIDENT"
metaphor-factory hotfix start "$INCIDENT"
metaphor-factory queue work
metaphor-factory hotfix status
metaphor-factory run audit "$RUN"
metaphor-factory run approve "$RUN" --revision "$REVISION" --operator "$USER"
metaphor-factory run integrate "$RUN" --policy hotfix.json
metaphor-factory release prepare example --hotfix "$INCIDENT"
metaphor-factory release approve example --digest "$DIGEST" --operator "$USER"
```

Follow the approved release instructions to tag the pinned commit and publish the exact files. Factory never publishes the package. Check the tag and publication before installation.

```sh
metaphor-factory release verify example
metaphor-factory deploy approve primary --release "$DIGEST" --operator "$USER"
metaphor-factory deploy start primary --release "$DIGEST"
metaphor-factory deploy show primary
metaphor-factory hotfix show "$INCIDENT"
```

On a [staged target](deployments.md#release-in-stages), the first approval
covers only the first share. The fix stays `deploying` while staged.
Run `deploy show primary` to see the next step. Each `deploy widen` on a
production hotfix requires Touch ID. Preserve the spent approval file.
Resolve the pending deployment before starting another fix.

Bring the delivered branch into main through the usual review and merge process. Factory never merges, rebases or pushes during a hotfix check. Only `hotfix check` can fetch the integration target among the hotfix commands.

```sh
metaphor-factory hotfix check "$INCIDENT"
metaphor-factory hotfix review "$INCIDENT"
```

## Decisions and recovery

| Stage | Reason and next action |
| --- | --- |
| queued | Wait for a worker and repository lease. Inspect queue status, pauses, changed inputs, stops and provider limits. |
| working | Follow the ordinary test, implementation, checks and independent review in run audit. |
| needs-owner | Read the run stop or deployment evidence. Without a failing regression there is no hotfix. Cancel and use ordinary work. |
| approval | Check both regression receipts, findings and deferred gates before approving the exact revision. |
| delivery | Run integration with the same policy. |
| release | Prepare the approved revision, inspect the full check and package receipts, approve and publish. |
| production-approval | Use Touch ID once. Approve again if the covered fixes change or the approval expires or is spent. For the exact fix on the original production target, check that the base version still runs. |
| deploying | At production `deploy start`, type the release digest once. After interruption inspect deploy show before retrying. The signature is spent before backup. |
| measuring | Wait for the watcher. The confirmation deadline is the update finish plus `confirm_seconds`. |
| restored | Check the recovery evidence below. Bring the fix into main and wait for the incident to close. |
| ineffective | Final. Recovery missed the deadline or health failed again. Inspect `deploy show`. Use `deploy back` for a proposed rollback or `recovery show` for a new incident. Cancel the hotfix and handle further changes as ordinary work. |
| rolled-back | The deployment restored the previous version. Inspect the service and plan ordinary work. |
| done | The watcher confirmed health and closed the incident. The released commit passed the full suite and the fix is in main. Read the closing review and prevention ticket. |
| cancelled | The work was withdrawn. A production fix still blocks releases that omit it until main includes it or every production deployment of it has rolled back. |

Recovery during the update counts from its recorded start, even if health returned before Orcargo finished checking. If the service had already recovered before the update, Factory waits through the deadline. It needs a live watcher, a healthy reading after the finish, no return of the failure and no newer incident on that target since the update started. The reason and review explain that recovery cannot prove the fix. Without a running watcher the stage stays `measuring`. The deadline starts again when the watcher returns. A later release that carries the fix does not change the measurement.

A separate test target can stage the fix. Changing the original production target to test is refused. Later releases carrying the fix and deployments to other production targets still need Touch ID while the fix is outstanding. Sign for the actual running version. If the key was removed, approve again with an enrolled key.

Start refuses `no-deployment` or `release-missing` until the Factory records can be verified. For `restored` or `pending`, inspect the deployment and resolve it first. For `changed-outside` or `different-versions`, reconcile Orcargo history and every service. A down service can still report its version. For `commit-missing` or `tag-differs`, obtain and verify the original commit and tag. There is no branch-tip fallback. Resolve unfinished ticket runs first. Only one active hotfix is allowed per incident and target. A spent production approval also prevents a second fix for the incident.

Factory accepts ancestry, an identical verbatim squash patch, a delivered recheck revision or a clean merge that would leave the target tree unchanged. This last check recognizes commits replayed one by one. A later revert still counts as included by ancestry. Review reverts separately.

For `waiting` or `conflict`, inspect the changes and resolve any listed paths. Refresh the target with `hotfix check`. A person can confirm a manual resolution from either state at the operator terminal. The commit must follow the base, touch a fix file and preserve the regression files. Unreadable history and a search beyond 4096 relevant first-parent commits stop automatic proof.

```sh
metaphor-factory hotfix confirm-main "$INCIDENT" --commit "$SHA" --operator "$USER" --reason "$REASON"
metaphor-factory hotfix cancel "$INCIDENT" --operator "$USER" --reason "$REASON"
```

Cancellation is separate from confirmation. It needs no terminal and refuses a pending deployment. The watcher posts marked updates, a closing review and a separate prevention ticket with the agent's claims labelled unverified. Unknown facts stay unknown. Timing uses recorded Unix seconds.

## Limits

- The queue gives priority over ordinary work, decision counts, health quotas and overlap estimates. Busy jobs finish normally. All safety stops and provider limits remain.
- The complete change may use at most 200 added and removed lines and 10 files. A smaller policy limit wins. Keep a different review adapter in every profile. Ticket criteria are unavailable because only bounded measurements enter the task.
- A changed dependency, migration, permission or setting is ordinary work. The same applies to sensitive, CI and container files, deletions, renames, links and submodules. Add only regular tests under test paths. Change the committed version by one patch and change only the project's matching entry in a supported root lock file. In npm lock formats 2 and 3, update both `version` and `packages[""].version` in `package-lock.json` or `npm-shrinkwrap.json`. Leave dependency versions and ranges untouched. A Cargo workspace using `workspace.package.version` with `Cargo.lock` is unsupported. The runner never edits the version itself.
- Only Factory and Orcargo changes are visible. An ordinary release prepared elsewhere is invisible. A repository without a Factory release record cannot use this path. Preserve state, receipts and the original history. A test deployment grants no production approval.
