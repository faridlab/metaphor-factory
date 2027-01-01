# Factory release checks

Check the macOS and Linux Factory quality jobs on the release revision. They run format, strict Clippy, the default Rust suite, cargo-deny, three provider-free integration tests, and the shared queue and continuation fixtures.

Run the following signed-in checks separately when the owner authorizes provider usage:

- `cargo test --locked --test codex_adapter codex_can_run_a_bounded_fixture_edit -- --ignored --exact`
- `cargo test --locked --test claude_adapter claude_can_review_a_synthetic_revision_and_handoff -- --ignored --exact`
- `cargo test --locked --test workflow live_provider_workflow_reaches_human_review_on_a_synthetic_task -- --ignored --exact`

Record their results on the release ticket. Run host Rust checks through `~/.local/bin/cargo-gate`.

For offline package preparation and owner approval, see [local releases](releases.md).
