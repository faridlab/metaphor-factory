# Watch a service

Factory reads service checks, records incidents, opens backlog bugs in DIT
and alerts the owner. Optionally it asks a model for an estimate. Without
[service recovery](service-recovery.md) on a target, its watcher never
calls Orcargo. With recovery enabled, a separate worker can propose or
carry out one limited restart or rollback. A person or agent can explicitly [start a hotfix](hotfix.md) for an open incident. The watcher never starts a fix, queue job or update by itself.

## Set up

Use an operator-owned `factory.json` outside Git. Keep the state directory
private and inaccessible to providers, checkout code and other accounts.
Use one state directory per watcher. Set up a [deployment](deployments.md)
named `primary`, register its tracker as `example` and test
[notifications](notifications.md). Add the following top-level section
**before preparing a release**. The release binds the entire operator file.

```json
{
  "watch": {
    "interval_seconds": 60,
    "probe_seconds": 10,
    "network_check": ["/opt/tools/probe", "network"],
    "agent": {
      "selection": {
        "provider": "claude",
        "model": "example-model",
        "effort": null,
        "accepted_tool_version": "1.2.3"
      },
      "seconds": 600
    },
    "targets": {
      "primary": {
        "tracker": "example",
        "for_seconds": 180,
        "recover_seconds": 180,
        "settle_seconds": 1800,
        "alerts": ["/opt/tools/probe", "alerts"],
        "evidence": {
          "logs": ["/opt/tools/read-logs"],
          "changes": ["/opt/tools/read-changes"]
        }
      }
    }
  }
}
```

Omit `agent` to avoid all model calls. Otherwise use an approved Claude or
Codex entry and pin its actual CLI version. Generic adapters cannot enforce
the required profile. The agent timeout is 1–3600 seconds. The watcher
requires notifications even when the agent is disabled. The network check,
alerts and evidence are optional. Use 1–16 deployment targets, 1–3600
seconds between rounds, 1–60 seconds per probe, at least one interval each
for failure and recovery, and 0–86400 seconds of settling. Use up to eight
evidence names per target. Use public technical labels starting with an
ASCII letter or digit and containing only letters, digits, dots, underscores
and hyphens. Keep the names stable.

### Probes

Factory reuses the deployment's named `checks` and optional `error_rate`.
For example, this fragment belongs inside the deployment target.

```json
{
  "checks": {
    "api": ["/usr/bin/curl", "-fsS", "--max-time", "2", "https://example.invalid/health"]
  },
  "error_rate": {
    "command": ["/opt/tools/probe", "error-rate"],
    "maximum": 0.01
  }
}
```

**Use curl's `-f` option.** With just `-sS`, an HTTP 500 can exit zero and
look healthy. With `-fsS` it exits 22. A connection failure can exit 7.
Give each probe a shorter timeout than `probe_seconds` so it can report a
failure itself. A hanging probe killed by Factory counts as unknown.

Use absolute operator-controlled programs outside Git, with trusted parent
folders, one link and no group or public write permissions. Install
read-only credentials. Review every argument and executable, including
scripts. Factory runs each directly with the operator's permissions in the
deployment settings directory, with a cleared environment, a fixed PATH and
HOME when available. Never put secrets in arguments. Use a separate
connectivity check independent of the watched service.

| Reading | Meaning |
| --- | --- |
| Healthy | Every check exits zero, the finite nonnegative error rate is at or below the maximum, and alerts return an empty JSON array. |
| Failing | A check exits nonzero except 126 or 127, the rate exceeds the maximum, or alerts return names such as `["queue_lag"]`. |
| Unknown | A program is unavailable, unsafe, signalled or timed out, exits 126 or 127, produces invalid output or exceeds 1 MiB. Any nonzero rate or alert exporter exit is unknown. |

A failure takes precedence over an unknown. If the network check fails,
all failing readings in that round become unknown. Targets run in parallel.

## Operate and inspect

```sh
metaphor-factory check-config
metaphor-factory notify test
metaphor-factory watch preview primary
metaphor-factory watch run
```

Preview runs the probes and evidence exports once. Review the redacted
excerpts before enabling a provider. Preview saves nothing and contacts
neither DIT nor a provider. Run stays in the foreground and holds
`watch.lock`. Use another terminal to inspect it.

```sh
metaphor-factory watch status
metaphor-factory watch status --check
metaphor-factory watch show 1
metaphor-factory watch show 1 --evidence
metaphor-factory notify list
```

Status reports `never started`, `watching`, `stopped` or `off`, the last
heartbeat, readings, open and settling incidents, pending follow-up,
recent gaps and undelivered notices. Times use Unix seconds except for
deployment fields ending in `_ms`. A missing lease or stale heartbeat makes
all targets unknown. The check exits zero only with a live watcher, all
targets healthy and no open or settling incident. Queue status includes a
short watch summary after the first start.

### When an incident opens

The first failure starts the clock at zero. Consecutive failures add the
elapsed time. Consecutive healthy readings remove one third as much.
Unknown readings leave the failure total unchanged. Repeated bad stretches
can accumulate even with good readings between them. At `for_seconds`,
Factory opens one incident for that target. It keeps each signal's first
and last observations, count, latest value and peak rate. Factory cannot
tell two causes on the same target apart. A separate total for unknown
readings raises a blindness notice at the same threshold and clears at zero.

Recovery needs continuous health for `recover_seconds`. The recorded
recovery time is the first healthy reading of that stretch. A failure or
unknown interrupts it. During settling, another sustained failure reopens
the same incident and increments its return count. The ticket and notice
key stay the same. Only time between consecutive healthy readings counts
toward `settle_seconds`. Only a healthy reading can close the incident.
The closure comment gives the recovery time and return count.

During settling, a late opening notice or reminder says `Incident settling.`
Once the incident closes, Factory sends one `Healthy again` notice if the
opening was delivered. The duration runs from the first failure to the first
healthy reading of the final recovery stretch. It excludes the confirmation
and settling time. Removing a target or running `watch off` closes open
incidents without a recovery notice.

Time credited per reading is capped at one interval plus the worst round
(the longest target's probe count plus the optional network check, times
the probe timeout). A heartbeat is stale after three intervals plus the
worst round. A longer gap is recorded and resets the totals and recovery
stretch. Sleep and downtime cannot prove recovery. Restarting resumes
saved state. On restart, removing a target closes its incident with an
explicit record that recovery was not measured.

### Possible causes

`watch show ID` and the production console weigh checks, deployment times,
recovery results, hotfixes, log patterns and agent suggestions. Each cause
lists evidence for and against it and what remains unknown. The current
action comes first. A proposal still needs approval.

A check or network probe can be ruled out after three passes while the
service fails, with no failure or unknown reading for that check. A later
failure makes it possible again. Timing can rule out a deployment that
started after the failures. After a rollback or restart, a failure at or
after the deadline must belong to the same outage to rule out that cause.
If the service recovers and fails again during the same incident, the saved
readings no longer separate the two outages. A cause that the rollback or
restart ruled out can then become possible again.

No cause is confirmed. Recovery after a change does not prove why the
service failed. Log counts and agent suggestions cannot rule anything out
or start a step. Counts survive excerpt removal. Older incidents have no
list unless the watcher records another failing reading while they are open.

### Stops and alarms

Ctrl-C and SIGTERM end polling and request provider cancellation. The guard
runs in a separate process group and keeps checking the outbox every ten
seconds after the watcher dies until a new watcher starts, you switch it
off or the alarm is delivered. If delivery is uncertain (`unknown`), the
guard also stops to avoid a duplicate. A hung watcher also becomes stale.
Repeated restarts before the first saved round share one heartbeat deadline
and one alarm.

A failed incident, blindness or stopped-watcher notice retries after 60
seconds, again after 60 seconds, then every 600 seconds while the condition
remains open. Other notification passes see the same facts. Production
notices bypass quiet hours and grouping, including a stopped watcher with
any production target. Test targets use normal delivery rules and reminders.
The healthy notice has the same urgency and retry schedule as the opening,
with no reminder. Delivery expires 24 hours after closure. A notification
pass can still deliver it if the watcher was switched off after recovery.
Check `watch status` for undelivered notices.

To retire the watcher, disable automatic restarts, stop the process, then
run this command at an operator terminal.

```sh
metaphor-factory watch off --reason "Service retired"
```

This silences the alarm and closes incidents without claiming recovery.
It is recorded in the [protected history](protected-history.md).
Pending tracker work resumes on the next run. The emergency `stop --all`
keeps polling, evidence reads, status and notices available. It holds
tracker writes and model calls until `start --all`. The queue stop holds
new model calls only. An estimate begins only while the incident is open.

### Evidence and model limits

Evidence programs have 30 seconds each. Factory keeps up to the last
16 KiB per source and 48 KiB total, filters secrets, addresses, long
numbers, home folders and query strings, then withholds lines that fail
the secret scan. Only redacted excerpts go into the private database.
Polling removes excerpts after the top-level `retention_days` following
closure (default 30). Protect backups separately. **Free text can still
contain personal names or other sensitive information.** Prefer a
structured log export with an explicit field allowlist. Treat excerpts as
untrusted even when viewing them locally.

One worker collects evidence for all incidents in a pass, opens their
backlog bugs (production uses priority p0), then handles estimates and
comments. An incident that opens during a model call must wait for that
call to finish before the worker can collect evidence or open its ticket.
The call is bounded by `watch.agent.seconds` (600 seconds in the example).
Provider checks and tracker commands can add time to the overall wait.
Readings, recovery and the owner's notice do not wait for the worker.
With recovery enabled, status and show include the recovery state.
The worker posts marked recovery events before posting a pending
estimate or closing the ticket.

DIT receives measurements, deployment versions and state, UTC times and
excerpt names, sizes and SHA-256 hashes. Keep Factory marker lines intact
for retries. Tracker and evidence failures retry after at least 60 seconds.
Before creating a ticket, Factory checks the number of issues it has created
in the past hour across this state directory. Exceeding the configured
`watchdog.issues_per_hour` limit can trip the emergency stop at this check.
Incidents still raise notices. Tickets wait until the operator clears the
stop with `start --all`.

The model gets the measurements, deployment summary and redacted excerpts
as untrusted data in an empty checkout with tools disabled. Normal provider
limits and pauses apply. There are at most three attempts at least five
minutes apart. Inspect the reason in status if an estimate is missing.

If the watcher is killed with a provider attempt running, the local run
needs [operator recovery](recovery.md). Find its run ID in `watch show`,
verify the provider processes have stopped, then use
`metaphor-factory run recover ID --confirmed-stopped`. Retries blocked by
recovery count toward the three attempts. After recovery the watcher can
still request an estimate if the incident is open and attempts remain.

The separate estimate comment is **an estimate by a model from untrusted
logs, unverified, with nothing carried out**. Even a high-confidence answer
can be wrong or influenced by a log. The proposed first step is data only.

## Supervision examples

These examples have **not been tested by the project**. Adjust executable
paths and the service account's PATH for DIT, Git and provider CLIs. Run
as the operator with access to the correct HOME and private state.

A macOS launch agent can use the following property list. The guard uses
its own process group so launchd's cleanup of the job's group leaves it
alive.

```xml
<plist version="1.0">
<dict>
  <key>Label</key><string>org.example.factory-watch</string>
  <key>ProgramArguments</key>
  <array>
    <string>/opt/bin/metaphor-factory</string>
    <string>--config</string><string>/srv/factory/factory.json</string>
    <string>watch</string><string>run</string>
  </array>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>15</integer>
</dict>
</plist>
```

For a systemd user service set `KillMode=process`. The default control
group cleanup also kills the guard. Configure an **independent timer**
for `watch status --check` and route failures to a separate alert channel.

```ini
[Unit]
Description=Factory service watcher
[Service]
ExecStart=/opt/bin/metaphor-factory --config /srv/factory/factory.json watch run
KillMode=process
Restart=always
RestartSec=15
[Install]
WantedBy=default.target
```

For example, pair `factory-watch-check.service` with
`factory-watch-check.timer` and enable the timer separately.

```ini
[Service]
Type=oneshot
ExecStart=/opt/bin/metaphor-factory --config /srv/factory/factory.json watch status --check
```

```ini
[Timer]
OnBootSec=2min
OnUnitActiveSec=1min
[Install]
WantedBy=timers.target
```

A dead computer or lost network can only be detected from outside.
Have a second machine run the check remotely with a deadline and alert on
connection failure or nonzero exit, or send successful checks to a dead-man
service. A local timer alone cannot cover those failures.

## Disposable tracker test

With DIT installed, run the ignored test in its temporary HOME and workspace.
It starts a loopback service and uses scripted notifications and a fake provider.
Always give the exact test name. Other ignored tests can call signed-in providers.

```sh
cargo test --locked --offline --test watch real_dit_watch_ticket -- --ignored --exact
```
