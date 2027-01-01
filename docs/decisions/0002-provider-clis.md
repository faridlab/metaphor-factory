# 0002 · Installed provider CLIs as child processes

Status: accepted by the owner on 2026-12-30.

## Decision

The Factory starts the installed Codex CLI to implement and Claude Code to review. An adapter for each tool builds the
command, translates its events and reports what the installed version supports. The provider keeps its own sign-in. The
Factory owns the run identity, evidence, cancellation and approval.

## Reason

Both tools already provide structured output, permission settings and sign-in. Using two providers keeps the review
independent from the implementation.

## Consequences

- A new tool version can change events or options, so each run checks the version and capabilities first.
- Provider text is untrusted input. It can never approve a run or change its permissions.
- The Factory cannot know a remaining quota that the tool does not report.
