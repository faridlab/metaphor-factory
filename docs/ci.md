# Use a GitHub Actions job as a gate

Use this gate when an approved process already makes the exact tested commit available on GitHub before review. The operator needs an existing GitHub CLI sign-in for github.com with read access to repository contents and Actions. Use a read-only account where possible. Factory runs `gh api` with GET requests and prompts disabled. It ignores token environment variables, never retrieves a token from the CLI and never forwards one to an agent. This host check is incompatible with offline container gates.

## Pin a job

Add an entry to the policy's `gates` array. Replace the example digest with the SHA-256 of the reviewed workflow file.

```json
{
  "name": "Linux build",
  "operation": {
    "kind": "ci",
    "provider": "github",
    "repository": "example/fixture",
    "event": "push",
    "workflow": ".github/workflows/build.yml",
    "workflow_sha256": "58234c4f69a6b13c0b28c90c6f3a4a79b6a055b1ddddc6c95c799fd96713e5cd",
    "job": "Linux",
    "required_conclusion": "success"
  }
}
```

Use the exact owner and repository spelling, the full workflow path, and the job's displayed name including any matrix suffix. Each attempt must contain at most one job with that name. Only `success` is accepted. Supply no credentials or environment variables in this gate.

The optional `event` selects which GitHub Actions runs can count. Factory ignores other events before choosing the newest run.

| Event | What the result covers |
| --- | --- |
| `push` (default) | A run triggered by a push of the tested commit. |
| `workflow_dispatch` | A manually dispatched workflow whose head matches the tested commit. |
| `pull_request` | The merge of the head with the base branch at the time of the run. This result cannot establish that the exact head commit passed on its own. |

Choose `pull_request` only if merge evidence is acceptable. GitHub reads the workflow from the merge. **The workflow hash covers only the file at the tested commit.** The merged workflow may differ. The receipt includes this limitation in `ci.scope`.

Review the committed workflow and the code it runs. The pin covers the file itself. Pin any external actions and reusable workflows separately in the workflow. To calculate the digest from a reviewed commit, set `REVISION` to its full ID and run the following in the repository. Check that Git succeeds before copying the lowercase digest.

```sh
git --no-replace-objects cat-file blob "$REVISION:.github/workflows/build.yml" | shasum -a 256
```

## Publication order

1. Factory prepares the candidate commit in its detached worktree. The **exact commit** must already be visible in the named repository by the time the gate checks it. A branch with identical files and a different head cannot supply evidence.
2. Factory verifies that GitHub knows the commit and checks the workflow bytes from that Git object locally. It reads the newest matching workflow run and its newest attempt. The repository, head repository, head SHA, workflow path, job name, run and attempt must agree. Factory checks the attempt again before accepting a pass.
3. Passing all mandatory gates allows independent review. A human must still approve the reviewed revision.
4. The existing `run integrate` step can publish the approved branch and pull request **after approval**. The gate never pushes or dispatches a workflow. If integration is the first time GitHub sees the commit, keep pre-review gates local and enforce CI on the resulting pull request.

## Inspect a result

Use `console show <id>` and the private `gate-<index>.json` receipt. The `ci` section records the policy target, expected event, commit, expected and observed workflow hashes, and the selected run, attempt, job URL, conclusion and job times when available. The surrounding receipt gives the local check times. Factory accepts only the canonical HTTPS job URL on github.com for that repository and those IDs. Server messages and job logs stay out of prompts and receipts.

| CI state | Meaning |
| --- | --- |
| `waiting` | The commit exists and the workflow or job is pending. If only other events have run, Factory waits until the deadline, then reports `unavailable` and names the expected event. |
| `failed` | The selected job finished without success, including cancellation. Earlier successful attempts cannot satisfy the gate. |
| `unavailable` | Check sign-in, network and repository access. For an unknown commit, arrange publication through the approved process. Missing jobs, ambiguous or incomplete responses and timeouts also stop the gate. |
| `outdated` | Check the repository, commit, workflow and job. For a changed workflow, the owner must review the change and approve a new digest in the policy. |
| `passed` | The selected job succeeded for the configured event. For `pull_request`, this is a merge result. |

The policy's `timeout_seconds` covers all requests and waits. Polling starts with a two-second pause and doubles to 30 seconds. A longer server retry delay or rate-limit reset takes precedence. Ctrl-C or `run cancel <id>` stops the local wait. Factory leaves the remote job alone. A response over 1 MiB or a list that does not fit in one page of 100 results cannot supply evidence.

Only `passed` satisfies the mandatory check. Other terminal results put the run in `gate_held` without a repair prompt. After fixing a hold, follow [recovery](recovery.md#clear-a-hold-without-continuing) to register fresh work. An interrupted run can resume with the original policy. Factory queries GitHub again even if `reuse_on_resume` is true. When finishing a saved published review, the fresh receipt is `ci-resume-<index>.json`. Changing the policy requires a new run.
