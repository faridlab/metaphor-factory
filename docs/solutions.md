# Reusing solutions

A solution starts private to one checkout. Factory uses the same SHA-256 of the canonical project root as its attempt history. Changing a project label or repository manifest does not change this identity. Moving an unregistered checkout changes it. Keep the state directory outside Git and never assign a previously approved path to another project without reviewing its records first.

If either checkout is a [registered space](workspaces.md), both must belong to the same workspace. Use `space connect studio/shop studio/api --reason "Shop uses the catalog" --share-memory` to allow memory in both directions, subject to the group and record permissions below. A planned run checks again before dispatch. Disconnecting or replacing the link without `--share-memory` revokes that permission. Use `space move` to retain the checkout identity after a rename, then update absolute paths in the operator group.

## Choose the sharing group

Place a regular, single-link `solutions.json` beside `factory.sqlite3` in the operator's state directory. Use absolute canonical checkout roots and short, unique public labels. The labels will appear in other projects. For example, replace these sample roots with the paths printed by `pwd -P` in each checkout.

```json
{
  "projects": [
    {"root": "/work/example-one", "label": "sample-one"},
    {"root": "/work/example-two", "label": "sample-two"},
    {"root": "/work/example-three", "label": "sample-three", "never": true}
  ],
  "forbidden_words": ["sample brand", "example product"],
  "fault_runs": []
}
```

Both sender and recipient must be listed. An absent entry or `never: true` blocks all cross-project use, including existing grants. Without the operator file only private use is possible. The file is read again before provider dispatch. Protect it and the database from repository writers, providers and untrusted gates. A trusted local command with host access can edit operator state.

## Record and review

Write a JSON file such as `solution.json`. Use repository-relative file names. The compact record body is limited to 4096 bytes.

```json
{
  "problem": "The range loses its final element",
  "solution": "Use an inclusive upper bound and test a single element",
  "files": ["src/range.rs"],
  "applies": "Inclusive range selection"
}
```

Run these commands from the source checkout, or put `--root PATH` between `solution` and the action. Add uses HEAD by default. Use `--commit HASH` for another full revision or `--from-run RUN` for the tested commit of an approved run in this project. You supply the text in all cases.

```sh
metaphor-factory solution add solution.json
metaphor-factory solution list
metaphor-factory solution show "$ID"
metaphor-factory solution share "$ID" --level named --to "$OTHER_ROOT"
```

**Read the exact text and audience in the preview.** Automated checks cannot guarantee anonymity. Remove names, addresses and identifying details yourself. Factory rejects suspected secrets, email addresses, phone numbers, hosted URLs, IP addresses, absolute paths and case-insensitive matches for forbidden words. A refusal gives a category and location. Prepare a new private record if the text needs edits.

Repeat the command with the returned `confirm` digest only after review.

```sh
metaphor-factory solution share "$ID" --level named --to "$OTHER_ROOT" --confirm "$DIGEST"
```

Repeat `--to` for multiple named projects. Use `--level own` without targets for the entire group, including future members. Use `--level project` to return to private use. Each change requires a fresh preview and confirmation.

## Plans and attempts

Set `"context": {"solutions": true}` in the workflow policy. Use `plan --policy policy.json --root . --task task.md` to inspect matches. Omitting the task matches against the write paths alone. The saved run plan also includes matches. Factory ranks shared words and file extensions, breaks ties by newest record ID, and offers up to three suggestions. No model selects them.

Implementation attempts receive whole suggestions as untrusted JSON within the remaining context budget. Each includes the source label, commit and UTC date. A record shows `check` if the commit cannot be reached from HEAD or a local reference, if an imported production error points to its source run, or if the operator adds that run ID to `fault_runs`. This warning leaves the record available for review.

```sh
metaphor-factory solution withdraw "$ID"
metaphor-factory solution uses "$ID"
```

Only the source can withdraw a record or inspect its usage. Withdrawal is permanent. New attempts and resumed runs select again. Earlier plans, attempts already admitted for dispatch and previous provider inputs cannot be recalled. Usage lists the run, attempt and SHA-256 of each selected record at dispatch.
