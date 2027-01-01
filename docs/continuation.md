# Continue the approved Factory queue between sessions

The continuation supervisor runs a bounded Factory queue pass using an operator-approved catalog. Prepare the task and policy through the [catalog workflow](../README.md#intake-from-an-approved-catalog), and have the operator approve them before scheduling. DIT must report the issue as ready and its status must be `todo`. Implementation, gates, independent review, and any DIT publication use the regular Factory workflow. Use `queue status`, `queue decisions`, and `run audit` for progress and evidence. An owner approves the reviewed revision through the regular operator command.

## Prepare the macOS schedule

Run the script from the Factory checkout. The workspace argument is the parent containing `metaphor-factory` and the registered local `metaphor-dit` checkout. Use the existing interval when refreshing a prepared schedule. Preparation copies the supervisor and writes its launch agent plist. Activation is a separate operator action.

```sh
python3 scripts/continue-local.py prepare --workspace "$WORKSPACE" \
    --config "$FACTORY_CONFIG" --catalog "$APPROVED_CATALOG" \
    --interval 300 --notify
```

Use a Factory binary that supports `queue work --scheduled`. Specify `--factory` when the trusted binary is outside the configured path. Run `prepare` again after changing the installed script, binary path, configuration path, catalog path or launch settings. The supervisor reads the contents of the configuration and approved catalog on each tick.

A tick fingerprints the Factory checkout and integrated revision, the roadmap, the configuration and the catalog, and the latest local DIT commit by another actor. The Factory queue worker uses `factory-continuation` as its local DIT identity. Its own claims and receipts therefore do not start another pass. A file lease prevents overlap. The defaults allow six passes per UTC day and 30 minutes per pass. A successful pass that starts no task, because the queue is empty or its tasks are not ready, does not count toward the daily limit. Adjust these for the prepared schedule through `--daily-limit` and `--timeout`.

State defaults to `metaphor-factory/.metaphor-factory/continuation`. Use `python3 scripts/continue-local.py status --workspace "$WORKSPACE"` for the latest outcome. A successful pass publishes its queue output or idle status to `last-response.txt`. If a pass fails, check `last-run.log`. After correcting the cause, use a manual `tick` with the same configuration and catalog arguments and `--retry`. A retry counts toward the same daily limit.

## Isolated workers

Scheduled passes and queue watchers require an operator-configured worker. Set
`unattended_worker` in the Factory configuration with the absolute `runtime`
path to a trusted Docker client, the absolute `socket` path to its local engine,
supporting non-recursive bind mounts, and the immutable `image` ID (`sha256:…`) already available on that engine.
Use a local Linux VM-backed engine on macOS and rootless Docker on Linux.
Run `access-check --policy path/to/policy.json` to check the engine, image and
policy. The report separates gates, Codex and Claude. The original top-level
access lists describe gates. Add `--tracker NAME` to run the Codex checks against
a registered DIT checkout once the state directory exists. Without a tracker,
the report marks the sandbox check as pending. Neither form calls a model.

### What runs where

With a worker configured, `run execute`, `queue work`, watch and scheduled passes
all use the same arrangement.

* Every native gate runs in an offline container with a scratch home and no
  host environment variables. Its only host mount is the dedicated task checkout.
  The Git pointer is read-only. Git metadata stays with the controller.
* The trusted Codex CLI runs on the host with its own sign-in and network.
  Factory resolves `codex` on PATH once per worker run and follows symlinks.
  Version, login, sandbox, model and implementation commands use that same
  absolute path. Codex CLI 0.180.0 starts a copy of itself inside the sandbox
  to load project instructions. Both profiles grant read access to that exact
  executable. Its install directory and the rest of `~/.codex` stay private.
  Factory holds the run if it cannot resolve the executable or safely express
  its path as a literal TOML key.
* Codex commands have minimal system access and no network. Both profiles
  explicitly deny the shared `/tmp` directory. Keep Factory state and the
  Codex installation outside `/tmp`. The compatibility check uses a read-only
  temporary project under Factory state. Implementation can edit the task
  checkout, with Git and agent configuration protected. Commands such as
  `cargo` and `git status` may fail because tool directories and the user's
  Git configuration are inaccessible. Factory runs gates in the container
  and makes commits on the host.
* The trusted Claude CLI runs on the host with its own sign-in and network.
  The reviewer receives the supplied context and patch. Tools are disabled by
  default. Optional [context review](local-audit.md#review-permissions-and-evidence)
  permits Read, Grep and Glob in a filtered, read-only copy of the tested commit.

Before claiming a task, Factory runs `codex sandbox` with the same permission
settings it passes to `codex exec`. Under each profile the canonical executable
must start and report its version. Factory checks access to a temporary project
and tries to open disposable markers for reading and writing in `/tmp`, Factory
state, the registered DIT checkout, any private shared DIT checkout and the
Claude config directory. Set `CLAUDE_CONFIG_DIR` to an absolute
path or use the default `$HOME/.claude`. These directories must allow Factory
to create temporary files. The probe uses an empty Codex home and never opens
sign-in files. It tests sandboxed commands. The host CLIs, their installers,
the operator's PATH and the host credential store must be trusted.

If any check fails, Factory reports the reason before model checks or attempts.
The direct run stays registered. Queued work shows `isolation_required`.
Correct the cause and retry the same run. Each pass repeats the checks.

Keep operator files and sockets outside
the task checkout. Keep the runtime and image under operator control, and
verify that the image contains no credentials in its files or tool configuration.
The image check rejects known credential-like environment names without
logging values. The isolation relies on the host kernel and configured engine. Controller-side
Git configuration must be trusted. It must not run executables from the task
checkout through Git filters or other integrations. Factory refuses a change that
creates a Git repository inside the checkout. A Git link (submodule) in the base
must be outside the approved write paths, keep the same commit and remain an
empty directory. Factory checks the outer repository and the directory without
running Git inside the nested repository.

Provide all test tools and fixtures in the worker image or checkout. Policies
that request host variables, Orcargo or Metaphor completion are held. Direct
destructive tools covered by the policy check produce a recorded hold. An
operator must verify the exact target and perform any authorised destructive
action separately. A worker has no way to approve one. A deliberately launched
one-shot queue pass or direct `run execute` may still use the host when no
worker is configured.

### Host checks with synthetic data

Run these checks on the execution host before enabling signed-in work and
after changing the CLI, sandbox or engine. Run from a checkout outside `/tmp`.
The first test runs the installed Codex binary inside both sandbox profiles,
checks that the shared `/tmp` marker and controller files are inaccessible,
and requires no sign-in. The queue fixture
uses fake providers, synthetic sign-ins and a container command spy.

```sh
~/.local/bin/cargo-gate factory-gate-containers test --locked --offline --lib \
    codex::sandbox::tests::installed_codex_starts_and_denies_tmp_controller_tracker_and_claude -- --ignored --exact
~/.local/bin/cargo-gate factory-gate-containers build --locked --offline
python3 tests/shared_queue.py ~/.cache/cargo-gate/targets/factory-gate-containers/debug/metaphor-factory
```

To run the synthetic boundary regression on a local isolated engine, build the
fixture in `tests/fixtures/isolated-worker` with
`docker build --pull=false --network=none --iidfile /tmp/factory-fixture-image tests/fixtures/isolated-worker`.
Use a preloaded `alpine:3.22` base. Write a temporary JSON file containing
`runtime`, `socket` and the fixture image ID under `image`. Set
`FACTORY_TEST_WORKER_CONFIG` to that file and run the gate and synthetic child checks.

```sh
~/.local/bin/cargo-gate factory-gate-containers test --locked --offline --lib \
    isolation::tests::isolated_provider_child_cannot_write_controller_or_tracker -- --ignored --exact
~/.local/bin/cargo-gate factory-gate-containers test --locked --offline --lib \
    isolation::tests::recovery_removes_only_the_recorded_worker -- --ignored --exact
```

### Owner checks with real sign-in

1. Use the account and PATH that will run the schedule. Verify both host CLIs
   are signed in. Keep all credentials out of the image, checkout and logs.
2. With a disposable project and tracker, run
   `access-check --policy POLICY --tracker NAME`. Require a passed Codex probe
   and confirm that the report lists `/tmp` as blocked for Codex commands,
   offline gates and the tools allowed by the review policy.
3. Use a small approved task with explicit model versions and a native gate.
   Run it once with `run execute`, then use separate tasks for `queue work`,
   `queue work --watch` and a manual supervisor `tick` with the approved catalog.
   These checks spend real provider calls. Confirm Codex loads `AGENTS.md`
   and edits the fixture without a sandbox helper startup error. Verify each run reaches
   `awaiting_approval`, with passing container gate evidence and two completed
   attempts in `run audit`. Confirm DIT is in review and no approval was recorded.
4. Stop the watcher and inspect the audit and supervisor logs for unexpected
   access or credential disclosure before activating the schedule.
