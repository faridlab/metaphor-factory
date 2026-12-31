# Continue Factory work between Codex sessions

Keep approved work, dependencies, claims and verification in DIT. Global AGENTS.md supplies the interaction rules when a new session starts. In an interactive Codex CLI session, use [Goal mode](https://learn.chatgpt.com/docs/long-running-work) to define the outcome and stopping condition. The desktop app also supports Persistent mode and [Scheduled tasks](https://learn.chatgpt.com/docs/automations?surface=app) with access to a selected local checkout while the Mac and app are running.

Factory's queue watcher runs approved catalog entries. The local continuation script instead starts a bounded Codex pass to check DIT, find the next authorized piece of Factory work, and continue independently of the interactive chat. It runs Codex with workspace-write access to the Factory checkout and its local DIT tracker. Work requiring public publication, deployment, or additional authority is reported for the operator.

## Prepare the macOS schedule

Run the script from the Factory checkout. The workspace argument is the parent containing `metaphor-factory` and the registered local `metaphor-dit` checkout.

```sh
python3 scripts/continue-local.py prepare --workspace "$WORKSPACE" --notify
```

Run `prepare` again after each supervisor update to refresh the installed script. Preparation copies the script and prints the path to a launch agent plist. A local administrator or the operator can use it to activate the 15-minute schedule in their GUI session.

```sh
launchctl bootstrap "gui/$(id -u)" "$PLIST"
launchctl print "gui/$(id -u)/com.metaphor.factory-continuation"
```

To stop future checks, run `launchctl bootout "gui/$(id -u)/com.metaphor.factory-continuation"`. This schedule needs the Mac to be available and the account to be logged in.

Each tick fingerprints the DIT revision, Factory checkout revision, local `origin/main` revision, and roadmap. If the roadmap is absent from the checkout, the fingerprint uses the copy on `origin/main`. A new Codex pass starts after those inputs change. A file lease prevents overlapping passes. An unchanged snapshot returns immediately. The default runtime limit is 30 minutes. Use `--interval` or `--timeout` when preparing the schedule to change those values.

While Codex runs, the supervisor stages its handoff in a temporary directory. Only a successful pass publishes `last-response.txt`.

State defaults to `metaphor-factory/.metaphor-factory/continuation`. Run `python3 scripts/continue-local.py status --workspace "$WORKSPACE"` to inspect the latest recorded outcome. Each new pass clears the previous `last-response.txt` before starting Codex. A completed pass requires a successful Codex exit and a nonblank handoff in that file. For a failed pass, check `last-run.log` for diagnostics. After resolving a failure, run a manual `tick` with `--retry` to recheck the same snapshot.

If the supervisor cannot read the snapshot inputs, it records a failed tick, clears the previous handoff, and writes the error to `last-run.log`. The next tick checks the inputs again and can start a pass as soon as they are readable.
