# Continue the approved Factory queue between sessions

The continuation supervisor runs a bounded Factory queue pass using an operator-approved catalog. Prepare the task and policy through the [catalog workflow](../README.md#intake-from-an-approved-catalog), and have the operator approve them before scheduling. DIT must report the issue as ready and its status must be `todo`. Implementation, gates, independent review, and any DIT publication use the regular Factory workflow. Use `queue status`, `queue decisions`, and `run audit` for progress and evidence. An owner approves the reviewed revision through the regular operator command.

## Prepare the macOS schedule

Run the script from the Factory checkout. The workspace argument is the parent containing `metaphor-factory` and the registered local `metaphor-dit` checkout. Use the existing interval when refreshing a prepared schedule. Preparation copies the supervisor and writes its launch agent plist. Activation is a separate operator action.

```sh
python3 scripts/continue-local.py prepare --workspace "$WORKSPACE" \
    --config "$FACTORY_CONFIG" --catalog "$APPROVED_CATALOG" \
    --interval 300 --notify
```

Use a Factory binary that supports `queue work --scheduled`. Specify `--factory` when the trusted binary is outside the configured path. Run `prepare` again after changing the installed script, binary path, configuration path, catalog path or launch settings. The supervisor reads the contents of the configuration and approved catalog on each tick.

A tick fingerprints the Factory checkout and integrated revision, the roadmap, the configuration and the catalog, and the latest local DIT commit by another actor. The Factory queue worker uses `factory-continuation` as its local DIT identity. Its own claims and receipts therefore do not start another pass. A file lease prevents overlap. The defaults allow six passes per UTC day and 30 minutes per pass. A successful pass that starts no task, because the queue is empty or its tasks are not ready, does not count toward the daily limit. Adjust these for the prepared schedule through `--daily-limit` and `--timeout`.

State defaults to `metaphor-factory/.metaphor-factory/continuation`. Use `python3 scripts/continue-local.py status --workspace "$WORKSPACE"` for the latest outcome. A successful pass publishes its queue output or idle status to `last-response.txt`. If a pass fails, check `last-run.log`. After correcting the cause, use a manual `tick` with the same configuration and catalog arguments and `--retry`. A retry counts toward the same daily limit.

## Isolated workers

Scheduled passes and queue watchers require an operator-configured worker. Set
`unattended_worker` in the Factory configuration with the absolute `runtime`
path to a trusted Docker client, the absolute `socket` path to its local engine,
supporting non-recursive bind mounts, and the immutable `image` ID (`sha256:…`) already available on that engine.
Use a local Linux VM-backed engine on macOS and rootless Docker on Linux.
The engine must expose cgroup v2 inside containers. The local image must
include `/bin/sh` for the limit check. Factory compares the inspected image ID
with the configured digest and runs with pulling disabled. The policy field `"gate_isolation": "container"`
requires this worker even for direct runs and single queue passes.
Run `access-check --policy path/to/policy.json` to check the engine, image and
policy. The report separates gates, Codex and Claude. The original top-level
access lists describe gates. Add `--tracker NAME` to run the Codex checks against
a registered DIT checkout once the state directory exists. Without a tracker,
the report marks the sandbox check as pending. Neither form calls a model.

Container gates have no network access and cannot see a run slot's cache or
temporary directory. Factory rejects `slot` before claiming work whenever
`"gate_isolation": "container"` or a configured `unattended_worker` selects
container gates. This also applies to a worker running a `trusted_local` policy.

To limit simultaneous builds, omit `slot` and add `"resources": ["rust-build"]`
to the gate. Factory takes the [shared permits](run-slots.md#operator-limits)
before checking the mount and starting the container. These counts apply
across runs in the same store alongside the per-container limits below.

### Gate limits

For projects with large link steps, set the limits inside `unattended_worker`
in `factory.json`. This example allows 8 GiB per gate. Replace the runtime,
socket and image ID with the values for your engine.

```json
{
  "version": 1,
  "state_dir": ".metaphor-factory",
  "unattended_worker": {
    "runtime": "/usr/bin/docker",
    "socket": "/run/user/1000/docker.sock",
    "image": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    "limits": {
      "memory_mib": 8192,
      "cpus": 4,
      "processes": 1024
    }
  }
}
```

The `limits` object and each field are optional. Use whole numbers.
Omitted fields keep their defaults.

| Field | Default | Inclusive range |
| --- | ---: | ---: |
| `memory_mib` | 4096 | 64–262144 |
| `cpus` | 4 | 1–256 |
| `processes` | 1024 | 16–65536 |

Factory sets the combined memory and swap limit equal to the memory limit.
Before calling a provider, Factory holds the run if the engine cannot report
`MemTotal` or the requested memory exceeds it. On macOS this is the Linux
VM's total memory. Leave room for the kernel and any concurrent gates.
Factory does not change VM settings.

Each time Factory opens a worker, including during `access-check`, it starts
one short probe in the verified image before any provider call or gate.
The probe uses the gate's resource and security settings with no network
or mounts. Factory reads the limits from `/sys/fs/cgroup` inside the probe.
Engine capability flags do not determine whether the worker can run.

| File | Required value |
| --- | --- |
| `memory.max` | Requested memory in bytes, allowing less than 4 KiB for page rounding |
| `memory.swap.max` | Zero |
| `cpu.max` | Quota divided by period equals the requested CPU count exactly |
| `pids.max` | Requested process count |

A missing file, `max`, or a mismatch holds the run and reports the requested
and measured values. Factory also holds the run if the probe fails, exceeds
ten seconds, or returns malformed output or more than 128 bytes. It cleans
up the probe by worker label even on cancellation. There is no local fallback.

Run `metaphor-factory --config factory.json plan --policy policy.json` to see
the effective limits. Each baseline, implementation and repair gate uses the
same limits and records them in the receipt's `limits` object.

### What runs where

With a worker configured, `run execute`, `queue work`, watch and scheduled passes
all use the same arrangement.

* Every native gate runs in an offline container with a scratch home and no
  host environment variables. Its only host mount is the dedicated task checkout.
  Factory mounts the worktree at `/work` for writing, with its `.git` pointer
  mounted read-only. The pointer names a directory in the main repository
  that the container cannot see. Commands such as `git status` and
  `git rev-parse HEAD` will normally fail. Use checks that can run from
  checkout files alone. Factory checks the revision on the host.
  The state directory, approval database, host home, engine socket and
  host caches stay outside the mounts. Put offline dependencies in the
  read-only image. There is no network host allowlist.
* Gate processes use the checkout owner's numeric UID and GID, replacing
  zero with one. The engine must let that non-root identity write the bind
  mount. On rootless Linux the engine can map it to a different host UID.
  Verify write access with the host probes below before running a project.
  Factory does not change host permissions. The root filesystem is read-only,
  with temporary storage in `/tmp` and `/worker-home`.
  The receipt records `image_digest` alongside the limits. Factory inspects each stopped gate
  before cleanup and records `failure_reason` as `memory_limit` when the
  engine reports an out-of-memory kill. Exit 137 alone is insufficient.
* The trusted Codex CLI runs on the host with its own sign-in and network.
  Factory resolves `codex` on PATH once per worker run and follows symlinks.
  Version, login, sandbox, model and implementation commands use that same
  absolute path. Codex CLI 0.180.0 starts a copy of itself inside the sandbox
  to load project instructions. Both profiles grant read access to that exact
  executable. Its install directory and the rest of `~/.codex` stay private.
  Factory holds the run if it cannot resolve the executable or safely express
  its path as a literal TOML key.
* Codex commands have minimal system access and no network. Both profiles
  explicitly deny the shared `/tmp` directory. Keep Factory state and the
  Codex installation outside `/tmp`. The compatibility check uses a read-only
  temporary project under Factory state. Implementation can edit the task
  checkout, with Git and agent configuration protected. Commands such as
  `cargo` and `git status` may fail because tool directories and the user's
  Git configuration are inaccessible. Factory runs gates in the container
  and makes commits on the host.
* The trusted Claude CLI runs on the host with its own sign-in and network.
  The reviewer receives the supplied context and patch. Tools are disabled by
  default. Optional [context review](local-audit.md#review-permissions-and-evidence)
  permits Read, Grep and Glob in a filtered, read-only copy of the tested commit.

Before claiming a task, Factory runs `codex sandbox` with the same permission
settings it passes to `codex exec`. Under each profile the canonical executable
must start and report its version. Factory checks access to a temporary project
and tries to open disposable markers for reading and writing in `/tmp`, Factory
state, the registered DIT checkout, any private shared DIT checkout and the
Claude config directory. Set `CLAUDE_CONFIG_DIR` to an absolute
path or use the default `$HOME/.claude`. These directories must allow Factory
to create temporary files. The probe uses an empty Codex home and never opens
sign-in files. It tests sandboxed commands. The host CLIs, their installers,
the operator's PATH and the host credential store must be trusted.

If any check fails, Factory reports the reason before model checks or attempts.
The direct run stays registered. Queued work shows `isolation_required`.
Correct the cause and retry the same run. Each pass repeats the checks.

A `workspace_rules` hold means that guidance is unreadable or all allowed write
paths are protected. The worker checks again on the next pass and can still
dispatch other entries. A `workspace_protected` stop means that a started run
proposed a protected change. Follow the [workspace rules guidance](workspaces.md#set-workspace-rules)
and register a new run.

Keep operator files and sockets outside
the task checkout. Keep the runtime and image under operator control, and
verify that the image contains no credentials in its files or tool configuration.
The image check rejects known credential-like environment names without
logging values. The isolation relies on the host kernel and configured engine. Controller-side
Git configuration must be trusted. It must not run executables from the task
checkout through Git filters or other integrations. Factory refuses a change that
creates a Git repository inside the checkout. A Git link (submodule) in the base
must be outside the approved write paths, keep the same commit and remain an
empty directory. Factory checks the outer repository and the directory without
running Git inside the nested repository.

Provide all test tools and fixtures in the worker image or checkout. Policies
that request host variables, Orcargo or Metaphor completion are held. Direct
destructive tools covered by the policy check produce a recorded hold. An
operator must verify the exact target and perform any authorised destructive
action separately. A worker has no way to approve one. A deliberately launched
one-shot queue pass or direct `run execute` may still use the host when no
worker is configured and the policy permits `trusted_local`.

### Host checks with synthetic data

Run these checks on the execution host before enabling signed-in work and
after changing the CLI, sandbox or engine. Run from a checkout outside `/tmp`.
The first test runs the installed Codex binary inside both sandbox profiles,
checks that the shared `/tmp` marker and controller files are inaccessible,
and requires no sign-in. The queue fixture
uses fake providers, synthetic sign-ins and a container command spy.

```sh
~/.local/bin/cargo-gate factory-gate-containers test --locked --offline --lib \
    codex::sandbox::tests::installed_codex_starts_and_denies_tmp_controller_tracker_and_claude -- --ignored --exact
~/.local/bin/cargo-gate factory-gate-containers build --locked --offline
python3 tests/shared_queue.py ~/.cache/cargo-gate/targets/factory-gate-containers/debug/metaphor-factory
```

To run the synthetic boundary regression on a local isolated engine, build the
fixture in `tests/fixtures/isolated-worker` with
`docker build --pull=false --network=none --iidfile /tmp/factory-fixture-image tests/fixtures/isolated-worker`.
Use a preloaded `alpine:3.22` base. Write a temporary JSON file containing
`runtime`, `socket` and the fixture image ID under `image`. Set
`FACTORY_TEST_WORKER_CONFIG` to that file and run the gate and synthetic child checks.

```sh
~/.local/bin/cargo-gate factory-gate-containers test --locked --offline --lib \
    isolation::tests::isolated_provider_child_cannot_write_controller_or_tracker -- --ignored --exact
~/.local/bin/cargo-gate factory-gate-containers test --locked --offline --lib \
    isolation::tests::recovery_removes_only_the_recorded_worker -- --ignored --exact
```

### Gate boundary and toolchain checks

Point `FACTORY_TEST_WORKER_CONFIG` at a worker JSON file as above. Use a
preloaded Linux image with `/bin/sh`, Python 3 and a cgroup v2 engine. The toolchain
smoke test also needs Git, rustc, a linker, Node and PHP on the non-root
user's PATH. The synthetic provider image alone lacks these tools.
Run serially on an idle test host. The memory probe sets its own 128 MiB
limit and verifies it in the cgroup before allocating. The process probe
sets its own limit of 256 processes. Both overrides apply only in the test
process and leave the configuration file unchanged.

```sh
~/.local/bin/cargo-gate factory-gate-containers test --locked --offline --lib \
    isolation::tests::container_ -- --ignored --nocapture --test-threads=1
```

Confirm the gate can write its checkout and cannot read host markers or
reach the engine or network. Check the process and memory results.
On macOS record the VM memory allocation and compare representative
project gate durations with trusted local runs on the same revision.
Use only trusted fixtures for the local comparison. The smoke tests
exercise the tools with small inputs. Run each project's actual offline
gates separately with its prepared image.

### Owner checks with real sign-in

1. Use the account and PATH that will run the schedule. Verify both host CLIs
   are signed in. Keep all credentials out of the image, checkout and logs.
2. With a disposable project and tracker, run
   `access-check --policy POLICY --tracker NAME`. Require a passed Codex probe
   and confirm that the report lists `/tmp` as blocked for Codex commands,
   offline gates and the tools allowed by the review policy.
3. Use a small approved task with explicit model versions and a native gate.
   Run it once with `run execute`, then use separate tasks for `queue work`,
   `queue work --watch` and a manual supervisor `tick` with the approved catalog.
   These checks spend real provider calls. Confirm Codex loads `AGENTS.md`
   and edits the fixture without a sandbox helper startup error. Verify each run reaches
   `awaiting_approval`, with passing container gate evidence and two completed
   attempts in `run audit`. Confirm DIT is in review and no approval was recorded.
4. Stop the watcher and inspect the audit and supervisor logs for unexpected
   access or credential disclosure before activating the schedule.
