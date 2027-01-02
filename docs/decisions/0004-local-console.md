# 0004 · Serve the operator console from the Factory binary

Replaced by [0006](0006-local-service.md) on 2027-01-02.

## Decision

The foreground `console serve` command renders HTML in Rust and embeds a small style sheet. Every view works with
JavaScript disabled. Refresh is a normal link.

## Reason

Operators install one version of the CLI and its views. The console works offline without a second runtime or a
separate asset build. It can use the same read-only queries and text filters as the terminal.

## Consequences

The server listens only on IPv4 loopback. It exchanges a one-use URL for a session cookie and checks the host and
request origin. The command exits on Ctrl-C or a Factory safety stop. Each page reads recorded state. The server
does not probe providers, serve artifact files or contact DIT or Orcargo. Operators copy commands into a terminal
for those tasks and keep using the existing approval checks.
