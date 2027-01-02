# Install and upgrade Metaphor Factory

The local release includes the `metaphor-factory` CLI and its terminal console. The verified binary target for Factory 0.3.1 is macOS ARM64. A source build requires Rust and Cargo 1.99 or later and the dependencies in `Cargo.lock`.

## Install

Verify the archive using the supplied SHA-256 checksums. Unpack it into an operator-controlled directory and run `bin/metaphor-factory --version`. Use that binary from the existing workspace, or add its `bin` directory to the shell path.

The macOS archive includes `bin/metaphor-factory-presence` for [Touch ID approvals](approval-presence.md).
Keep the executables together and give both the same protection. A browser download may need the usual
macOS quarantine handling.

To install from the source package, unpack the `.crate` archive, then build it with the pinned lockfile.

```sh
cargo install --locked --path "$FACTORY_SOURCE" --root "$FACTORY_INSTALL"
"$FACTORY_INSTALL/bin/metaphor-factory" --version
```

For Touch ID with a source install on macOS, also run
`bash "$FACTORY_SOURCE/scripts/build-presence-helper.sh" "$FACTORY_INSTALL/bin/metaphor-factory-presence"`.

Keep Git and DIT available on the command path. Use the Metaphor CLI for a manifest-backed workspace and Orcargo for an approved Compose check. For a shared DIT run with `metaphor_done` enabled, use a Metaphor CLI build containing the [explicit DIT checkout fix](https://github.com/faridlab/metaphor-cli/commit/1d3a7b5bbb6f573ae3a475aaff6736356ca40730). See the [shared runner runbook](shared-pilot.md) for setup and verification. Authenticate Codex and Claude Code through their own CLIs. `metaphor-factory console agents` shows which provider roles can currently run.

## First workflow

1. Prepare a version 1 Factory config for an existing workspace and a named environment. Run `check-config` and `resolve` to inspect it.
2. Create or select a ready DIT issue. Register it with `run register` and prepare a task brief and policy with the approved base, write paths and native gates.
3. Use `console execute` to run the worktree, checks and independent review. Inspect the patch, attempts, handoff and findings.
4. Approve the exact tested revision with `console approve`. Use `--complete-issue` to record the approval in DIT and close the issue.

The [runner documentation](../README.md) contains the full argument examples. Existing consumer workspaces can keep the operator's configuration and evidence in their ignored local Factory directory.

## Build release archives

From a clean checkout, run the packaging script with a path that does not yet exist. It builds a native binary from the packaged source, checks the revision and executable version, and writes the archives and SHA-256 sums. Git, Python 3, Rust, Cargo, and `shasum` are required. On macOS the script also needs `swiftc`. It builds the helper from the packaged Swift source before creating the archive, so the archive checksum covers both executables.

```sh
scripts/package-release.sh /path/to/factory-dist
```

Set `CARGO_NET_OFFLINE=true` to build from a populated local Cargo cache.

## Upgrade or recover

Wait for active runs to finish. Record the installed version and make a verified SQLite backup of the state database. Keep the current configuration, worktrees and artifact directory with the backup.

Start with a separate install directory and a copy of the configuration and database. Check the config, reopen a known run with `run show`, inspect approval evidence with `run audit`, and verify a disposable workflow. Existing rows keep their DIT references. The runner applies supported SQLite migrations on its first write.

Switch the executable in use after the checks pass.

If you run the [local service](service.md), check `metaphor-factory service status` and restart it with
`metaphor-factory service stop` followed by `metaphor-factory service start` using the same configuration
and port. For a managed service, check the executable path and restart the user job instead.

If testing a rollback, pair the older binary with a copy of the state it previously supported. Follow the [recovery procedure](recovery.md) when an interrupted attempt must be reconciled before restarting work.
