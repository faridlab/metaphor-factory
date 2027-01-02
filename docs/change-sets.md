# Coordinate a change across repositories

Use a change set when one change needs two to eight repositories and you need
to test the proposed revisions together before merging any of them. Each
repository still has its own tracker issue, run, policy, gates, review and
approval. The parent issue is a label. Factory never updates it.

**Integration is not atomic.** For a time one repository can have the change
while another does not. Nothing rolls back automatically. The checks cover the
listed commits only. They cannot cover commits merged by other people later.

Each consumer's ordinary gates still use its committed pins. Until the
producer is released, the consumer's main branch uses the old version.
Do not merge a consumer that only works with the new version. Change the
producer in a compatible way, or wait for its release and a pin update.
Releases, tags and version pins remain separate owner decisions.

## Define the set

Keep this JSON operator file outside Git, at most 256 KiB. Use a regular file
without links. Policy paths are relative to this file. Each policy needs an
`integration` section. Use the same policies for the ordinary runs.

```json
{
  "version": 1,
  "name": "rename-field",
  "workspace": "example",
  "environment": "local",
  "issue": "example#12",
  "parts": [
    {"project": "library", "policy": "library-policy.json"},
    {
      "project": "service",
      "policy": "service-policy.json",
      "depends_on": ["library"],
      "checks": [{
        "name": "service with library",
        "command": ["/opt/tools/test-with", "{producer:library}"],
        "proof": ["/opt/tools/resolved", "{producer:library}"],
        "seconds": 600
      }]
    }
  ]
}
```

Use a new name for each definition. A project must be a separate Git checkout.
A synced copy under `modules/` cannot be a part. Avoid linked worktrees of
one repository and clones with a shared push address.

In a Metaphor workspace Factory reads `metaphor graph --json` at definition
time. An edge from service to library means service depends on library.
Factory follows paths through projects outside the set. If service depends
on an adapter that depends on library and the adapter is absent, library is
still a direct producer for this check. The definition can add edges between
parts. **Declare missing dependencies explicitly.** An absent graph edge
proves nothing. For a Git workspace supply all dependencies in the file.
Factory rejects cycles involving a member and unrelated members. It takes
the first ready part in file order at each step.

## Write a check that demonstrates resolution

Each consumer needs a check. Give each check two argument arrays. Both must
mention every direct producer by its exact placeholder. Indirect producers
are available too. Pick an executable absolute path owned by the operator
or root outside Git, or an executable `./script` from the consumer's tested
commit. Factory invokes the program directly. Shell commands are refused.

Factory creates fresh private copies of the consumer and all its producers
under the state directory. It runs both programs in the same consumer copy,
with one time budget. The cleared environment includes a system PATH, fresh
HOME, TMPDIR and CARGO_TARGET_DIR, Cargo and npm offline flags, and
`CHANGE_SET_PRODUCERS`, a JSON map of project names to canonical copy paths.
Use trusted programs with access to any required offline toolchain or cache.

**These checks run on the host.** The private copies are disposable, without
a sandbox. A program can still access the host or network. A policy that
requires container gates prevents the check.

For example, a Cargo wrapper can pass the equivalent of these arguments,
substituting the path received as its first argument for `/copy` in both calls.

```sh
cargo test --offline --config 'patch."https://example.com/library".library.path="/copy"'
cargo metadata --offline --format-version 1 --config 'patch."https://example.com/library".library.path="/copy"'
```

The first command can rewrite the copy's `Cargo.lock`. Using `--locked` can
prevent this. If the address or version does not match, Cargo can warn,
use the old pin and still exit successfully. For the proof, print the resolved
manifest paths from the metadata. Check the actual dependency resolution.
Simply echoing the arguments defeats the check. Factory requires a zero exit
and each direct producer path in proof stdout, ending at a path component
boundary. A path such as `/copy-old` cannot prove use of `/copy`.

Both streams are bounded to 1 MiB each per program. See
`change-set-check-ID.log` under the state directory for the redacted output.
The evidence lists tracked changes to the consumer, including lock files.
Changing a producer's tracked files or moving any copy's HEAD fails the
check. Factory discards the copies and leaves checkouts and synced modules
alone.

## Test and approve

Run the following commands with `metaphor-factory`. Start the ordinary runs
separately. You can attach them as soon as they have a recorded target.

```sh
metaphor-factory changeset define change.json
metaphor-factory changeset attach rename-field library --run 1
metaphor-factory changeset attach rename-field service --run 2
metaphor-factory changeset test rename-field
metaphor-factory changeset show rename-field --digest
metaphor-factory run approve 1 --revision "$LIBRARY" --operator "$USER"
metaphor-factory run approve 2 --revision "$SERVICE" --operator "$USER"
metaphor-factory changeset approve rename-field --digest "$DIGEST" --operator "$USER"
metaphor-factory changeset integrate rename-field
```

Both reviews must be current before testing. Inspect the order, revisions,
run approvals, proof states and changed files in `show`. Follow each policy's
normal tracker approval rules. Use the full tested revisions for the two run
approvals and the set's SHA-256 digest for the last approval. The optional
`--digest` also prints the exact compact JSON input for independent checking.
Target tips never enter this digest.

Set approval always requires an interactive operator terminal. Compare the
printed projects and revisions. Type the full digest or, with
[Touch ID](approval-presence.md), confirm one signature for the set.
Factory checks the evidence again after confirmation and before each delivery.

Repeat `test` to retry failed or interrupted checks. Matching passes are
reused. Use `--again` to repeat all checks. A new check result, run, attempt,
revision or changed policy invalidates the old set approval. Restore a
changed definition file or close the set and define a new one. After a new
run, attach it in place of the old run, repeat testing, approve the run and
approve the new digest. A merged part cannot be replaced.

## Resume delivery

Only push mode with `target_moved.merge` enabled advances the target. Local
branch, branch-only push and pull request delivery wait for a person to merge.
Factory stops at the first unmerged part. Use `changeset list` for an overview
and `changeset show rename-field` for fresh observations after delivery starts.

| State | What to do |
| --- | --- |
| `merged` | The target contains the approved commit or a first-parent commit since the base has the exact approved tree. Check the recorded target commit. If tracker publication failed, repair access and repeat integration. |
| `waiting_for_merge` | The branch or pull request is published. Merge it manually, then repeat integration. The matching pull request can complete the tracker issue under `complete_on_merge`. |
| `not merged` | Fix a rejected push and retry. If the target moved before publication, start a fresh run for that project at the current target, attach it, test and approve again. Factory never rebases a set member. |
| `unknown` | Before delivery the target has not been checked. After a failed read inspect the last recorded state, restore access to the branch and repeat the command. |

After a crash, repeat `changeset integrate rename-field`. Factory observes
the target before deciding whether to deliver. A squash or rebase with a
different tree and no approved commit cannot be recognized. Inspect the
history before proceeding. Exit 0 means all parts merged, 3 means waiting
for a merge and 1 means failure. A merged part can still have a tracker
error. Address it before continuing.

When all parts are merged, close the set. An open set keeps its worktrees through cleanup and blocks individual
`run integrate` commands. End it permanently with
`changeset close rename-field --operator "$USER"`. This frees the runs
without changing Git. Review the printed states before taking further
action. Closing never undoes a merge.
