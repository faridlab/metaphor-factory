# Review dependencies before gates

Omit `dependency_review` to keep the existing workflow. Add this top-level field to the operator's policy to check changes after each implementation or repair commit. Slot preparation runs before implementation. Baseline gates run only on the approved base. Factory checks each proposed revision before any local or container gate runs on it. A dependency hold releases the slot and shared gate resources. The check cannot prevent a provider from running its own commands during implementation. Keep installation out of that task.

```json
{
  "dependency_review": {
    "allow": [
      {"ecosystem":"npm", "name":"example", "version":"^2.1.0"},
      {"ecosystem":"npm", "name":"example", "version":"2.1.3"}
    ]
  }
}
```

Use `"dependency_review": {}` for an empty allow list. Ecosystems are `cargo`, `npm` (including pnpm), and `composer`. Each entry matches the exact name and the exact text of a manifest requirement or locked version. The two entries above cover a requirement and one resolution. A different resolution or a new indirect package needs its own entry. A rule for a version does not clear a change of registry, an edit at the same version, a script change in the root manifest, or an unsupported format.

Factory compares committed Git objects and pairs a manifest with lock files in the same directory. Projects with a shared workspace lock may see an unpaired-file warning. A hold stops the changed revision before the first gate. Use `console show "$RUN" --findings` to read the hold. Inspect `dependency-assessment.json` in the run artifacts, or in the corresponding `round-N` directory for repairs. Check the full diff if the list was shortened. The report shows up to 20 new indirect packages and counts all of them. Secret checks apply to decoded fields before storage. Every review pass, including final synthesis, receives the dependency summary as untrusted data.

A lock file may identify an install script or a Composer plugin. Missing flags cannot establish that installation is safe. Cargo lock files do not identify build scripts. Review the package itself and look for an existing alternative before allowing it.

## Owner decisions

Find pending holds in `queue decisions`. Open `console show "$RUN" --findings` and inspect the committed files. Copy the critical finding ID, revision and exact summary. Choose `accept` or `reject` and give the reason.

```sh
metaphor-factory run finding accept "$RUN" "$FINDING" --revision "$REVISION" \
  --operator "$OPERATOR" --reason "$REASON" --confirm-finding "$SUMMARY"
```

The held attempt stays `gate_held`. It has no passing review and cannot be approved. Register a fresh run for the same issue with dependency review enabled. Factory includes an owner's refusal and reason in the next implementation prompt. That text does not affect how Factory ranks files for the task. An acceptance covers the entire proposal, including entries omitted from the summary. Check them before accepting.

Factory matches the tracker, issue number and stable DIT ID. It fingerprints the complete parsed manifests and locks in each affected directory, including file paths, the base contents of changed files and the tested contents of companion files. This binds the decision to package names, requirements, resolved versions, sources, checksums and scripts. Changing another field in these files can also require a new decision. Unrelated source edits do not affect the match. A match is recorded under `allowed_by` in `dependency-assessment.json` and sent to the reviewer. All mandatory gates and final approval still apply.

The readers support Cargo locks through version 4, npm locks and shrinkwrap versions 2 and 3, pnpm lock version 9.0 and Composer locks with a packages array. Unsupported inputs always hold, even after a decision. This includes parse errors, unknown lock versions, files over 4 MiB and YAML anchors or aliases. The pnpm reader accepts two-space block mappings, plain or single-quoted keys and values, one-line mappings and lists, comments and blank lines. It rejects duplicate keys, tabs, double-quoted strings and other unsupported syntax. It allows at most 32 levels of nesting and 100,000 mapping entries and list items combined.

## Separate fetch, audit and offline build

The dependency check performs no network lookup, downloads or audits. The following fragments use existing native gates. Select the commands for the project. Use a separate operator-controlled, network-enabled environment for fetching and online audits after reviewing the revision. Disable project hooks and package manager plugins in that environment. Pin the tools and check their configuration as well as the lock file.

```json
{
  "gates": [
    {"name":"Rust fetch", "operation":{"kind":"native","program":"cargo","args":["fetch","--locked"]}},
    {"name":"pnpm fetch", "operation":{"kind":"native","program":"pnpm","args":["fetch","--ignore-scripts"]}},
    {"name":"Composer fetch", "operation":{"kind":"native","program":"composer","args":["install","--download-only","--no-plugins","--no-scripts","--no-interaction"]}},
    {"name":"Rust audit", "operation":{"kind":"native","program":"cargo","args":["deny","check"]}},
    {"name":"pnpm audit", "operation":{"kind":"native","program":"pnpm","args":["audit"]}},
    {"name":"Composer audit", "operation":{"kind":"native","program":"composer","args":["audit","--locked","--no-plugins","--no-scripts"]}}
  ]
}
```

Cargo fetch does not build crates. For npm, use `npm ci --ignore-scripts` in a disposable environment. Transfer verified caches or vendor packages into the pinned offline worker image. Factory applies gate isolation to the whole run. It cannot enable network for one gate inside the offline worker or transfer caches automatically. Use a separate build policy with a prepared worker, for example this fragment for Rust.

```json
{
  "gate_isolation": "container",
  "gates": [
    {"name":"Offline tests", "operation":{"kind":"native","program":"cargo","args":["test","--locked","--offline"]}}
  ]
}
```
