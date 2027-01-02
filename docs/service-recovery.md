# Recover a watched service

Recovery is optional per [watched target](watching.md). Factory can run
one operator-supplied restart or return to a previously verified version
while keeping the current database. A test target can use a standing rule.
Production always requires a fresh Touch ID signature for one plan. A target
counts as production if either the incident or the current deployment
configuration says production.

On a test target, the API check keeps failing long after the last update.
Your rule allows a restart. Factory runs your restart program once and
waits for the watcher to measure that the service is healthy again.

On production, a new version fails just after release. Factory checks
whether it can safely return to the previous version. If it can, it sends
you the proposal and waits. Only your Touch ID approval lets the watcher
run that rollback.

## Set up

Configure [deployments](deployments.md), monitoring, notifications and
[operator presence](approval-presence.md) in the operator file outside
Git. Make these changes **before preparing a release**. Prepare again if
the operator file changes. A complete example of the target sections follows.

```json
{
  "deployments": {
    "sample": {
      "repository": "example",
      "kind": "test",
      "orcargo": "/opt/tools/orcargo",
      "settings": "/srv/example/orcargo.yaml",
      "environment": "demo",
      "services": ["app"],
      "checks": {"api": ["/opt/tools/probe", "ready"]},
      "restart": ["/opt/tools/restart-app"],
      "seconds": 60,
      "practice_days": 14,
      "way_back": "propose"
    }
  },
  "watch": {
    "interval_seconds": 30,
    "probe_seconds": 5,
    "targets": {
      "sample": {
        "tracker": "example",
        "for_seconds": 90,
        "recover_seconds": 90,
        "settle_seconds": 900,
        "recovery": {
          "after_release_seconds": 3600,
          "confirm_seconds": 300,
          "approval_seconds": 900
        }
      }
    }
  }
}
```

Omit `recovery` to keep the watcher read-only for this target. Omit
`restart` to make restart unavailable. Orcargo has no restart command.
The restart program is yours. Factory cannot know what it does. It must
only restart the named service, be safe to run once, and return after
the restart. Never use it to change data, features, money, permissions
or secrets. Review its arguments and protect its files like the deployment
checks. Factory runs it directly with the same environment, identity
checks and `seconds` limit. Output is discarded.

Set the release window to 60–86400 seconds, confirmation to at least
`recover_seconds` plus one interval and at most 86400 seconds, and approval
to 60–3600 seconds. Allow time for slow probes. Configure the release
policy's `migrations.paths` to cover all migration folders.

```sh
metaphor-factory check-config
metaphor-factory watch preview sample
metaphor-factory notify test
metaphor-factory watch run
```

Keep the watcher running. Use another operator terminal for decisions.
Restart the watcher after changing configuration. If the operator file changes
during a watch, recovery stops on the old configuration. Ctrl-C or SIGTERM
prevents new steps and waits for a running step to finish within its
program limits. Use `stop --all --reason TEXT` for an emergency stop.
It interrupts supervised programs and holds tracker writes. Polling
and notices continue.

## Test rules and one-time approvals

```sh
metaphor-factory recovery allow sample --step restart --step rollback --until "$UTC_DATE" --operator owner
metaphor-factory recovery status
metaphor-factory recovery withdraw sample
```

Use one or both steps. Use YYYY-MM-DD from tomorrow through 90 days
away in UTC. The rule ends at the start of the specified UTC day plus
one day (00:00 UTC the following day). A new rule replaces the previous
one. Withdrawal needs no terminal. It cannot cancel an already started step.

A rule binds the test target, kind, sorted steps, end and deployment
configuration digest, including stack settings and programs. Factory
rechecks these, the stored statement and any signature before use. An
expired, withdrawn, changed or unverifiable rule grants nothing. At most
one automatic step may start per target in a rolling 24 hours, including
failed attempts. Other plans wait for approval.

```sh
metaphor-factory watch show 1
metaphor-factory recovery show 1
metaphor-factory recovery approve 1 --plan "$PLAN_DIGEST" --operator owner
```

Check the target, versions, step, incident and digest in the proposal.
A live watcher and an open incident are required. Approval only records
permission. The watcher recomputes the plan. Permission expires
`approval_seconds` after signing and is spent at start. A changed plan
stops recovery. Show reports the events, authority, current verification
and whether the step started. A signature can become unverifiable later
if the key is removed.

Both decisions require the configured approval method and an operator
terminal. Terminal mode asks you to type the target and stores an unsigned
statement. Production requires `touch-id`. Check the displayed target,
step and versions before touching. With no suitable method, inspect
`deploy show TARGET`, coordinate with the stack owner and recover manually.
A test rule trusts the local account within the limits described in
[operator presence](approval-presence.md).

The compact statement uses the same purpose and version as run approvals.
Its remaining fields in order are operation (`allow-recovery` or
`approve-recovery`), target, kind, incident, step, from, to, deployment,
configuration, plan, expiry, operator, method, key and signed_at. A rule
uses an array of steps and null incident, versions and deployment. The plan
digest covers the rule terms or the compact incident plan. Times are Unix
seconds.

## How Factory chooses

A separate worker looks for open incidents every second. It waits for a
fresh failing reading from a live watcher. It ignores estimates, ticket
content and evidence excerpts. A suggestion to switch off a feature is
text only. The worker takes both deployment leases, checks the stop flag,
holds, completed history and versions, and keeps the leases through the
effect. A stopped service can still report its version. A failed last
Orcargo attempt requires a person, however old it is.

An incident opened during a [staged deployment](deployments.md#release-in-stages)
requires a person. Recovery stops with `rollout-stage`. It cannot widen
a stage or run an automatic step. For an eligible rollback after rollout,
Factory requests zero traffic on the new side before rollback and verifies
that all requests reach the old version. The same migration, predecessor
and approval checks apply.

A busy target lease stops planning immediately. If only the shared Orcargo
lease is busy, Factory releases the target lease and tries again each pass
until `confirm_seconds` after the incident opened. See `waiting` in
`recovery status` for the incident, target and deadline.

* For an incident starting after deployment began and no later than the
  release window after it ended, only rollback is eligible. The latest
  change must be that exact successful update, with a verified or proposed
  receipt, matching configuration and running version. An earlier verified
  receipt must prove the previous version at its original history position.
  That version must be the release base. The committed migration trees
  must match. Factory saves a returning receipt, rechecks history and
  requests `rollback --database keep -y`. It requires exactly one new
  successful, proven rollback. It never requests database restore or
  undoes a migration during incident recovery.
* Otherwise restart requires a failed named check in the latest reading,
  a configured restart program, no pending deployment and no stack change
  ending within the window before the incident or starting later. Rate or
  alert failures alone cannot trigger restart. Versions and history must
  stay unchanged.

Factory commits the running state and [protected start](protected-history.md)
before launching a program. A zero exit only begins confirmation.
The watcher must measure continuous health with recovery time at or
after the step started. The deadline runs from the end of the step.
Factory takes both leases again and checks unchanged history for a restart
or reconciles the returning deployment through `deploy show` for a rollback.
If either lease is busy, Factory retries until the confirmation deadline.
A timely measurement still counts if the next pass runs late. If a lease
is still busy at the deadline, Factory reports which one blocked the check.
Only a restored receipt passes for rollback. There is no second step for
the incident.

The ticket receives a marked comment for each event. Factory can post
the model’s estimate while recovery is pending. The closing comment
waits for the final recovery event. Open proposals and stops raise
[owner notices](notifications.md).

## Reasons and next actions

| Reason | Meaning | What to do |
| --- | --- | --- |
| `approval-required` | The proposed step needs your approval. | Review the plan and approve it if appropriate. Check the rule and 24-hour limit. |
| `approval-expired` | The approval expired or no longer verifies. | Check the clock and enrolment and review the proposal again. |
| `owner-approved` | The owner approved this plan for one use. | Leave the watcher running to check the plan again. |
| `started` | Factory recorded the start of the step. | Wait for the bounded program. Avoid concurrent changes. |
| `awaiting-measurements` | The command succeeded. Factory is waiting for healthy readings. | Watch the readings until the confirmation deadline. |
| `confirmed` | The watcher measured recovery and Factory verified the stack. | Monitor the settling period for another failure. |
| `rollout-stage` | A staged deployment needs a person to review the traffic and decide. | Run `deploy show TARGET`. Choose `deploy widen` or `deploy back`. |
| `deployment-active` | The target lease is busy or an Orcargo attempt is unfinished. | Coordinate with the other operator and resolve unfinished attempts. |
| `orcargo-busy` | The shared Orcargo lease was still busy at the deadline. | Check for other Factory work using Orcargo and coordinate manual recovery. |
| `emergency-stop` | The emergency stop ended recovery for this incident. | Inspect the stack and stop reason. Clear the stop only after resolving the cause. |
| `held` | The stack is on hold or Factory could not check the hold. | Ask the owner to check the hold and Orcargo access. |
| `state-unknown` | Factory could not verify the stack state or service versions. | Check Orcargo reports, program identities and every service version. |
| `changed-outside` | The stack changed unexpectedly or the last Orcargo attempt failed. | Compare actual history and versions with deployment receipts before manual recovery. |
| `configuration-changed` | The configuration no longer matches the recorded settings. | Check the original stack settings and programs against the receipt. |
| `version-changed` | The running version differs from the released version. | Identify the running release and investigate the mismatch. |
| `previous-unverified` | Factory could not verify the previous version against the stack history. | Find the original verified receipt and independently check the previous version. |
| `migration` | The release changed migration files. | Plan a data-safe repair with the database owner. |
| `migration-unknown` | Factory could not prove that migrations are unchanged from the previous version. | Check the base tag, running predecessor, migration paths and Git objects. |
| `unclear-cause` | The measurements and deployment record do not support a safe step. | Inspect the named checks, alerts, rate and pending deployment manually. |
| `changed` | The plan or its supporting evidence changed. | Discard the old plan and reassess the stack manually. |
| `restart-failed` | The restart program did not complete successfully. | Inspect the restart program, timeout and service state. |
| `rollback-failed` | Factory could not complete and prove the rollback. | Check the attempt, proof and current database before further work. |
| `watch-stopped` | The watcher was asked to stop before the command ran. | Check the stack before restarting monitoring. |
| `outcome-unknown` | The watcher stopped before it could record the outcome. | Check for surviving processes and inspect history. Never repeat the step on assumption. |
| `receipt-unresolved` | Factory could not confirm the restored deployment. | Use `deploy show`. After manual resolution follow the [settlement procedure](deployments.md#interrupted-work). |
| `not-recovered` | The watcher did not measure recovery in time. | Check service health and restore service manually. |
| `failed-again` | The service failed again during the same incident. | Investigate the return and take over recovery. |
| `recovered-first` | The service recovered before a step ran. Nothing was done. | Monitor the service during settling. No approval is needed. |
| `incident-closed` | Monitoring ended or the incident closed before recovery completed. | Check closure, target removal or disabled recovery. Outstanding permission cannot be used. |

## Limits

Every change to the target configuration, stack settings file or programs
invalidates the standing rule. Review the changes and give the rule again.
An emergency stop during an incident ends recovery for that incident for
good. Clearing the stop does not resume it. Take over manually.

A service without a `migrations` section in its release policy cannot be
rolled back by recovery. Every configured migration folder must contain
at least one regular file in the released revision. A reversible migration
still counts as a change.
The first Factory deployment has no earlier verified version for this
target. Preserve digest-named snapshots. Only Factory and Orcargo changes
are visible. Factory cannot detect someone restarting containers by hand
at the same moment. Do not make parallel changes. A crash can leave a
started entry with unknown outcome and a returning receipt. Reconcile
through the deployment commands. A stopped recovery never retries.
