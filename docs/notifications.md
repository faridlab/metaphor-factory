# Owner notifications

Notifications are off by default. To enable them, add `notifications` to the operator's `factory.json`. Keep the configuration outside Git repositories and private to the operator. Factory ignores repository content when choosing a channel. A task, workflow or policy cannot opt in.

On macOS, this configuration uses Notification Center.

```json
{
  "version": 1,
  "state_dir": "state",
  "notifications": {
    "channel": { "type": "macos" },
    "quiet_hours": ["22:00", "07:00"],
    "group_seconds": 10,
    "reminder_seconds": 3600
  }
}
```

On Linux use a command. On macOS a command is also available. Replace the example path with an absolute path to an operator-controlled executable outside all checkouts.

```json
{
  "channel": {
    "type": "command",
    "program": "/opt/owner/bin/deliver",
    "args": ["--inbox", "factory"]
  }
}
```

The second example is the value of `notifications`. Factory launches the executable directly from `/` with an empty environment. It passes the arguments literally and writes the message to standard input until EOF. Exit zero means success. Factory discards standard output and standard error. A command runs with the operator's permissions. Get the owner's approval before forwarding anything to an outside service. Keep credentials in the delivery tool, outside Factory, its arguments and configuration.

For a pinned program with a versioned JSON protocol, see [notification extensions](program-extensions.md). This channel uses the same outbox. It requires the supervisor to be running and cannot deliver during an emergency stop.

## Delivery and inspection

Run these commands from the directory containing the operator's `factory.json`. With another file, add `--config "$CONFIG"` after `metaphor-factory`, including when following a command in a notice.

```sh
metaphor-factory notify test
metaphor-factory notify run
metaphor-factory notify list
```

- `test` sends only `Factory notification test.` immediately, even during quiet hours. It does not create a pending notice.
- `run` collects current facts and delivers a due group. Repeat it after the grouping window for newly collected facts. Set `group_seconds` to zero for immediate delivery.
- `list` reads the outbox without sending. It shows the kind, run ID when applicable, delivery state, attempts and Unix timestamps in seconds. A closed row no longer needs attention.

`queue work` starts a separate notification process. It checks every ten seconds even during a long job or a longer queue polling interval. It checks again on exit and after the final grouping window. The queue never waits for the channel. For continuing coverage, leave `queue work --watch` active or schedule `notify run` every ten seconds. Direct runs, quiet-hour releases, retries and reminders need a running worker or another pass.

A pass checks for approval waits, pending technical plans, held runs, provider limits, emergency stops, integration failures and queue passes with failures. Run notices include the project name, issue number, a fixed sentence and a command such as `metaphor-factory run audit 7`. Factory-wide notices use `metaphor-factory queue status`. Factory removes control characters, limits project names to 48 characters, substitutes `project` for unsafe or missing names and scans the complete message for secrets. Messages contain no task, finding, branch, log, stop reason or model text.

**Approval requires the local CLI.** Inspect the current evidence and use the appropriate approval command. Replies, channel output and exit codes cannot approve work or change a run.

[Service monitoring](watching.md) supplies incident, blind-target and stopped-watcher notices. Its independent guard also runs notification passes. Production targets bypass quiet hours and grouping. The stopped-watcher alarm does so whenever a production target is watched.

An incident can have one opening notice and at most one reminder, even if the failure returns during settling. After a measured recovery closes the incident, Factory sends one `incident_closed` notice if the channel confirmed the opening. A typical message reads `sample Healthy again after 42 min. metaphor-factory watch show 3`. This notice has no reminder. It follows the opening notice's urgency and retry schedule for up to 24 hours after closure. An uncertain recovery handoff is never replayed.

[Service recovery](service-recovery.md) adds separate notices for each
open incident's proposal and stop. They point to `metaphor-factory recovery show INCIDENT`
and use the same production urgency and retry schedule as the incident.
Only the local approval command can authorize a proposed step.

## Timing and failures

The first wait opens a grouping window of 10 seconds by default, configurable from 0 through 30. A group is limited to 2,048 bytes. Additional items wait for the next pass. Factory drops resolved or superseded waits before delivery. If the fact stays open, Factory sends one reminder 3,600 seconds after the first successful send. Set `reminder_seconds` to any positive number of seconds to change that delay.

Omit `quiet_hours` for delivery at any hour. Otherwise give two different local times in 24-hour `HH:MM` form. Quiet hours include the start and exclude the end. Factory checks the local clock on each pass, including across midnight and skipped or repeated clock hours. An emergency stop bypasses both quiet hours and grouping delays.

Each handoff has a three-second deadline. After a failure, the first two retries are each at least 60 seconds apart. Incident, recovery, blind-target and stopped-watcher notices then stay in `retry` and retry every 600 seconds while the condition remains open. Other notices stay `failed` after three unsuccessful attempts.

Factory reserves the notice before launching the channel. If the process stops during delivery, `unknown` means the channel may have received the message. Factory leaves that handoff alone after restart to prevent duplicates.

## Hotfixes

[Hotfix notices](hotfix.md) cover production approval, a required owner decision or ineffective recovery, and a production fix still missing from main. Each stage event has its own key and uses the recovery retry rules. An expired approval can therefore prompt again. Run approval and holds use the ordinary run notice even without a watcher. A hold sends only one notice. Inspect the current evidence with `metaphor-factory hotfix show "$INCIDENT"`.
