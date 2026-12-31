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
Run `access-check --policy path/to/policy.json` to check the image and policy and
see the worker's access by name.

Provider and gate commands have a scratch home and no network or host
environment variables. They see the dedicated task checkout, with its Git
pointer read-only and Git metadata held by the controller. The reviewer receives
a read-only checkout. The controller retains the Factory database, tracker,
approval records and enrollment data. Keep operator files and sockets outside
the task checkout. Keep the runtime and image under operator control, and
verify that the image contains no credentials in its files or tool configuration.
The image check rejects known credential-like environment names without
logging values. The isolation relies on the host kernel and configured engine. Controller-side
Git configuration must be trusted. It must not run executables from the task
checkout through Git filters or other integrations. Factory refuses a change that
creates a Git repository inside the checkout, and its status checks do not run Git
inside nested repositories.

Provide all test tools and fixtures in the worker image or checkout. Policies
that request host variables, Orcargo or Metaphor completion are held. Direct
destructive tools covered by the policy check produce a recorded hold. An
operator must verify the exact target and perform any authorised destructive
action separately. A worker has no way to approve one. A deliberately launched
one-shot queue pass or direct `run execute` may still use the host when no
worker is configured. With a worker configured, both use the same boundary. Real provider authentication needs a
separate design before an offline worker can run signed-in providers.

To run the synthetic boundary regression on a local isolated engine, build the
fixture in `tests/fixtures/isolated-worker` with
`docker build --pull=false --network=none --iidfile /tmp/factory-fixture-image tests/fixtures/isolated-worker`.
Use a preloaded `alpine:3.22` base. Write a temporary JSON file containing
`runtime`, `socket` and the fixture image ID under `image`. Set
`FACTORY_TEST_WORKER_CONFIG` to that file and run the ignored Rust library test
`isolation::tests::isolated_provider_child_cannot_write_controller_or_tracker`.
The fixture uses synthetic credentials and tools.
