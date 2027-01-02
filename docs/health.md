# Code health

Use a full local Git checkout. These commands print JSON and leave the checkout, index, Factory history and tracker alone. Both default to the current directory and use HEAD for the result.

```sh
metaphor-factory health measure --root . --revision HEAD
metaphor-factory health compare --root . --base HEAD~10 --revision HEAD
```

Use a configured target instead of `--root` to record a sample in Factory's local database. The environment selects the checkout. History belongs to the workspace and project across environments.

```sh
metaphor-factory health measure --workspace demo --project . --environment local
metaphor-factory health compare --workspace demo --project . --environment local --base HEAD~1
metaphor-factory health trend --workspace demo --project .
```

## Reading a measurement

Each measurement names the resolved commit and the measure version. Run `health measure --revision <commit>` with the same version to reproduce it. The report contains no clock, checkout path or run IDs. For `copies`, the total is the sum of the group sizes. Each other total counts the entries under the same key in `evidence`. An absent list means zero. Each entry gives the affected sites and a value.

| Version 2 key | What counts | Value |
| --- | --- | --- |
| `long_files` | Source files over 1,000 lines | Physical lines in the file |
| `long_functions` | Recognized functions over 100 lines | Lines from the declaration through the closing brace, inclusive |
| `copies` | Functions with at least one similar function in the same language | Number of functions in the group |
| `cycles` | Strongly connected groups of TypeScript files, including self-imports | Number of files in the group |
| `frequent_files` | Files changed at least eight times in the history window | Number of changes |

`changes` lists every eligible file and its change count, including zero. Factory examines the last 32 first-parent commits with a parent, starting at the measured commit. A merge compares against its first parent. Renames count under the new path from that point forward.

The [reuse detector](local-audit.md#reuse-suggestions) supplies the source rules, lexical parser, normalization and similarity threshold. Health measures the tree independently of review exceptions and other runs. Similarity alone cannot establish that two functions should be combined.

Two functions match when each has at least 48 normalized tokens and their four-token windows reach 85% Dice overlap. Each connected component of matching functions forms one group. If A matches B and B matches C, all three belong to one group even when A and C fall below the threshold. Each function counts once. A hundred identical functions contribute 100 to `totals.copies` and produce one group with `value` 100.

Groups and their sites are sorted by path and line. The report shows the first 20 sites in a group and gives the remaining count in `omitted_sites` when necessary. This display limit leaves the total, comparisons, trend and queue file lists intact.

Factory checks regular tracked Rust, TypeScript and PHP sources. It skips recognized test paths, generated files, vendor directories, sensitive paths, unsafe text and binary content. File lengths include comments and blank lines. Function and import parsing use the first 64 KiB. Macros, nested functions, complex signatures and recognized tests or trait implementations can fall outside the parser.

Only leading static relative TypeScript imports are followed. An explicit path must match an eligible file. An extensionless path must have one eligible match among `.ts`, `.tsx`, `/index.ts` and `/index.tsx`. Factory skips imports with type markers, declaration files, aliases, packages, dynamic imports, re-exports and compiler-specific resolution. These are source references. Factory makes no claim about runtime cycles, other languages' graphs, layers or unused code.

## Scan budgets and performance

| Invocation | Eligible files per tree | Eligible source per tree | Bytes per source | Git metadata per command | Time per comparison or measurement |
| --- | ---: | ---: | ---: | ---: | ---: |
| Explicit `measure` or `compare` | 20,000 | No separate limit | 8 MiB | 32 MiB | 120 seconds |
| Full comparison during a run | 512 | No separate limit | 512 KiB | 1 MiB | 2 seconds |
| Changed files during a run | 20,000 | 64 MiB | 512 KiB | 8 MiB | 20 seconds |

Each comparison shares one deadline across both revisions. File and source byte limits apply after filtering paths, before inspecting contents. Factory resolves each commit, lists its tree and reads its history window. It streams blobs through `git cat-file --batch` and discards file text after parsing. Each tree has a 192 MiB limit on estimated analysis data, including the copy search, imports and findings. Git, parser scratch space and the final JSON also use memory.

A run tries the full comparison first. If either tree exceeds 512 eligible files or the full scan fails, including incomplete copy coverage, Factory starts a changed-files comparison with a fresh 20-second budget. It compares paths and Git blob IDs. A rename supplies both the old and new paths. One batch reads changed base files, changed result files and then unchanged files. Factory parses each unchanged file once for both revisions.

- File and function length checks cover only changed files.
- Change counts cover all eligible files with safe text, even when a file changed and later returned to its original contents.
- Cycle detection uses all eligible TypeScript imports in each revision.
- Copy detection compares functions in changed files with each other and with functions streamed from unchanged files in the same revision. It uses the same similarity threshold and move rules as a full comparison. It has no window limit. It reports additions without building whole-tree groups. Up to two direct matches that are not additions provide context.

### Measured times

These times come from a release build on an 18-core Apple computer that was also running other work. Each covers one background comparison. Peak memory is that of the Factory process and leaves out the Git processes.

| Repository | Eligible files | Eligible source | Changed files | Result | Time | Peak memory |
| --- | ---: | ---: | ---: | --- | ---: | ---: |
| This project | 1,007 | 13 MB | 38 | changed files | 0.5 to 1.1 s | 13 MB |
| This project, many commits apart | 1,009 | 13 MB | about 1,700 to 2,000 | changed files | 1.7 to 2.4 s | 26 MB |
| Four copies of this project | 4,036 | 52 MB | 5 | changed files | 1.4 to 1.8 s | 15 MB |
| Generated | 500 | 4 MB | 10 | changed files, after the full attempt ran out of time | 2.7 to 3.1 s | 24 MB |
| Generated | 1,000 | 8 MB | 10 | changed files | 1.9 to 2.4 s | 10 MB |
| Generated | 5,000 | 38 MB | 10 | changed files | 7.0 to 8.6 s | 12 MB |

The generated repositories hold many unrelated functions of similar shape, which is harder for copy detection than ordinary code. With them the time grows with the number of functions changed. About 100 changed files in 1,000 took 9 to 12 seconds. 342 changed files in 1,000, or 50 in 5,000, exceeded the 20-second limit and were reported as skipped. A busy computer takes longer.

The explicit `health compare` groups copies across both whole trees. On the generated repositories it took 18 seconds at 1,000 files and failed at 5,000 on its memory or time limit. A large repository can therefore have a partial result in a run and no way to record a full sample.

Explicit commands print a progress line to standard error after three seconds. For phase timings on standard error, run `FACTORY_HEALTH_TIMINGS=1 metaphor-factory health measure --revision HEAD`. Standard output remains reproducible JSON.

The full copy search represents identical normalized bodies once and keeps all their locations. It rules out cross-language pairs and lengths that cannot reach 85% overlap. It indexes the least frequent four-token windows first. A qualifying pair must share a window in the indexed prefixes. Repeated windows count with their multiplicity. Matching functions join a group immediately. There is no limit on matching pairs and no list of pairs in memory.

For a very common window, a lookup checks up to 4,096 eligible representatives in deterministic order by length and normalized body. If it skips entries, `incomplete_coverage` gives the affected measure, window limit, action and `skipped_candidate_visits`. This counts unvisited index entries. A candidate can occur under multiple windows. The copy count is then a lower bound and groups may be split. Explicit comparisons still print the report and omit copy additions if either revision has incomplete coverage. A run retries with the changed-files scan. Incomplete observations never replace the last complete queue sample.

Factory declines shallow history. Exceeding a file, byte or time limit reports the bound, the observed amount and a suggested action.

## Reviews and history

A full comparison includes both measurements and an `added` section. Factory matches sites by path and function name, ignoring line shifts and accounting for repeated names and unchanged files moved to new paths. Only newly present entries count as additions. Edits to a function already over the threshold can change its length without adding another long function.

In a full comparison, Factory compares all copy group members before shortening the site lists. Each new member gets its own entry in `added.copies` with `value` 1 and its location in `sites`. Up to two surviving members appear separately in `existing` for context. They belong to the same group and may be connected through other functions. An unchanged original that acquires its first copy is context. For example, copying an isolated function once raises the total from zero to two and produces one addition. Joining or splitting existing groups alone produces no additions.

During verification the scan runs in parallel. Review proceeds immediately for large or still unknown trees. When both trees have at most 256 KiB of eligible source each, review can wait up to 500 ms. Only additions from a finished comparison can enter review prompts, subject to size and secret checks. They are advisory and cannot schedule calls, trigger repairs or block approval. The final result, `run audit` and `console show` show additions when available. A scan that finishes during review can still supply the operator report.

A changed-files result always appears as `health.status` = `partial` in the audit, even when it found no additions. The console shows the reason, the scope and the additions. Whole-tree totals were not compared. If both attempts fail, the audit shows `skipped` with both reasons. A scan still running when review ends is also marked `skipped`.

Neither partial nor skipped results record a trend or queue sample. The last completed sample remains in effect. To measure both trees, run the suggested `health compare` command in the project checkout. It has its own 120-second limit. Supply the configured target to update the trend and queue sample.

A successful review run records its base and final result only when the full comparison completes. Intermediate rounds and queue inspections add no samples. A configured comparison also records both revisions. Each revision appears once per measure version in `points`, in order of first observation, with files for each total. Each UTC week starts on Monday. Its last observed result selects the weekly point and the queue's current sample, even on a rollback. Weekly deltas compare with the preceding observed week. Weeks without observations are omitted.

The report ranks files with evidence by change count, breaking ties by path. Each week lists up to three places, their measures and the recorded runs that touched each path through that week. These runs show where to investigate. They do not establish who caused a problem. Each place includes a scoped backlog proposal. Review it before creating a task. Factory never files an issue from this report.

## Optional queue limits

Add a top-level setting to `factory.json` for each project that needs limits.

```json
{
  "health_limits": [
    {
      "workspace": "demo",
      "project": ".",
      "repair_label": "repair",
      "limits": { "copies": 4, "cycles": 0 }
    }
  ]
}
```

Limits are maximum counts for individual keys in `totals`. A `copies` limit of 4 allows four participating functions across all groups. Version 2 starts a separate series because version 1 counted pairs. Run a configured measurement to establish the new baseline and review any existing copy limits. Equality is allowed. With no limit or no sample, dispatch order stays unchanged. When a count exceeds its maximum, new work in that project waits unless the bound todo issue carries the exact repair label. Normal readiness, decision limits and other safety checks still apply. Publication can resume. Other projects retain their order.

`queue decisions`, `queue status` and `queue work` show the revision, exceeded measures, counts, limits and label. Look for `health_limit` or `health_repair`. `queue list` also shows the hold. Previews use the local tracker snapshot. Shared dispatch refreshes the issue before checking the label. An unavailable label is reported and cannot grant priority. A fresh sample within limits or removal of the setting releases the hold on the next queue pass.
