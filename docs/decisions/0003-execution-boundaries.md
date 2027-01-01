# 0003 · Checks in containers, signed-in providers in a host sandbox

Status: accepted by the owner on 2026-12-31.

## Decision

For unattended work, project checks run in an offline container without credentials. The signed-in Codex CLI runs on the
host in its own sandbox, and the Factory proves before each start that this sandbox blocks the controller files, the
tracker, other sign-ins and the shared temporary folder. The reviewer runs without tools.

## Reason

A check runs code that the implementer has just written, so it must not reach the network or a credential. A provider
needs its sign-in, and copying a sign-in into a container would expose it to that same code.

## Consequences

- Without a working container engine or a proven sandbox, unattended work is held and not run with less protection.
- The implementer cannot use build tools that need access outside the sandbox. The checks report such problems later.

See [local continuation](../continuation.md) for setup and verification.
