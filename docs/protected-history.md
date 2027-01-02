# Protected history

Factory keeps one chain for the whole run database. Use it to check the order and integrity of sensitive actions across projects. [Run audit](local-audit.md) still describes a single run. Its output is unchanged.

## Check a database

```sh
metaphor-factory audit verify
metaphor-factory audit verify --reference "$REFERENCE"
metaphor-factory audit export > history.jsonl
```

An approval or pull request comment ends with ` History SEQ:HASH.` Copy just the decimal number, colon and 64 lowercase hex digits into `REFERENCE`. Use a tracker copy you trust independently of the run database. Repeat `--reference` to compare several comments. Factory adds this suffix to the existing comment. Local and shared tracker retries recognize an exact trimmed line with or without this suffix. They leave an old reference in place. A retry also recognizes an approval comment posted before local paths were hidden.

Verification reads a single snapshot and prints JSON. Check `state`, `entries`, `newest` (sequence and hash), `first_wrong` (sequence and problem), `unfinished`, `unwritten_refusals` and `removed_details`. The `not_detected` field explains the limit of the check.

| Exit | Meaning |
| --- | --- |
| 0 | `intact`. All links, documents, removals and supplied references agree. |
| 3 | `changed` identifies the first inconsistent sequence. A gap names the missing number. `cut` means the chain ends before a supplied reference. |
| 1 | The check could not run. Check the database, schema and reference format. |

Both commands open read-only. A database from before schema 48 needs a normal writing command to upgrade. The migration starts the chain in the schema transaction. The reason is `new-database` for a fresh file and `earlier-actions-not-covered` for an existing one. Earlier actions are never inferred from surviving rows.

An ordinary edit breaks the edited row's hash. If someone changes a row and recomputes just that hash, the next row's link exposes the change. Without a reference, removing the end of a nonempty chain can go undetected. A reference covers the prefix through its sequence. Keep a recent one outside the account that runs Factory. Anyone controlling that account can drop the SQLite triggers, edit or replace the file and rebuild the entire chain. Only an independent reference can expose a consistent rewrite of that prefix. Someone who controls both copies can change both. The check makes no claim about the machine, clock or identity of the caller. An operator name supplied with `--operator` is a claim. See [signed approvals](approval-presence.md) for separate verification.

## After a damaged history

1. Pause work and keep a copy of the affected database. Use the [recovery procedure](recovery.md) to take a consistent SQLite backup. Preserve tracker comments and any release or deployment receipts separately.
2. Run `audit verify` on the copy with `--reference SEQ:HASH` for each trusted tracker reference. Save the result, including `first_wrong` and any unfinished actions.
3. Check backups in separate state directories. Compare each with references from the period it covers. A reference newer than the backup can legitimately report `cut`. Compare the missing interval with Git, the tracker and external receipts.
4. Restore the newest intact backup with workers stopped. Verify it again and reconcile later actions before resuming. If no trusted backup survives, keep the evidence and investigate before authorizing more work.

Before appending, Factory checks the first and last entries. An empty chain, missing start or invalid endpoint blocks the append. The emergency stop still works. A clean cut that leaves a valid last entry needs an outside reference to detect. If only a middle entry is damaged, new entries can still append. Verification continues to report the first inconsistency. Factory never repairs or resets the chain automatically. Rebuilding the hashes would hide the break and could make altered evidence look trustworthy.

## Coverage

For production hotfixes, a single Touch ID signature covers `hotfixes` (incident, run, base and revision in run order) and `expires_at` (signing time plus the shortest approval lifetime). At start the operator types the release digest. Factory spends all grants together before moving the approval file and starting backup.

Database decisions and their entries commit or roll back together. Identical retries of a finding or an approval without a new proof add no decision. External operations commit `started` first. If that write fails, the operation cannot proceed. Each attempt then records `succeeded` or `failed`. A retry has its own pair. A start without a matching result appears as **result unknown**. Check the external system and its receipts before retrying. An unknown result alone leaves the chain intact.

| Action codes | What Factory records |
| --- | --- |
| `hotfix-start`, `hotfix-deployment`, `hotfix-result` | Factory records registration, spending a production signature before backup and observed outcomes. |
| `workspace-add`, `workspace-remove`, `space-add`, `space-remove`, `space-move`, `space-connect`, `space-disconnect` | Each [registry change](workspaces.md) commits with one entry. The operator, names, target, folders, connection reason, sharing choice and move confirmations stay in private details as applicable. A `space-remove` entry also records the workspace name’s digest and the checkout identity. |
| `hotfix-approval`, `hotfix-cancel` | Each covered run links to the same deployment signature. Cancellation records the operator’s reason. |
| `hotfix-main` | Factory records target evidence. An operator records a manual resolution and reason. |
| `history-started` | Start of coverage |
| `policy-change`, `configuration-change`, `enrolment-change` | First observed digest and subsequent changes at direct, queued and resumed execution. Policy comparison uses the workspace and project. Configuration and approval enrolment are compared per file using a short SHA-256 identifier for the path. An unavailable configured enrolment file has a distinct marker. The policy digest covers the whole file, including sensitive variables allowed for a gate. |
| `finding-dismissed` | Factory removed a blocker after checking citations. The entry records the revision and policy. The reason and evidence stay private. |
| `finding`, `technical-plan`, `instruction-decision`, `owner-answer` | Acceptance or rejection of a finding, plan approval or rejection, instruction choice and answer to a batch of questions |
| `provider-switch` | Automatic change to an approved [substitute provider](provider-fallback.md), committed with the switch itself. The reason is public. The role and both provider names are private details. A switch of both roles adds two entries. |
| `overlap-exception`, `priority-override`, `out-of-order` | Permission to overlap reviewed work, dispatch despite the decision limit or deliver ahead of an earlier approval |
| `report-decision`, `report-answer`, `removal-approval` | Architecture decision, product answers and approval, rewrite list approval and authorization of a removal run |
| `run-approval`, `approval-key` | Reviewed revision, policy and private attribution including method, key and statement digest when available. Key creation has its own result. |
| `local-branch`, `branch-push`, `target-push`, `pull-request` | Delivery steps including retries that find the revision already present |
| `tracker-comment`, `tracker-complete`, `tracker-return` | Approval and integration publication, completion and returning an issue to the queue, including held results |
| `cancel`, `recover`, `resume-confirmed` | Cancellation request, recovery and takeover with `--confirmed-stopped`. Recovery can also stop external workers. |
| `limit-raise`, `limit-release` | Provider budget increase and release of a provider hold |
| `limit-continue`, `limit-restart` | After a limit is lifted, Factory records the commit it continues from or the reason it starts again. The reason stays in private details. |
| `queue-stop`, `queue-start`, `queue-pause`, `queue-resume`, `queue-wait`, `series-stop` | Dispatch switch, individual holds, owner waits and ending a slice series |
| `stop-all`, `start-all` | Emergency stop and confirmed restart |
| `recovery-rule`, `recovery-approval` | Operator approval and withdrawal of test rules and individual [service recovery](service-recovery.md) approvals. Withdrawal has reason `withdrawn`. |
| `recovery-proposal`, `recovery-restart`, `recovery-rollback`, `recovery-result` | Factory proposals, paired starts and results, then measurement confirmation or a fixed stop reason. The deployment target carries the plan digest when available. An interrupted start remains unknown. |
| `watch-off` | Switching off a stopped [service watcher](watching.md), which silences its alarm and closes open incidents. The reason is a private detail. Readings, incidents and their tickets stay in their own records. |
| `change-set-approval` | Set name, digest and private approval details. Failed confirmations use this code. Delivery refusals use `integrate`. |
| `release-approval` | Approval of a prepared release |
| `deployment-approval`, `deployment-start`, `deployment-widen`, `deployment-back`, `deployment-settle`, `deployment-practise`, `deployment-reconcile` | Deployment operations and a single reconciliation entry when inspection changes the saved receipt digest. Repeated `deploy show` calls with the same receipt add nothing. Private results hold the receipt digest and returned state. A `staged` result counts as success for start and widening. A failed practice, proposed return or rollback of a requested start or widening counts as failure. Keep the original release and deployment receipts. |
| `solution-share`, `solution-withdraw` | Confirmed audience change and withdrawal |
| `clean`, `details-removed` | File removal with a count of paths, and one record per batch of expired documents |

Release approval, production deployment approval, widening, manual way back and settlement
record a start only after confirmation. The private start details include the
operator when supplied. With operator presence configured, private result details
include the confirmation method and key fingerprint (null for terminal input).
Production start reports the confirmation it consumed. The chain stores no
signature bytes. Keep the proof files with the receipts and use `release show`
or `deploy show` to check them against the current enrolment.

An emergency stop writes the flag first and attempts worker cleanup before accessing history. It tries to record the stop even when cleanup reports an error. A locked database cannot delay worker shutdown. A manual stop warns if history cannot be written, including before a database exists. Automatic stops can occur within another transaction. Factory records a missing stop when it next sees the flag at execution or confirmed restart. Only the confirmed restart records the start and then clears the flag. A queue start cannot clear it.

Ordinary registration, claim maintenance, provider calls, gates and review progress remain in the run records outside the chain. Each new dismissal adds one chain entry in the review transaction. Carrying it forward adds none. Reports, previews, weekly checks, release preparation and verification have separate evidence. Stop reasons are run records too, because they grant no authority. Viewing a record, previewing a share or cleanup, and listing deployments due for practice grant no authority. These operations do not add chain entries. The chain does not monitor file edits between runs, direct tracker or Git changes, or actions outside Factory.

## Refusals and failures

After a sensitive command fails and its transaction closes, Factory tries to record a separate entry. A refusal, including a missing terminal, declined touch or mismatched confirmation, uses `refused` and a fixed reason. Other errors use `failed` and `command-error`. An unapproved delivery is an `integrate` refusal. Release and deployment evidence checks precede `started`, so a wrong digest uses only the refusal budget. Ordinary `run execute` failures stay in the run records. Error messages never enter the chain. A recording failure warns on standard error and preserves the original command error.

At most ten such entries per action fit in a rolling 24 hours. Further attempts increment an **unprotected** counter with a first-seen time. Verification shows outstanding counts. The next accepted operation for that action, or a refusal after room opens, first writes `refusals:COUNT` with reason `limit-reached` and clears the counter atomically. A failed outcome paired with a start is exempt.

An unreadable command line or configuration, a missing or old database, a locked, full or read-only disk, or a killed process can leave no refusal record. The refusal logger never creates or migrates a database. A crash after an outside effect may leave only its start.

## Export and exact bytes

Each JSON line contains only `seq`, `at`, `actor`, `action`, `target`, `decision`, `reason`, `policy`, `details`, `previous` and `hash`. The actor is `operator` or `factory`. Decisions are `recorded`, `started`, `succeeded`, `failed`, `approved`, `accepted`, `rejected` or `refused`. Action and reason are fixed codes. Targets use typed parts such as `run:12`, a revision after `@`, or a deployment identifier. Identifier components outside `[A-Za-z0-9._-]{1,64}` or flagged as secrets become `sha256-` followed by the first 12 lowercase hex digits of their SHA-256. Names, free text, private documents, prompts and filesystem paths are excluded. Treat stable identifiers and hashes as correlatable metadata.

The target for `space-remove` is `space:<digest>:<identity>`. The digest is the full SHA-256 of the registered workspace name in lowercase hexadecimal. The digest and checkout identity remain in the export after private details expire. Factory uses the target and entry time to keep earlier calls in the [workspace budget](workspaces.md#set-a-shared-workspace-limit). Older entries with target `registry` require the private document for this lookup.

To check an export, begin at sequence 1 with 64 zero digits as the expected previous hash. Require consecutive sequences and compare each `previous` to the expected value. Encode this array as compact UTF-8 JSON, substituting the field values in order.

```text
["metaphor-factory history",1,seq,at,actor,action,target,decision,reason,policy,details,previous]
```

Use decimal integers for sequence and Unix seconds. Use JSON strings for the ASCII fields and literal `null` for missing digests. Include no spaces between elements, BOM or trailing newline. Compute SHA-256, compare its lowercase hex to `hash`, then use that hash for the next link. Compare outside references at their own sequence. The export can check links but cannot check private documents.

For example, this first entry hashes to `4375abd4451d6c50e236737c32c1101ed0c9574ed6a90bff0057ac4ed3ef7c2c`.

```sh
printf '%s' '["metaphor-factory history",1,1,1700000000,"factory","history-started","factory","recorded","new-database",null,null,"0000000000000000000000000000000000000000000000000000000000000000"]' | shasum -a 256
```

## Private details and retention

The `details` field normally holds the SHA-256 of a private JSON document with 16 random bytes of salt. The salt disappears with the document, making short removed text hard to guess. Factory scans documents for secrets and omits suspect text with a note. Protect the database and backups separately. The chain does not encrypt them.

After removal, the chain still shows that an operator approved a run, the time, the run ID, the approved revision and the policy digest. The private operator name, approval method, key identifier, statement digest and reason are gone from history. Separate approval proofs and other records may still contain them.

Retention is off by default. An operator can add this setting to the configuration.

```json
{
  "history": {
    "details_days": 90,
    "projects": { "example/library": 14 }
  }
}
```

The exact `workspace/project` override wins. The default covers other projects and actions without a known project. Without a default, unmatched documents stay. Zero days selects documents immediately. Run `clean` to preview the count in `history_details` and `clean --apply` to remove eligible documents. Omitting the setting leaves the existing cleanup output unchanged.

Factory keeps all entries. A removal transaction appends `details-removed`, clears each selected document and links its row to the removal sequence through `removed_by`. This entry's `details` digest covers the compact JSON array of the removed sequence numbers in ascending order, for example `[2,5,9]`. Verification rebuilds the list and checks its digest, the later removal link and every surviving document. Removal does not erase the original run evidence, tracker comments, receipts, database backups or other copies.
