# Recheck an approved change when the target moves

For [private sign-ins](workspaces.md#choose-sign-ins), use a local path or an HTTPS URL under `https://github.com/` without user information. SSH uses the machine user's keys, agent and configuration, so a folder cannot separate it. Factory disables SSH, clears inherited credential helpers and refuses local URL rewrites for these operations. Remote GitHub operations require a private file login with `gh`. These rules also apply to shared trackers and target checks during integration.

Add `"target_moved": {}` inside the execution policy's `integration` object **before review**. This enables rechecking and leaves automatic merging off. To authorize a fast-forward of the target, use push mode and set `merge` explicitly.

```json
{
  "integration": {
    "mode": "push",
    "target": "main",
    "branch_prefix": "factory/task-",
    "remote": "origin",
    "approved_push_url": "https://github.com/example/project.git",
    "target_moved": { "merge": true }
  }
}
```

A CI gate requires a published commit, so policies with a CI gate cannot enable this option. Only push mode permits `merge: true`. Factory never merges a pull request. GitHub applies the repository's required checks.

Approve without `--complete-issue` so DIT stays in review. Run `run integrate ID --policy FILE` for each approval. The queue never starts integration. After successful push or local delivery, handle issue completion in the tracker. Pull requests still support `complete_on_merge`.

[Approval proofs](approval-presence.md#when-the-integration-target-moves) cover the reviewed commit even when delivery uses a different commit. Factory checks the proof again before delivery and tracker publication, while returning a held issue needs no proof.

## Order and comparison

One integration holds the Git common-directory lock at a time. Within a Factory store, runs for the same workspace, project and policy digest go in approval order, with run ID breaking ties. A recorded outcome ends that turn, including a hold. Integrate the earlier run first or use `run integrate ID --policy FILE --out-of-order --operator NAME` to record who skipped which earlier run.

Factory reads the approved base and tested commit from the handoff. It reads the exact target branch from the approved push URL, or from the local repository in local branch mode. If the branch is missing, restore it and repeat the command.

For a forward move, Factory replays the approved commits in a disposable detached worktree under the state directory. The review checkout stays at the approved commit. Git uses the runner's normal committer identity. An identical patch requires the same commit count and matching `git patch-id --verbatim` values for the two complete binary diffs, with renames, external diffs and text conversion disabled. Whitespace and context lines count. A nearby edit can require fresh review even when Git resolves the rebase cleanly. By default this comparison includes generated files and lock files. This covers one repository only.

Matching patches can still interact badly. Factory runs every gate, including configured migrations, browser checks and hidden scenarios, in fresh private copies. Every receipt must show a pass for the final commit and policy. Prior passes, skipped checks and baseline failures cannot excuse a failure.

## Shared files

Prefer one file per entry, generated output outside Git and timestamped migration numbers. Where files must be shared, list them under `integration.target_moved` before review.

```json
{
  "target_moved": {
    "merge": true,
    "shared": [
      {"kind":"lockfile","paths":["Cargo.lock"],"rebuild":{"name":"Rebuild Cargo.lock","operation":{"kind":"native","program":"cargo","args":["update","--workspace","--offline"]}}},
      {"kind":"generated","paths":["src/generated"],"rebuild":{"name":"Generate client","operation":{"kind":"native","program":"/opt/tools/generate","args":[]}}},
      {"kind":"export_list","paths":["src/index.ts"]},
      {"kind":"migrations","paths":["db/migrations"]}
    ]
  }
}
```

Use disjoint relative paths and regular files. Factory keeps the same number of commits. Only the last one contains the rebuilt files; earlier commits of the change carry the target's version. Factory requires the same verbatim patch outside rebuilt files. Manifests stay under that strict check. Neighbouring edits in `Cargo.toml` or `package.json` can still conflict or require fresh review. All mandatory gates run again on the final commit.

- **Migrations** compare new numbers in each directory before replay. Up and down files count as one. An equal or lower number on the approved side requires a person to choose a number in a new run. Factory cannot tell where a migration has already run and never renames it. Configure the [migration gate](migrations.md) to test the database changes.
- **Export lists** use Git's union merge only when both sides changed the file. The same lines must be added and removed, counting duplicates. Use this for independent entries where order has no meaning. Competing replacements conflict.
- **Generated files** are rebuilt whenever the approved change touches the path. Pin the generator. Reproducing the target and approval separately checks that the configured version produces the project's output. Fix a mismatch on the target first. A hand edit in the approval needs fresh review. The combined change must match the approved line additions, removals and file modes per path. Gates still need to check behaviour.
- **Lock files** start from the target when both sides changed the file. Use one rule per `Cargo.lock`, `package-lock.json`, `npm-shrinkwrap.json`, `pnpm-lock.yaml` or `composer.lock`. Factory checks the target before running the tool. The same package entries, sources, checksums, dependencies and settings must change. Only Composer's `content-hash` is ignored because it covers the whole manifest. A successful command alone proves nothing.

Use native gate commands with distinct names. They run in policy order in one private copy after export lists are ready. Each has the gate resource limits and its own `timeout_seconds`. Each may change only its own paths. Ignored files do not count. Keep tools and caches available offline. The container has no network. Restrict network access separately on a trusted local runner.

| Tool | Use | Avoid |
| --- | --- | --- |
| Cargo | `cargo update --workspace --offline` or `cargo metadata --offline --format-version 1` | `generate-lockfile` can upgrade unrelated packages. `--locked` refuses stale locks. |
| pnpm | `pnpm install --lockfile-only --ignore-scripts --offline` | Missing metadata stops the command. A newer cached version can still require review. A damaged lock can cause a full resolution. |
| Composer | `composer update --no-install --no-plugins --no-scripts {packages}` with offline repositories or a prepared cache | Unrestricted updates can upgrade unrelated packages. `--lock` alone misses new packages. Composer 2.6.5 lacks `--minimal-changes`. |

For Composer only, put `"{packages}"` in the argument array as a separate item. Factory passes sorted `name:version` arguments for added or changed packages, including indirect ones, and names for removals. With no package changes it passes `--lock`. No shell expands these arguments.

If a program fails, times out or changes another path, inspect its private log, correct the problem and repeat `run integrate`. The issue stays in review and the comparison starts again. A different lock change or generated result needs a new review.

## Outcomes

| Outcome | What happened | Next step |
| --- | --- | --- |
| `unchanged` | The target still equals the approved base. No checks ran again. | Use the published approval. |
| `kept` | The patch matched and all fresh checks passed. | Use the recorded final commit or review its pull request. |
| `already_merged` | The target contains the approval or the rebase left nothing to publish. | Confirm issue completion. No task branch is needed. |
| `rewritten` | The target no longer descends from the approved base. | Verify the new history and start a new run from the current target. |
| `conflict` | Git reported unmerged paths, export edits conflicted or migration numbers collided or went backwards. | Resolve the listed files in a new run from the current target. |
| `changed` | The patch or commit count changed. | Start a new run from the current target for fresh review and approval. |
| `gates_failed` | A required check lacked a verified pass. | Investigate the named checks and start a new run from the current target. |

The last four outcomes hold delivery and return the issue to `todo` with a comment. If the return fails, restore tracker access and repeat the integration command. It retries the return without repeating the rebase or checks.

With merging enabled, Factory pushes the final commit to the target first, without force, then verifies the remote tip before publishing the task branch. If another writer wins the push, repeat the command. The next check starts from the original approval. For a busy repository, wait for the current integration to finish and retry.

Use `run audit ID` to inspect each decision and its approval. The delivery receipt is `integration.json`. Repeating the command reconciles the published branch or pull request. It never refreshes a published branch. The output includes `target_moved_since: true` if the tip differs from the recorded target, including after Factory's own fast-forward.
