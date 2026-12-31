# Three-laptop Factory pilot

Use the same tested Factory build, a dedicated private DIT Git remote and disposable project checkouts on all three laptops. Each operator needs permission to fetch and push the DIT branch and access to their assigned repositories. Keep provider credentials local. Give each runner its own Factory state directory.

1. Initialize the pilot workspace once, then create three synthetic DIT issues. Use one for claim contention, one for independent progress and one for takeover. Clone and register that DIT workspace on each laptop. Use its local registered name for `run register --tracker`.
2. Set each runner's `shared_dit.remote` and `shared_dit.branch` to the same private repository and branch. Keep project, policy, task path and environment settings local to each runner. Record the Factory build revision before executing.
3. Enqueue the contention issue on two laptops. Run `queue work --jobs 2` on both. On the third laptop, enqueue and run the independent issue. Verify only one runner has provider attempts for the contested issue, and the independent issue can reach review while the first waits for approval.
4. For takeover, interrupt the runner after its claim appears on the shared branch. Confirm its processes stopped so renewal stops, then wait for the DIT lease to become stale. Enqueue the same issue on a second runner and confirm it can publish review under a fresh claim. The synthetic regression exercises the additional case where the old runner resumes and tries to publish after takeover.
5. On the runner holding the tested worktree, inspect `queue decisions`, verify the revision and gates, then run `run approve --revision "$REVISION" --operator "$OPERATOR" --complete-issue "$RUN"`. Run the same approval again and confirm DIT has one approval receipt. Record issue IDs, worker outcomes, approved revision and durations in the pilot DIT issue.

Keep the shared branch as the source of truth for coordination. On an operator's laptop, `queue work --watch --jobs 2` polls for newly enqueued runs and retries temporary holds. Ctrl-C stops the worker. Run a fresh queue pass after a transient outage. Factory republishes an already completed review from its stored revision while its claim is current. It resumes any pending Metaphor completion check before approval. A push whose outcome cannot be confirmed leaves the reservation held for inspection. Check the shared claim before recovery. Factory stores the reviewed revision in DIT and keeps the worktree and provider artifacts on the assigned laptop.

## Run the synthetic regression

Use an installed DIT CLI, Git and Python 3.

```sh
cargo build --locked --target-dir target
python3 tests/shared_queue.py target/debug/metaphor-factory
```

The script creates a disposable Git remote and three independent runner state directories. It checks fetch outages before dispatch and after review, concurrent claims, independent review, one approval receipt, takeover, stale publication rejection, and local concurrency limits. It also verifies that a busy repository keeps work queued and that a free slot accepts the next independent run. Model responses are deterministic fixtures.

Set `FACTORY_TEST_METAPHOR` to an absolute path to a Metaphor binary to exercise the real completion gate. Shared runs using `metaphor_done` require a Metaphor build that reads issue status from the explicit `--dit` checkout.
