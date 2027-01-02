# 0006 · Run one read-only local service per state folder

Accepted on 2027-01-02. Replaces [0004](0004-local-console.md).

## Decision

One optional local service serves the built-in pages, the app and the versioned data from the same
IPv4 loopback address. The program embeds the files. The app needs JavaScript. The existing built-in
pages continue to work without it and get no new pages. One-use links, a session cookie and host and
origin checks protect both views and the data.

The service only reads Factory state. The CLI works independently and uses the same data functions.
Actions and a tool interface for agents each need a separate decision and will use the same functions.

## Reason

A terminal can close while the owner still needs to inspect work. A kernel lease lets another
terminal find the service and releases ownership after a crash. Bundling the views and data keeps
them on the same version and avoids a separate file server.

## Consequences

The owner can run the service directly or install a generated user start file. A clean stop stays
stopped. A safety stop leaves the service available to explain the stopped queue. Anything that
starts work in the future must first check the safety stop. The temporary console still exits on it.

A later team server will need sign-in and roles. The data envelope reserves `person` for that step.
This local service has no team accounts or remote listener.
