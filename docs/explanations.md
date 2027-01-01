# Find the reason for a change

Add an `explanation` object to a workflow policy to request a short explanation on every successful implementation. Use `"explanation": {}` for explanations alone. Omit the field to keep the original workflow.

```json
{
  "explanation": {
    "important_areas": [
      {"label": "Access rules", "path": "src/access/", "page": "docs/access.md"},
      {"label": "Access rules", "path": "src/permissions.rs"}
    ]
  }
}
```

Use repository-relative file or directory paths. A directory matches by path component. Up to 64 entries are allowed, with labels of up to 80 bytes and paths of up to 256 bytes. Entries with the same label count as one area. If an area changes and its optional page stays unchanged, the reviewer gets a reminder to check the page. Factory never writes the page.

## What the reviewer checks

The final report includes the usual file and gate claims and a short explanation. For example,

```json
{
  "changed_files": ["src/access/check.rs"],
  "gates_run": [],
  "explanation": {
    "what_changed": "Check group membership before serving an export.",
    "why": "A removed group member could still download an export.",
    "rejected_options": ["A cached check would delay revocation."],
    "how_it_can_fail": "The group directory can time out.",
    "start_reading": ["src/access/check.rs"]
  }
}
```

Use single-line text without secrets. The limits are 512 bytes each for `what_changed` and `how_it_can_fail`, and 240 bytes for `why`. Each list contains one to three entries of up to 256 bytes. If there was no alternative, say why. Write `why` as one public sentence. Factory includes it in the existing DIT approval comment.

Factory checks each reading path against the tested Git tree and the changed files or context supplied to the reviewer. If the explanation is incomplete, exceeds a limit or contains control characters, Factory discards it and reports one finding, just as it does for a missing explanation. A detected secret still stops the run. The reviewer checks the claims against the patch and reports unsupported statements separately. Treat the explanation as untrusted text.

## Before approval

```sh
metaphor-factory run explain --run "$RUN"
metaphor-factory run approve "$RUN" --revision "$REVISION" --operator "$OPERATOR" --reading answered
```

Only changes touching an important area have questions. Factory uses the reported failure mode and the runner's passing gates to ask two questions locally. Choose `answered`, `explanation-requested` or `skipped` for the pair. Each choice permits approval once the usual checks pass. Requesting an explanation records the request without calling a provider. To wait for clarification, defer approval.

Omit `--reading` for changes outside important areas. If questions apply and the choice is missing, approval stops and prints them. Use the same choice and operator when retrying publication. The local approval stores the operator and choice without any answer text or score. The audit includes only the question count and the choice for this feature.

## After a merge

```sh
metaphor-factory run integrate "$RUN" --policy policy.json
metaphor-factory run explain --path src/access/check.rs --line 42
metaphor-factory health unread --days 30
```

Repeat integration after the pull request merges so Factory can verify its head and record the merge. The line lookup uses Git blame in the current checkout or the directory given by `--root`. It matches commits from the reviewed change and the merge commit reported by the provider, including a squash commit. Rewritten commits with unknown IDs and unrecorded merges can have no matching run.

The read-only area list counts merged changes and changes marked `answered` over the last 30 days by default. The period uses the reported merge time or the first observation when the time is unavailable. Approval alone and branch creation do not establish a merge. To revisit an area, pick a recent line, look up its run, and follow `start_reading` while considering the two questions.
