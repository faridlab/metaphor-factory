# Prepare and approve a local release

Keep the operator configuration, policy, issue export, previous package and
state outside Git. Use a trusted local checkout with complete history and
local release tags. Factory does no fetch or publication. The owner's Git
and GitHub commands are printed as argument arrays only after approval.

## Configuration

Add a repository to `releases` in `factory.json`. Resolve paths relative to
that file, except for the version file and programs starting with `./`, which
come from the pinned commit.

```json
{
  "version": 1,
  "state_dir": "state",
  "releases": {
    "example": {
      "checks": {
        "checkout": "src/example",
        "branch": "main",
        "policy": "full.json",
        "seconds": 3600
      },
      "rule": "semver",
      "tag_pattern": "v{version}",
      "version_file": "Cargo.toml",
      "toml_key": "package.version",
      "issues": "issues.json",
      "forbidden_words": ["internal-only"],
      "artifacts": ["example.tar.gz"],
      "previous": "previous/example.tar.gz",
      "tools": {"compiler": ["/opt/tools/compiler-version"]},
      "build": ["./scripts/package", "--offline"],
      "version_command": ["/opt/tools/package-identity"],
      "install": ["./scripts/test-install"],
      "upgrade": ["./scripts/test-upgrade"],
      "verify": ["/opt/tools/copy-published-files"]
    }
  }
}
```

Use exactly one dotted TOML key or a JSON pointer such as
`"json_pointer": "/version"`. The value must be a string with three decimal
components. Use a single `{version}` in the tag pattern.

The issue export is a JSON object keyed by local issue number. Supply the
title and kind, plus any locally saved pull request text and breaking mark.

```json
{
  "1": {
    "title": "Export reports",
    "kind": "feature",
    "pull_request": "The export includes the selected filters.",
    "breaking": false
  }
}
```

By default Factory pins the branch tip. For an active [hotfix](hotfix.md), `release prepare example --hotfix "$INCIDENT"` pins the approved and delivered run revision. The guard runs again and the run’s regression and repair commits share the incident issue. Every check must pass on that exact revision, including deferred gates. Preparation, approval and deployment verification refuse to omit an outstanding approved fix until its inclusion in main is proven. A cancelled fix still blocks omission unless all its production deployments were rolled back. A clean merge that leaves the release tree unchanged also proves inclusion. Reverting a merged fix leaves its ancestry intact.

Factory walks the selected commit’s first-parent history back to the nearest
matching release tag. It includes merges, squash commits and direct changes.
The history limit is 4096 changes. The initial base is 0.0.0. Factory matches
approved revisions, merged heads and recorded merge commits for this checkout.
Alternatively, add an exact line such as `Factory-Issue: #1` to the merge
message. Conflicting or missing links appear with the commit under
`needs a decision` and block preparation.

An explicit `Factory-Breaking: yes` line or a breaking mark in the export
requests a major release. Feature and enhancement issues request a minor
release. Other kinds request a patch. The largest change wins. Each entry
shows its reason. The notes include issue references, titles, saved change
explanations when available and pull request text. Factory checks the text
for secrets and case-insensitive forbidden words before writing `notes.md`.

## Command contract

The [weekly full-check runner](weekly.md) applies the complete local policy
and busy conditions to the pinned commit. The time budget covers the checks
and package commands. Use trusted offline tools. Package commands run on the
host, even when a worker isolates the gates. Private copies protect against
accidental reuse of local outputs. They do not sandbox scripts or prevent a
program from accessing the host or network.

Each command is a nonempty argument list. Name an absolute operator-owned or root-owned
executable outside Git or explicitly select an executable script from the
tested commit with `./`. Factory starts the executable directly in a fresh
detached copy. It clears the environment, sets a system PATH, requests
offline Cargo and npm operation, and supplies fresh HOME, TMPDIR and
CARGO_TARGET_DIR directories. Use a trusted wrapper for any required local
toolchain or offline dependency cache. The normal disk and watchdog checks
apply. Standard output is limited to 1 MiB.

- Each tool command prints its version in at most 4096 bytes.
- The build writes the named files into the empty `RELEASE_OUTPUT` directory.
  Use simple file names without directories.
- The identity command receives a copy of each file as `RELEASE_ARTIFACT`.
  Read the package itself. Print exactly the version, one space and the full
  source commit, with an optional final newline.
- Install and upgrade test the first artifact in separate fresh homes.
  Upgrade also receives a copy of the prior package as `RELEASE_PREVIOUS`.
  Exit successfully only after testing the installed application.
- Optional `verify` places published files in a fresh `RELEASE_OUTPUT`.
  Supplying `--folder` skips this command entirely.

## Owner workflow

```sh
metaphor-factory release prepare example
metaphor-factory release show example
metaphor-factory release approve example --operator "$USER" --digest "$DIGEST"
metaphor-factory release verify example --folder downloads
```

If the proposed version differs from the committed version, review the
proposal. To choose the committed version explicitly, add
`--version 1.2.0 --reason "Compatibility release"` to prepare. Factory never
edits the version source. Rerun prepare after an interruption with the same
inputs and branch tip. Completed checks and package steps retain their
receipts. An incomplete build starts with empty output and target directories.

Review the latest prepared record, notes and receipts in the private
`state_dir/releases` directory. The record includes command and file hashes,
sizes, tool versions and components from root Cargo and npm lock files.
Missing lists are reported, including pnpm lock files without a YAML reader.
Later actions stay pinned when the branch advances. Changing the configuration,
policy, recorded commit, notes, receipts or packages invalidates the record.

Before approval, read `database` in `release prepare` or `release show`. Factory
compares the committed migration files with the previous release tag. The
record digest covers the result in `record.database` and the hash of
`database.json`. Only the codes are stored. The sentence can change without
affecting approval. Identical files do not rule out other database changes.

The result is `unknown` if the policy has no migration rules, there is no
previous release tag, or a configured folder has no regular files in the
release. A Git error stops preparation. Fix the problem and run prepare again.
Older records still verify with their original digest and show `unknown`
because they have no comparison. Plain `prepare` keeps the old record, so
to get a comparison, prepare a new record with the committed version in
`--version` and a new reason in `--reason`. Older versions of Factory cannot
verify records that include the comparison.

Use the displayed digest for `DIGEST`. Without an `approval` section, repeat it
at the interactive prompt. If you use [operator presence](approval-presence.md),
configure it before preparation. Review the repository, version and short digest,
then touch once or type the full digest as configured. Factory checks the evidence
again after confirmation. It saves the proof with the operator, digest and time
in the release directory's private `approval.json`.

`release show` reports the method, key, signing time and current verification
under `confirmation`. A failed check shows the problem and withholds publication
commands. Verification and deployment require a valid proof. If the key was
removed, review and approve again before tagging. A new confirmation replaces
the old proof. Only the same operator can replace a still valid approval.

Check the printed commands before running them in `commands_directory`. They
assume a GitHub repository with the `origin` remote. An existing local release
tag blocks preparation and approval and suppresses commands. After publishing,
make the tag available locally and verify the downloaded files. Verification
requires the approved commit and the recorded size and SHA-256 of each file.
