# Hidden acceptance scenarios

The owner writes a few examples for a clear business rule **before implementation**. Factory does not ask an agent to generate them. Keep the rule itself in the DIT acceptance criteria. A passing sample cannot prove the general case.

## Configure a gate

Keep the policy and the scenario file outside the project and Factory state. Use a private owner directory with mode `0700`, a scenario file with mode `0600` and synthetic data. Keep the file out of Git, decision sources, task files and provider context. Use a stable absolute path. Factory resolves links, rejects multiple hard links to the scenario file and checks the resolved path before running. The owner directory must be writable for private results and disclosure records.

For a criterion whose exact text is `Echo each line`, the following policy runs the visible check first. The ID is `ac-` followed by the lowercase SHA-256 of the trimmed UTF-8 criterion, excluding the checkbox. List `hidden` under exactly the IDs covered by the scenarios. The usual DIT snapshot and evidence checks apply.

```json
{
  "version": 1,
  "write_paths": ["src"],
  "attempts": 1,
  "timeout_seconds": 20,
  "gate_isolation": "container",
  "remediation": {"gate_attempts": 1},
  "gates": [
    {"name": "unit", "operation": {"kind": "native", "program": "./check", "args": []}}
  ],
  "review": {
    "require_criteria": true,
    "criterion_gates": {
      "ac-edfffccf42091751a55757a7895be48b2e71069023542e111e88c619789c2d4f": ["unit", "hidden"]
    }
  },
  "hidden_scenarios": "/srv/examples/lines.json"
}
```

The owner writes `lines.json` as strict JSON. Unknown fields are rejected.

```json
{
  "version": 1,
  "scenarios": [
    {
      "id": "leading-space",
      "version": 1,
      "criterion": "ac-edfffccf42091751a55757a7895be48b2e71069023542e111e88c619789c2d4f",
      "program": "./src/echo-line",
      "stdin": "  sample\n",
      "exit_code": 0,
      "stdout": "  sample\n"
    }
  ]
}
```

- Allow up to 1 MiB per file, 1–32 scenarios and 64 KiB each for stdin and expected stdout. Each ID must be unique, start with an ASCII letter or digit and use up to 128 letters, digits, dots, underscores or hyphens. Use a positive 32-bit version and increment it when the example changes.
- Supply a single executable path of up to 4096 ASCII letters, digits or characters from `/._-+`. No command strings, shell expressions or arguments. A relative path selects a tracked executable in the revision. An absolute path selects an operator program on the host or inside the worker image, depending on isolation. Host programs are outside the project and state. The owner controls these programs and their versions.
- Each program receives the exact UTF-8 input on stdin. Factory compares every stdout byte, including newlines, and the exit code (0–255). Container exits 125–127 are reserved for launch errors. Each invocation uses the policy timeout. Output over 1 MiB on either stream stops the gate. The private report keeps up to that limit per stream.

## Visibility and isolation

`plan --policy` describes the profiles. Ordinary Codex `read-only` and `workspace-write` allow reads outside the checkout. Hidden runs require the verified host profiles `factory-read-only` and `factory-workspace-write`. Factory tests both before model calls, including a read check on the file and a disposable marker in its directory. A failed probe stops the run. With explicit model selections, compatibility checks run during the protected workflow. Standalone `check-providers` lacks that run's probe. Claude uses `tools-disabled` or `filtered-read-only` on a separate review copy. These controls rely on trusted provider installations and host enforcement.

After visible checks, Factory streams the exact tested Git blobs into a fresh private directory for each scenario. It preserves executable bits and excludes the Git store, checkout filters and generated files. Trees containing symlinks or submodules are refused. The directory is discarded before repair or review. Programs that need a build must build inside this copy.

Use the container worker for untrusted code. It mounts only the disposable copy for this gate, without the owner directory or network. The program still receives its input. It can influence the verdict and timing, and repeated repairs may reveal information. With `trusted_local`, programs also have the operator's host and network access. They can read other files, write outside the copy or transmit data. A disposable directory alone cannot prevent this. Use only trusted programs and repositories in that mode.

## Inspect and retire examples

Factory stops at the first mismatch. The repair prompt reports only the criterion ID and that a hidden scenario failed. A repair restarts the checks. Receipts record the revision, criterion, version and result. The reviewer sees whether hidden checks existed and is asked whether the solution handles the general case or only known examples.

`console show RUN` gives the path to a private mode-`0600` JSON Lines file beside the scenarios. Each line contains the example and actual exit code, stdout and stderr. Non-UTF-8 streams are byte arrays. The owner manages retention of these files separately from Factory cleanup.

When an example is disclosed, record the specific ID and version.

```sh
metaphor-factory mark-visible --file /srv/examples/lines.json --id leading-space --version 1
```

Keep the resulting `lines.json.leading-space.1.visible` marker alongside the file. Factory refuses that pair while the marker exists. Move the example into the ordinary tests by hand, then replace it with a fresh hidden example and a new version. The command never edits the project.
