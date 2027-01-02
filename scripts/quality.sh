#!/usr/bin/env bash
# Run one part of the quality gate, or all of it. The parts do not depend on
# each other, so the workflow runs them at the same time on separate machines.
#   core      format, lint, dependencies and every test target not named below
#   delivery  the slowest test target
#   system    installed tracker fixtures and the scenarios against the built program
set -euo pipefail
cd "$(dirname "$0")/.."

# Test targets that run outside `core`. A new file in tests/ always joins `core`.
apart=(integration moved)

core() {
  cargo fmt --check
  cargo clippy --locked --all-targets -- -D warnings -W clippy::pedantic
  local targets=(--lib --bins) file name
  for name in "${apart[@]}"; do
    [ -f "tests/$name.rs" ] || { echo "missing test target $name" >&2; exit 1; }
  done
  for file in tests/*.rs; do
    name=$(basename "$file" .rs)
    case " ${apart[*]} " in
      *" $name "*) ;;
      *) targets+=(--test "$name") ;;
    esac
  done
  cargo test --locked "${targets[@]}"
  cargo test --locked --doc
  cargo deny check
}

delivery() {
  cargo test --locked --test integration
}

fixture() {
  local log
  log=$(mktemp)
  cargo test --locked --test "$1" "$2" -- --ignored --exact | tee "$log"
  grep -Fx "test $2 ... ok" "$log"
  rm -f "$log"
}

system() {
  cargo test --locked --test moved
  fixture dit blocked_or_held_tasks_cannot_start_and_failed_attempts_remain_open
  fixture watch real_dit_watch_ticket
  fixture mcp draft_leaves_the_tracker_unchanged
  fixture workflow workflow_tests_gates_review_approval_retry_and_cancellation
  fixture workflow metaphor_completion_runs_after_review_and_blocks_approval_on_failure
  fixture workflow independent_weakened_check_finding_blocks_approval
  cargo build --locked
  python3 tests/shared_queue.py target/debug/metaphor-factory
  python3 tests/continuation.py
  python3 tests/benchmark.py target/debug/metaphor-factory
}

case "${1:-}" in
  core | delivery | system) "$1" ;;
  all) core; delivery; system ;;
  *) echo "usage: $0 core|delivery|system|all" >&2; exit 2 ;;
esac
