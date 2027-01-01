# Weekly full checks

Keep `factory.json`, the full-check policies and the state directory outside Git.
Factory installs no schedule. Choose a quiet window in your own scheduler.
Run these commands from the configuration directory or supply `--config FILE`.

```sh
metaphor-factory weekly plan
metaphor-factory weekly run
metaphor-factory weekly report
```

`weekly` defaults to `plan`. Planning resolves local branches and reads the
committed risk registers. It starts no gates, tracker operations, dependency
tools or notifications and creates no state. The report command reads the last
batch and rechecks passing receipts. Each command prints JSON.

## Configuration

```json
{
  "version": 1,
  "state_dir": "state",
  "retention_days": 30,
  "weekly": {
    "total_seconds": 7200,
    "repositories": {
      "example": {
        "checkout": "src/example",
        "branch": "main",
        "policy": "checks.json",
        "seconds": 3600,
        "risk_register": "docs/risk-register.md",
        "busy": {
          "locks": ["stack.lock"],
          "ports": [24000],
          "min_free_memory_bytes": 1073741824
        }
      }
    }
  }
}
```

Paths are relative to the configuration file except for the risk register,
which is relative to the repository root. Its default is shown above. Use a
stable repository name. Set the optional busy conditions to cover every shared
test stack. An existing lock, unavailable port, or insufficient or unknown
memory under a configured floor blocks the checks. Each repository has its
own entry, including a reason when it did not run.

Use a [workflow policy](affected-gates.md) containing the complete offline
suite. Factory pins the local branch tip without fetching. Each gate gets a
fresh detached copy. Selection is full, with no reuse or change filtering.
Checks run serially, including browser walks and hidden scenarios when
configured. Migration checks replay the entire committed sequence from an
empty database. The migration driver must handle an empty starting directory.
Remote CI and report workflows are refused. A configured unattended worker
applies to gates under the usual [isolation rules](run-slots.md). Use trusted,
offline local commands only. A private copy does not isolate host programs
from the filesystem or the network.

The runner obeys the Factory stop, queue lease, resource limits and slot
reservations. Time budgets cover admission, supervised commands and resource
waits. Local Git, filesystem operations, engine probes and safe shutdown can
extend elapsed time. Run again to resume. The same repository, inputs and
commit share a result within a Monday–Sunday UTC week. Busy repositories can
retry. An interrupted directory without a completed result is skipped for
that week and commit. Inspect its `run.json` under `state_dir/weekly` for the
local recovery ID. Checks reserve a local run under `factory-weekly` without
claiming an issue or starting a provider.

## Risk register

Use a UTF-8 Markdown table of at most 256 KiB with LF endings and a final
newline. Start with the header and separator. Every line starts and ends
with a pipe. Use unique, nonempty headers, compared without regard to ASCII
case. Include date, change and proof in any order. Additional columns are
preserved. Each separator cell contains at least three hyphens and no other
text. Use the same number of cells on every row. No embedded pipes, escapes
for pipes, tabs, multiline cells, headings or prose are supported.

```markdown
| Date | Change | Proof | Gate |
| --- | --- | --- | --- |
| 2025-03-01 | Parser edge cases | open | suite |
| 2025-03-02 | Keyboard walk | | |
```

Supply a calendar date from 1970 onward in YYYY-MM-DD form and a nonempty
change. A blank proof, `-` or `open` marks an open row. Other proof text
stays untouched. An optional gate cell names one policy gate exactly.
Named open rows determine priority in table order. Missing gate names,
unreadable rows and missing passes appear in decisions. Only a fresh pass
on the pinned commit earns a proposed proof. The report includes the
receipt path and a unified diff. Inspect the diff and apply it yourself
against the tested revision. For example, extract it with
`metaphor-factory weekly report | jq -j '.repositories.example.patch'`.
Keep private receipt paths out of public commits.

## Failures and updates

Failures are previews by default. Set `tracker` on a repository to a
registered, separate local DIT workspace and use `weekly run --file-issues`
to file backlog issues. This also works on a saved run. Factory searches
for a marker derived from the repository, gate, exit code and normalized
redacted output. An existing match receives at most one occurrence per week.
An ambiguous lookup requires inspection. No shared workspace is pulled or
pushed.

Two matching reruns are required before bisect. A disagreement is unreliable.
Factory checks the previous passing weekly receipt for the same gate and
policy, then searches the first-parent chain. It allows 12 steps over at most
4096 commits and five minutes including confirmation, within both budgets.
Missing bounds or inconclusive results yield `unknown`.

Optionally set `dependencies` to an argument array such as
`["/opt/tools/list-updates", "--offline"]`. Install a trusted, offline reader
outside Git. Factory invokes it directly in a private copy with a 30-second
limit and at most 1 MiB of standard output. Print a JSON array of up to 100
objects like this one.

```json
{"package":"example","from":"1.2.3","to":"1.2.4","notes":"Fix empty input."}
```

The report quotes the beginning of the notes. Each higher patch version
with notes gets a separate JSON task file. Its untrusted data contains the
full notes. No update is installed or queued.

Review cleanup commands as argument lists. Recheck local state before using
them. Dirty or unreadable checkouts appear under `look_first`. The report
includes merged Git work, the retention dry run, registered previews,
dangling images when a local worker is configured, and in-progress tracker
issues inactive for seven days. Factory applies none of these proposals.
Configured [notifications](notifications.md) receive counts only, once per
week. A later run can retry delivery outside quiet hours.
