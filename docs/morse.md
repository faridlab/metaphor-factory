# Business flows and public API changes

Use a `morse` gate only with trusted local code and an isolated service with synthetic data. The service, its dependencies and the DIT installation must be safe for test writes. A loopback address does not prevent an app from forwarding requests or writing to a remote database.

## Workflow policy

The policy selects test environments and scenarios by name. A gate runs all its selected scenarios serially. A failed or unavailable result holds the workflow. Morse gates cannot use container workers, baseline checks, extra environment variables or cached passes.

```json
{
  "version": 1,
  "write_paths": ["src", "api"],
  "timeout_seconds": 30,
  "attempts": 1,
  "gates": [
    {
      "name": "catalog",
      "operation": {
        "kind": "morse",
        "environment": "test",
        "scenarios": ["read-item"]
      }
    }
  ]
}
```

To link a business rule, add a `rules` array to the operation. Each entry has a short `name`, a selected `scenario` and the `criterion` ID. For example, use `{"name":"visible-title","scenario":"read-item","criterion":"ac-…" }` with the full ID from DIT. Set `review.require_criteria` to true and include the gate name in `review.criterion_gates` for that ID. A reviewer can cite the gate with `{"kind":"gate","gate":"catalog"}`. Every mapped scenario must pass for the criterion to be proven.

## Operator file

Set `FACTORY_MORSE_CONFIG` to the absolute path of a JSON file outside Git. Keep the file and executables under operator control. Factory requires regular files without symlinks or hard links. Pin `dit_version` to `0.23.0`. Factory runs `dit --version` in a temporary home before starting the gate. A mismatch makes the evidence unavailable.

```json
{
  "dit": "/opt/tools/dit",
  "dit_version": "0.23.0",
  "environments": {
    "test": {
      "address": "127.0.0.1:8080",
      "version_path": "/version",
      "spec_id": "catalog",
      "vars": {"item": "book-1"},
      "specification": "api/openapi.json",
      "scenarios": {
        "read-item": {
          "file": "docs/flows/read.md",
          "operations": ["GET /items/{id}"]
        }
      }
    }
  }
}
```

- Give each test destination its own entry. Factory accepts only numeric loopback sockets and rejects production names. The HTTP version path must return status 200 and the full tested Git commit as plain text. Factory connects directly before each scenario without following redirects.
- To start an app from the tested checkout, use `"address":"127.0.0.1:{port}"` and a `start` argument array such as `["/opt/tools/start-test","{port}"]`. Configure a [slot](browser.md) in the workflow policy. The app receives the slot port as `FACTORY_PORT_START` and must expose the same version check. Factory stops the process group after the gate.
- Use a Markdown file below `docs/` containing a `dit-morse` fence. DIT finds no scenario elsewhere, so Factory refuses other locations. Write field assertions under `expect.jsonpath`. DIT 0.23.0 ignores unknown keys under `expect`, so a misspelled assertion passes without checking anything. Review each new scenario and see it fail once. The scenario name and specification ID must match the configured names. Both the scenario and the OpenAPI document must be regular files of at most 1 MiB each in the tested commit.
- Optional `vars` supply plain test strings inside the environment. Use printable ASCII values of at most 512 bytes. Factory rejects values flagged by the secret scanner.

## What Factory runs

For each scenario, Factory creates a private workspace and a temporary `HOME`. It copies the exact Git blobs from the tested revision and writes `.dit/config.yaml` with schema version 1, root layout, local numbering and a single registration for `spec_id` and `specification`. It commits those three files with a fixed identity, hooks disabled and signing off. The service version check still uses the original tested revision.

Factory then writes `.dit/morse.local.yaml` outside that commit. Only the selected loopback address and port are allowed. For the example above the generated file is

```yaml
envs:
  test:
    server: "http://127.0.0.1:8080"
    vars:
      item: "book-1"
allow_hosts:
  - "127.0.0.1:8080"
```

Factory calls `dit morse run NAME --env ENVIRONMENT`. Both verdicts require empty stderr and recognized step records for the approved origin. Only lines starting at column zero count as steps. Indented response bodies and captured values cannot supply a verdict.

- **Passed** requires exit 0, a final `N step(s), all green` line with N at least one, at least N successful steps and no failed step.
- **Failed** requires exit 1 and a `FAIL` step with a numeric HTTP status.
- **Unavailable** covers transport errors (`---`), refusals, unknown scenarios, unexpected output, truncation and timeouts. Each stream has a 1 MiB limit. One deadline covers the whole gate. Factory keeps both output streams out of the log.

## Evidence

The gate receipt includes the test environment, revision, operator file digest, specification digest, scenario names and digests, affected operations and results. Factory rechecks the inputs before review. A changed scenario produces a review finding. Changing the operator file invalidates the binding on resume.

Factory compares the base and tested OpenAPI 3 JSON documents. It treats every operation under `paths` as public, includes shared parameters and reachable local schema references, and records added, removed and changed methods and paths. An added or changed operation missing from the selected scenarios produces a major finding. Use inline path items and local JSON Pointer references. YAML specifications and external references are unsupported. Servers must be relative to the service or use its exact origin.

## Required chaos checks

A top-level policy entry such as `"chaos":[{"paths":["storage/**","db/*.sql"],"gate":"recovery"}]` requires an existing gate named `recovery` whenever a matching file changes. A single `*` matches within a path component and `**` matches zero or more whole components. Patterns are relative to the repository root. Factory forces a fresh check during affected selection and holds if the gate is missing or skipped. The operator supplies the check.
