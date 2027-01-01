# Check a local test app

Keep the version 1 policy outside the repository. Add a [run slot](run-slots.md)
and a top-level `browser` section alongside the existing mandatory gates.
Use a trusted local runner with Chrome or Chromium installed. The browser
executable and the first argument of `start` must be absolute paths outside
the repository.

```json
{
  "version": 1,
  "write_paths": ["web", "src"],
  "timeout_seconds": 60,
  "attempts": 1,
  "slot": {"first_port": 24000, "ports_per_slot": 1, "count": 4},
  "gates": [
    {"name": "unit", "operation": {"kind": "native", "program": "./scripts/test", "args": []}}
  ],
  "browser": {
    "paths": ["web", "src/views"],
    "executable": "/usr/bin/chromium",
    "start": ["/usr/bin/python3", "-I", "scripts/sample_app.py", "{port}"],
    "address": "http://127.0.0.1:{port}",
    "ready_path": "/ready",
    "ready_timeout_seconds": 10,
    "widths": [390, 1440],
    "pages": [
      {"steps": [
        {"open": "/settings"},
        {"type": {"role": "textbox", "name": "Alias", "value": "sample"}},
        {"click": {"role": "button", "name": "Save"}},
        {"wait_text": "Saved"},
        {"expect_text": "sample"},
        {"expect_no_text": "Error"}
      ]}
    ],
    "allow": [{"path": "/optional-icon.png", "status": 404}],
    "compare_base": false
  }
}
```

Factory compares changed paths with the configured files and directories.
A miss writes `browser-skipped.json` with the reason. It provides no passing
evidence. A match starts the app in the tested worktree, passing the slot's
first port through `{port}` and `FACTORY_PORT_START`. Omit `start` if a slot
hook already provides the test service. Readiness requires a local HTTP 2xx
response within 1 to 60 seconds. The policy timeout covers the whole gate.

Use one to five pages with one initial `open` and up to nine further steps
each. Prefer an exact accessible role and name. A CSS selector such as
`{"click":{"css":"#save"}}` also works. Text checks use visible substrings.
`wait_text` polls for up to three seconds. The two widths shown are the
defaults. Supply up to four distinct widths between 240 and 2560 CSS pixels.
Paths start with one slash and omit queries and fragments. Allow rules match
the exact request path and HTTP status. Omitting the status permits only a
transport failure at that path. An exception cannot authorize another origin.

## Isolation and data

Use a disposable app with only synthetic accounts, records and typed values.
Bind it to loopback. Never point the app at production services. Factory
cannot tell whether the pixels contain customer data. It discards the
private profile when the walk ends, including after failure or cancellation.

Only one HTTP origin is enabled. Choose `127.0.0.1`, `[::1]`, `localhost` or
an exact lowercase alias such as `app.test` listed in
`"test_hosts": ["app.test"]`. Test aliases are pinned to IPv4 loopback
without consulting DNS. Chrome routes other origins through an unresolvable
proxy and blocks other host lookups. DevTools checks requests, redirects,
windows and worker targets. Unexpected windows, shared workers, service
workers and WebSockets fail the walk. Logs omit request queries and fragments.

Chrome flags and DevTools cannot enforce host network isolation. The app
process, browser internals and non-HTTP transports can operate outside those
checks. Use a host with outbound connections disabled for untrusted content.

## Evidence

The console shows the path to the private `browser.html` gallery. The gate
receipt records each PNG filename, width, page and SHA-256 digest. The usual
retention rules apply. Repair rounds receive redacted failure text as
untrusted input. Pictures stay in the run artifacts.

Set `compare_base` to true with a start command to run the same walks on a
temporary copy of the approved base first. The command must be able to start
from tracked files alone. Chrome decodes each pair and counts pixels that
differ in any channel. The ratio is for review. The receipt reports how many
pairs could be compared. Base application faults are counted separately.
A blocked address or failed browser setup holds the gate.
