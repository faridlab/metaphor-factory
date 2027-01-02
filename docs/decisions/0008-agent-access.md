# 0008 · Give agents scoped access over standard input and output

Proposed on 2027-01-02. Waiting for the owner's acceptance.

## Decision

Expose five questions and one queue draft operation through a local MCP process.
The owner selects projects at startup and admits work by reviewing and importing
an individual catalog. No tool can decide on the owner's behalf.

## Reason

Agents can use the same records as the console without parsing terminal output
or needing a network service. Reusing the intake catalog keeps the tracker
identity, checksums and scope tied to the owner's review.

## Consequences

Treat replies as untrusted data and omit commands. Bound reply size and count
repeated reads in protected history. Record each draft before publishing its file.
Worker isolation and client configuration remain essential. This interface cannot
restrict a shell with the owner's rights. See [agent access](../agent-access.md).
