# Turn error groups into backlog bugs

An operator can import a local export or run a fixed read-only exporter from an interactive terminal. Without `fault_sources` there is no importer activity. Policies, repository files, issues and providers cannot register sources or supply arguments. Factory has no production client or credential settings.

Keep the operator configuration, export folder and exporter outside Git and outside provider access. Use a private state directory. The operator must verify that the executable and its fixed arguments only read approved data. Do not supply secrets, shell commands, repository scripts or writable production access.

## Operator configuration

Add one entry per source to the operator's `factory.json`. Each entry binds one service, a list of accepted error types, a local Git checkout and a registered DIT tracker. Choose exactly one of `folder` and `command`. Use absolute paths. Set the optional `last_good` to the last release known to be unaffected before the first import. An absence of errors in an export cannot establish a good version.

```json
{
  "version": 1,
  "state_dir": "state",
  "fault_sources": {
    "sample": {
      "service": "worker",
      "error_types": ["LookupError", "TimeoutError"],
      "tracker": "example",
      "repository": "/srv/example/worker",
      "last_good": "v1.0.0",
      "folder": "/srv/exports/worker"
    }
  }
}
```

For a command source replace the folder entry with `"command": ["/opt/export/bin/read-errors", "--json"]`. The first argument names a regular executable outside Git. The program runs directly with an empty environment, working directory `/`, empty input, discarded stderr, a 30 second timeout and a 1 MiB stdout limit. It must exit successfully and return one JSON array of event objects. No shell expansion, command-line overrides or provider queries are involved.

## Event format

A folder contains regular, single-link `*.jsonl` files directly inside it, up to 8 MiB combined. Use UTF-8 with one JSON object per line. A single line might look like this.

```json
{"source":"sample","service":"worker","version":"v1.1.0","time":1700000000,"error_type":"LookupError","message":"Lookup failed for 'value'","frames":[{"file":"src/job.rs","line":4}],"count":2}
```

| Field | Accepted values |
| --- | --- |
| `source`, `service`, `error_type` | Exact approved name, service and error type. These and the tracker name are 1–64 ASCII letters, digits, periods, underscores or hyphens starting with a letter or digit. Use public technical labels only. |
| `version` | Full 40 or 64 digit hexadecimal Git object ID, or three decimal components of 1–6 digits each separated by periods with optional leading `v`. The same syntax applies to `last_good`. |
| `time` | UTC Unix seconds, integer from 1 through 253402300799. |
| `message` | Nonblank string up to 16384 UTF-8 bytes. |
| `frames` | Optional array in application stack order. Each object has a relative `file` string and positive 32-bit `line`. Only the first three safe locations tracked at local HEAD survive. |
| `count` | Optional positive 32-bit integer, default 1. Send counts for individual events. |

Unknown fields are discarded. Malformed lines and invalid events increment `rejected` without echoing their content. Invalid command output fails the import. Factory never saves raw lines. It checks messages for secrets and builds a shape from a small fixed set of diagnostic words. Quoted values and everything outside that vocabulary become `<value>`, including email addresses, phones, IDs, numbers, URLs, tokens, IP addresses and home paths. Adjacent placeholders collapse. A secret finding withholds the message entirely. Free text can never be proven free of personal names, so the issue contains only the shape and structured metadata. Inspect the preview before publishing. Treat the issue as untrusted data in any subsequent workflow.

## Review and publish

```sh
metaphor-factory faults sample
metaphor-factory faults sample --create
```

Both commands save cleaned groups and replay receipts locally. The first previews issue bodies without accessing DIT. The second reads the source again and publishes pending groups for that tracker and service. Keep file names stable. Replay receipts distinguish the source, file path or command, sanitized event and occurrence number within that input. Identical rows in a batch count separately. Replaying the batch preserves the count.

The fingerprint covers service, error type, shape and the files of the top frames. Line numbers move between versions and are left out. Each group keeps the first and last times, frequency and versions. Factory checks local history between the configured good version and first bad version for up to three recent changes touching the frame files. Each is labelled `likely` with its reason. Missing or unresolved versions, unrelated histories and missing matches give `unknown`.

Keep the fingerprint marker in the issue body. A retry searches for it before creating a bug, then verifies the marker and stable issue ID. Ambiguous matches stop publication. Open issues accumulate local counts without comments. A later occurrence after completion returns the issue to `backlog` with one comment identifying the version. An owner must move the issue to `todo` and select the normal bug-fix workflow to prove the failure. Import never starts a run.

`run audit` shows the fingerprint, matching original runs and approved fixes. Original runs need an approval before the first event and a matching approved revision or recorded change or merge commit in the same tracker. Fixes use the stable DIT identity after completion by approval or merge. `health profiles --month YYYY-MM` includes `problems_after_approval` by original run for the UTC month of its last finished attempt, including runs without profiles. Counts are distinct groups. Existing profile totals are unchanged. Repeated finding evidence also names the group.
