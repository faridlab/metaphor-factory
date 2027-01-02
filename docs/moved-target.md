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

For a forward move, Factory replays the approved commits in a disposable detached worktree under the state directory. The review checkout stays at the approved commit. Git uses the runner's normal committer identity. An identical patch requires the same commit count and matching `git patch-id --verbatim` values for the two complete binary diffs, with renames, external diffs and text conversion disabled. Whitespace and context lines count. A nearby edit can require fresh review even when Git resolves the rebase cleanly. Generated files and lockfiles are compared as text. Factory does not regenerate them. This covers one repository only.

Matching patches can still interact badly. Factory runs every gate, including configured migrations, browser checks and hidden scenarios, in fresh private copies. Every receipt must show a pass for the final commit and policy. Prior passes, skipped checks and baseline failures cannot excuse a failure.

## Outcomes

| Outcome | What happened | Next step |
| --- | --- | --- |
| `unchanged` | The target still equals the approved base. No checks ran again. | Use the published approval. |
| `kept` | The patch matched and all fresh checks passed. | Use the recorded final commit or review its pull request. |
| `already_merged` | The target contains the approval or the rebase left nothing to publish. | Confirm issue completion. No task branch is needed. |
| `rewritten` | The target no longer descends from the approved base. | Verify the new history and start a new run from the current target. |
| `conflict` | Git reported unmerged paths. | Resolve the listed files in a new run from the current target. |
| `changed` | The patch or commit count changed. | Start a new run from the current target for fresh review and approval. |
| `gates_failed` | A required check lacked a verified pass. | Investigate the named checks and start a new run from the current target. |

The last four outcomes hold delivery and return the issue to `todo` with a comment. If the return fails, restore tracker access and repeat the integration command. It retries the return without repeating the rebase or checks.

With merging enabled, Factory pushes the final commit to the target first, without force, then verifies the remote tip before publishing the task branch. If another writer wins the push, repeat the command. The next check starts from the original approval. For a busy repository, wait for the current integration to finish and retry.

Use `run audit ID` to inspect each decision and its approval. The delivery receipt is `integration.json`. Repeating the command reconciles the published branch or pull request. It never refreshes a published branch. The output includes `target_moved_since: true` if the tip differs from the recorded target, including after Factory's own fast-forward.
