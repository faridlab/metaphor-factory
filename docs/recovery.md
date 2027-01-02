# Recover a local Factory run

DIT #29 · Recovery of the local runner and a disposable environment

## Preserve the existing run

Record the run ID, DIT tracker, issue number, claim, base revision, policy and worktree. Keep the worktree and evidence so the operator can inspect the interrupted attempt. If the earlier runner is still available, use its cancellation control and wait for the recorded outcome. After an abrupt exit, confirm that the runner and its host provider and gate processes have stopped. Recovery cannot stop host provider or gate processes. For a [local app preview](previews.md), use `preview stop <id>` to reclaim an abandoned group and its private copy. Run recovery also checks for that preview and verifies process identity before stopping it.

## Continue the same run

For a runner crash or host restart, try the original run ID first. Keep the same state directory, configuration, task, policy, environment and repository. Factory reads the saved direct command or queue entry.

```sh
metaphor-factory --config "$CONFIG" run resume "$RUN"
metaphor-factory --config "$CONFIG" run audit "$RUN"
```

Factory checks the workflow lease, runner PID, start time and process group, and recorded child groups. A live process blocks the restart. If identity is uncertain, inspect the host and workers before adding `--confirmed-stopped` to `run resume`. This flag cannot override a live process, a safety stop, a cancellation, a lost claim or changed inputs. Restore any changed inputs before retrying. The queue can retry interrupted review publication only when it can establish that the old processes stopped.

Factory checks the original detached worktree and revision. For a [sliced plan](planning.md), the slice position and the original plan (automatic or approved) must still match the checkpoint. The runner restores the same slice and its checks. With `change_size` enabled, it measures the restored revision again against the original base. An interrupted provider attempt stays in the audit as recovered. Factory moves its checkout, including uncommitted edits, into a `run-<id>-held-*` directory and starts a new attempt at the saved commit. It never continues a provider session. Outside a provider call, uncommitted edits block resumption.

A checkpoint keeps the full [workspace rules](workspaces.md#set-workspace-rules) from the start, including private guidance. A checkpoint without that field keeps no rules. Changes to the current file can produce a warning but cannot replace the saved version. A damaged saved digest stops the restart. Restore intact evidence from backup or register a new run. Correct any unknown workspace names in the settings before using `run resume`. Reports have no checkpoints and restart with current inputs.

During verification, a native gate runs again by default. Add `"reuse_on_resume": true` to a gate only if its passing result remains valid across restarts. Factory checks the receipt, revision, policy digest, environment, worker image and slot before reuse. Orcargo, migration, browser and hidden checks always run again during verification. [GitHub Actions gates](ci.md) query the server again during verification and before finishing a saved review, even if receipt reuse is enabled. Repeating verification discards any unpublished review. After publication, Factory can finish the completion check or use its existing receipt for the reviewed revision.

A run in `needs_input` waits across restarts. Use [`run questions` and `run answer`](questions.md) and repeat the original dispatch. Factory preserves the held worktree and restores the scoped edits for a fresh implementation session.

## After a provider limit

Use [`run raise-limit` or `run release-limit`](local-audit.md#provider-limits), then repeat the same `run execute` command or let the queue work. An automatic queue release follows the same rules. Factory takes a new claim, keeps a matching implementation or proof and continues any pending repair. It reuses gates as described above. Factory can reuse finished review passes if the commit, prompt, policy and provider are unchanged. A provider CLI update alone does not invalidate a pass. The final synthesis always runs again. The prompt comparison ignores the optional health note, which may arrive at a different time after a restart. Earlier calls and repair charges still count.

Factory reopens a clean checkout. It archives dirty work or an unfinished correction and continues from the saved commit. Missing work or changed inputs can require a fresh start. The queue holds changed requests. If the source moved or the workflow, route or templates changed, restore them and retry. Factory keeps the saved work while the start is refused.

The stop text in `run show` lists a raise for each global limit blocking the retry. It explains when to release the hold and when the owner needs to adjust a provider's own limit first. Enter the commands in your own terminal and confirm the run ID each time. Apply every named raise before restarting.

## Clear a hold without continuing

Use `run recover` if you want to close the interruption or the run predates checkpoints. This clears the hold and leaves the run in its history. It cannot be resumed afterward.

If a scope repair was interrupted, Factory archives the unfinished worktree and restarts the step from its saved parent. The repair still counts against the gate budget. The same implementer cannot repeat a previously named outside edit. A substitute starts with a fresh list. Previously answered questions retain their saved edits.

A checkpoint made with the version 2 built-in prompts can still publish saved review evidence or recheck a moved target with matching policy and template overrides. To start another provider call, finish with the original Factory version or register a new run. Only use `--supersedes` for the current `changes_required` run on the same tracker and issue.

For [local run slots](run-slots.md), inspect `run audit <id>` for `slot` and `held_resources`. A slot with `recovery_required` stays reserved until cleanup succeeds. After confirming all earlier processes have stopped, use `run recover <id> --confirmed-stopped`. This releases the stopped gate's permits and retries pending removal before clearing the hold. Keep the original policy at its original path. Factory checks its digest before launching the removal command. Restore the policy or repair the external cleanup program if necessary, then retry. If a folder has been replaced or linked elsewhere, inspect its ownership before restoring the original directory. Retention leaves the run alone while resources remain recorded.

For isolated runs, keep `artifacts/run-<id>.worker.json` in the state directory. Before clearing the hold, `run recover` uses the configured engine on the original socket to remove only containers with the label in that file. Each cleanup command has a four-second timeout. If cleanup fails, restore engine access and retry recovery. Factory deletes the file after successful cleanup. For older runs without a recorded label, check for leftover containers manually before reusing the checkout.

Recovery also accounts for an interrupted check or review phase. An active Factory workflow holds a local run lease. Recovery returns an error while the lease is held.

If `queue list` or `run recover` shows `pending_failure: true`, the shared run stopped before recording a review. Restore access to DIT and run `queue work`. Factory uses the original claim to publish the failure and return the issue to `todo`. It never calls a provider for this retry. If the claim has changed hands, the queue reports `dit_claim_lost` and stops retrying.

A cancelled completion check keeps its evidence. To try the task again, inspect the issue and register a new run.

If `run audit` shows pending DIT publication, repeat `run approve` with the original revision and operator. The receipt lets Factory recognize an existing DIT comment. For pull requests, omit `--complete-issue` and retry `run integrate` after publication succeeds. For other modes, repeat the original `--complete-issue` flag.

If `integration-required.json` is unreadable or mismatched, restore the original marker before retrying approval. New reviews also record the pull request requirement in SQLite, so approval can proceed if the file is missing. Include the marker when restoring older runs that recorded the requirement only in this file.

```sh
metaphor-factory --config "$CONFIG" run show "$RUN"
metaphor-factory --config "$CONFIG" run attempts "$RUN"
metaphor-factory --config "$CONFIG" run recover "$RUN" --confirmed-stopped
metaphor-factory --config "$CONFIG" run attempts "$RUN"
dit -W "$TRACKER" issue show "#$ISSUE"
```

After closing an interruption with `run recover` on a task with no completed approval, check the worktree and claim before requeuing it. Release your own claim or coordinate with its owner. Return the issue to `todo`, check `dit ready`, and register a new run for the same tracker and issue. The new run gets fresh worktree and artifact paths. Use the archived history to explain the earlier interruption.

Declining an approval leaves the run awaiting approval without a stop reason. Approve again at the terminal when ready.

## Validate configuration and the database

Keep a copy of the valid version 1 configuration at its original relative location or adjust its relative paths for the copy. Run `check-config` before resuming. An unsupported configuration version is rejected. The drill restored the known-good version 1 file. Only version 1 is currently supported.

A provider check reserves its daily allowance and moves its deadline before starting. If the worker dies, the next claim with the account lease marks the unfinished check interrupted. It still counts. If a check passed before the worker died, the next queue pass retries release without repeating the check.

Use SQLite's backup facility on the original database and validate the copy in a separate state directory. Prefer the runner's normal write entry points for schema migration. The first write upgrades older databases to schema 59, preserving approval proofs, provider switches, stop reasons and protected history. Schema 59 adds `space_connections.contracts`, `contract_checks` and `contract_warnings` for [contract warnings](workspaces.md#contract-warnings). Existing connections start with no contracts. Reading an older database shows no warnings and leaves it unchanged.

Schema 58 adds the nullable folder or machine reference `spaces.sign_in` and the sharing flag `space_connections.share_sign_in`. A read of schema 57 leaves it unchanged and treats all sign-ins as unset. The first write preserves existing connections and starts with sharing off. Restore private folders separately at their exact canonical paths or sign in again. Schema 57 adds the [workspace registry](workspaces.md) in `client_workspaces`, `spaces` and `space_connections`. The upgrade from 55 to 56 preserves team messages and change sets. Schema 56 adds [hotfixes](hotfix.md) in `hotfixes`, `hotfix_grants`, `hotfix_events` and the `hotfix_runs` view. Schema 55 adds append-only [team messages](teamwork.md) in `team_messages`. Earlier databases show an empty conversation until upgraded. Schema 54 adds `change_sets`, `change_set_parts`, `change_set_checks`, `change_set_approvals` and `change_set_steps` for [change sets](change-sets.md). Keep the check logs with the database. A started delivery needs a fresh target observation and an interrupted check needs a new pass. Schema 53 adds [service recovery](service-recovery.md) in `recovery_rules`, `recovery_waits`, `recoveries` and `recovery_events`. Back up the deployment snapshots too. Schema 52 adds `finding_outcomes` for private review evidence and [finding totals](local-audit.md#settling-small-findings). Earlier reviews with findings show no totals. Clean ones show zero. Schema 51 adds `provider_waits`, `provider_wait_checks` and `limit_waits` for [provider waits](local-audit.md#waiting-for-a-provider). Older databases start with these tables empty. Schema 50 adds `initial_steps` and `event_results` for [run progress](local-audit.md#progress-and-usage). Existing event IDs stay valid. Schema 49 adds [service monitoring](watching.md) in `watcher`, `watch_targets`, `incidents`, `watch_evidence` and `watch_gaps`. Protect the private excerpts in backups. Schema 48 adds `history_entries`, `history_details` and `history_refusals` for [protected history](protected-history.md). Schema 47 stores the current stop code, safe sentence and timestamp in `run_stops`. Read-only access to older databases uses recorded limit holds or unresolved findings when possible. Otherwise the reason is unavailable. Schema 46 records [provider changes](provider-fallback.md) and their attempt links in `provider_switches`. Schema 45 adds `approval_proofs` for [operator presence](approval-presence.md). Older approvals remain unsigned. Schema 44 records target comparisons, review coverage, merge and tracker return times in `integration_rechecks`. Repeat [the integration command](moved-target.md) to resume a pending delivery or return. Schema 43 adds private records and sharing permissions in `solutions` and attempt receipts in `solution_uses`. Schema 41 adds sanitized fault groups in `fault_groups`, replay protection in `fault_receipts` and completed fixes in `fault_fixes`. Schema 40 adds selection, reuse and failure comparisons in `gate_decisions`. Schema 39 links rewrite slices and removal approvals to their lists in `rewrite_runs`. Schema 38 adds local reports, owner decisions, re-check receipts and follow-up issue references in `local_reports`. Schema 28 adds run checkpoints and schema 29 adds size reports, planning targets and linked slices. Schema 30 adds health measurements and schema 32 adds the notification outbox and open operation failures. Schema 34 adds implementation questions and owner answers. Schema 35 adds change explanations and schema 36 adds instruction reports and decisions. Versions 15 through 19 add provider limits, run slots, repeated findings, dependency holds and provider profiles, in that order. Verify the run's DIT reference and the database before and after migration.

```sh
sqlite3 "$COPY" 'PRAGMA user_version; PRAGMA integrity_check; PRAGMA foreign_key_check;'
metaphor-factory --config "$COPY_CONFIG" run show "$RUN"
```

Expect `ok` from the integrity check and no rows from the foreign-key check. Compare the task pointer with `dit issue show`. Test migration and restoration on a copy before using a new runner version on active history.

## Recheck a disposable Compose environment

Use the exact approved target and existing project volumes. Run read-only `orcargo check`, start the disposable project with its own Compose file, and run `orcargo status`. Verify the service and expected application data using a scoped test such as the Reelay Morse guest scenario. A fresh Morse checkout needs the approved loopback server, host permission, and synthetic store binding in its ignored `.dit/morse.local.yaml`. Record the environment, service outcomes, tested revisions and proof. Stop the disposable projects after the drill while retaining their volumes for reproducibility.

## Drill evidence

The local drill restored a known-good configuration after a deliberate version rejection. A legacy database copy migrated from schema 1 to schema 3 and both copies passed SQLite integrity and foreign-key checks. A synthetic interrupted attempt retained its event and acquired a recovery timestamp. The former and replacement runs link to the same DIT issue, which was returned to the ready queue. The supervisor test separately verifies that a stale running attempt holds retries for its run before operator recovery. Independent queued runs retain their own attempt leases.

The Compose drill restarted the two disposable projects from their retained volumes. Orcargo reported the required services and addresses healthy. Morse returned HTTP 201 for the expected synthetic store and recorded proof at `8899407` in the isolated tracker.

The DIT #29 checkpoint identifies the isolated local and Compose receipts.


A `queue work` process reserves its dispatch before claiming the DIT issue. A queued run with `dispatched: true` and status `registered` may have stopped during that reservation. After confirming that the worker stopped, inspect the DIT issue's status and claim before using `run recover --confirmed-stopped`. Register a fresh run if the task should be retried. Queued entries that never reached dispatch stay eligible for the next pass, and revisions waiting for approval retain their review evidence.
