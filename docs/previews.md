# Preview a reviewed change locally

Use a preview to look at the tested screen before deciding. The installed
`orcargo preview` accepts only an attested image of an open GitHub pull
request. Factory starts the local app directly because a reviewed run may
have neither an image nor a pull request.

Add a `preview` section to the operator's `factory.json` outside Git
repositories. Omit it to keep app previews disabled. The programs below
are examples of installed tools for a synthetic app.

```json
{
  "version": 1,
  "state_dir": "state",
  "preview": {
    "prepare": ["/usr/local/bin/demo-data", "seed", "--db", "{data}/demo.db"],
    "start": ["/usr/local/bin/demo-app", "serve", "--host", "127.0.0.1", "--port", "{port}", "--db", "{data}/demo.db", "--name", "{name}"],
    "health_path": "/health",
    "stop": ["/usr/local/bin/demo-app", "stop", "--name", "{name}", "--db", "{data}/demo.db"],
    "max_concurrent": 2,
    "lifetime_seconds": 900,
    "min_free_memory_bytes": 536870912
  }
}
```

The three limits shown are the defaults per state directory. Choose 1–16
concurrent previews, a lifetime of 1–86400 seconds and a positive memory
floor. Startup requires a successful memory reading. A running preview
stops if available memory drops below the floor or cannot be measured.

```sh
metaphor-factory preview start "$RUN"
metaphor-factory preview list
metaphor-factory console show "$RUN"
metaphor-factory preview stop "$RUN"
```

Start requires a completed, current review before approval. Refresh the run
in `console serve` to open the link. The console only displays commands
and checks the existing preview. A different worktree HEAD, a newer
attempt or a superseding run makes the preview `outdated`. Only a healthy
preview of the current tested revision gets a link. The preview supplies
no gate evidence and changes no approval criteria.

## App contract

- Use trusted local software and a reviewed tree safe to execute on this
  machine. The app runs as the operator. There is no OS sandbox, outbound
  network filter or authentication for other users on the same machine.
  Never use production configuration, credentials or real data. Keep all
  state, including the database, under `{data}`. Use synthetic fixtures.
- Each command runs in a fresh copy of the tested Git revision shared by
  that preview's commands. The provider checkout, untracked files and
  local environment are excluded. Factory checks for sensitive file names
  and links escaping the copy. It sets a system PATH, a loopback HOST,
  and HOME and TMPDIR inside the private data directory.
- Give an absolute, installed executable outside repositories followed
  by separate arguments. Arguments can name relative files in the copy
  or files under `{data}`. Factory rejects parent traversal, symlink
  components and absolute file arguments. Use separate options or
  `--option=value`. Start must use `{port}` and `{data}`. Use `{name}` for
  a unique instance name. The optional prepare and stop commands have
  60 and 5 seconds respectively.
- Bind only to `127.0.0.1` on the assigned port. Keep the listener in
  the foreground process and stay in the copy and process group. Serve
  the screen at `/` and return HTTP 2xx at the health path within 15
  seconds. Factory inspects the socket owner and address on Linux
  through procfs and on macOS through lsof. It kills an unsafe listener
  on detection. This check happens after bind, so configure the server
  to bind safely from the outset.

## Cleanup

Approval, rejection, cancellation, expiry, low memory and explicit stop
end the preview. Factory stops the group and removes the copy and data.
Failed startup reports a bounded redacted diagnostic. If the supervisor
crashes, `preview list`, the next start, `preview stop` and run recovery
can reclaim abandoned groups. Recovery verifies the saved PID, process
group, start time and working directory before signalling. It never
replays a command from a saved record. If ownership cannot be verified,
inspect the processes before retrying cleanup.
