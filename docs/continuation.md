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
