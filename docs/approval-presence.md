# Require a person for approvals

## Set up Touch ID

On a Mac with Touch ID configured, install the two executables together. Keep the operator configuration
outside Git. Create a private directory outside **every Git repository and the Factory state directory**
for the key and enrolment files. Do not put them in a checkout, a shared worker mount or a provider's
working directory. Use regular files without hard links or symbolic links.

For example, create `approval-files` with mode 0700 beside the operator configuration. Add the
`approval` object to that configuration, keeping the existing state path and workspace settings.

```json
{
  "version": 1,
  "state_dir": "state",
  "approval": {
    "presence": "touch-id",
    "enrolment": "approval-files/keys.json",
    "key_file": "approval-files/signing.key"
  }
}
```

Relative file names resolve from the configuration directory. Factory looks for
`metaphor-factory-presence` beside its own executable. To select a different installation, set
`approval.helper` to its absolute path. Run the commands from the configuration directory or supply
`--config` with the path to the operator file.

1. Run `metaphor-factory approval status`. Check the requirement, helper, Secure Enclave and biometry.
   A null hardware result means Factory could not get a valid answer.
2. Run `metaphor-factory approval enrol` at the operator terminal. Creating the key needs no touch.
   The helper creates a new mode 0600 file containing an opaque Secure Enclave key representation.
   Factory creates a missing enrolment file with the first public entry.
3. If the enrolment already exists, Factory leaves it unchanged. Check the printed fingerprint and
   append the printed `entry` by hand to the `keys` array. The file has `format` 1. Each entry has a
   hex `public_key`, method `touch-id`, UTC date `added` and an optional `note` that defaults to empty.
   Factory rejects unknown fields.
   **The last entry selects the signing key.** It must match `key_file` because Factory includes
   its fingerprint in the message before asking the helper to sign. All entries can verify signatures.
4. Run `approval status` again. Compare the fingerprint with the one printed at enrolment.
   It is the SHA-256 digest of the 65 uncompressed public key bytes, in hex. Counts cover only
   stored run approvals, including those for removed keys, and exclude release, deployment,
   recovery and change set confirmations. Counts alone do not establish validity.

Factory reports `administrator` only when the enrolment file and every directory up to the root
belong to uid 0 and neither group nor others can write them. Otherwise it reports `account`.
For stronger protection have an administrator install the verified public file under such a
directory, readable by the operator. Keep the private key file separate. Protect the configuration
and binaries as well.

## Approve and check

Review the patch, evidence, accepted findings and skipped gates. Use the usual `run approve` or
`console approve` command. Both require terminal input and terminal error output and reject known
CI and provider markers when presence is enabled. Check the run and short revision in the Touch ID
request. **Touch only for an approval you started yourself.**

New run proofs use version 2. Touch ID signs the exact bytes of one compact JSON object.
The fields in order are the purpose `metaphor-factory approval`, version 2, operation
`approve-run`, run, attempt, recorded issue reference or null, tested revision, policy digest,
accepted finding IDs and severities sorted by ID, sorted skipped gates, `providers`, operator,
method, key fingerprint and `signed_at` in Unix seconds. Technical plan decisions and individual
finding decisions have no separate signature.

`providers` contains two lists in order.

* `attempts` includes every completed `implement` and `review` attempt in the run through
  the approved review, ordered by attempt ID. Each entry gives `attempt`, `role`, `provider`
  (registry ID), `adapter` and `model` (the requested model). Missing records give null
  for the corresponding fields.
* `switches` lists every [provider substitution](provider-fallback.md) in the run by switch ID.
  Each entry gives `role`, `from`, `to` and `reason` in that order.

Version 1 proofs remain valid under the original checks. They omit `providers`, so changes
to provider records do not invalidate them. `run audit RUN` reports `covers_providers` for
each proof, false for version 1 and true for version 2. Approvals without a proof omit this
field. `console show` and the run page flag proofs that lack provider coverage.

Factory checks the returned key and signature, reads the facts again and records the approval and
proof together. It checks the stored bytes and current facts before integration, before publishing
approval or pull request evidence to the tracker and before completing the issue, including shared
tracker retries. It also checks approvals used for slice progression, rewrite removal and solution
origins. [Service recovery](service-recovery.md) uses separate statements for test rules and
single steps. Production incident recovery always requires Touch ID.
A production [hotfix](hotfix.md) always requires Touch ID.

`run audit RUN` shows each method, key, protection at approval, times and current verification result.
A required proof that is missing or fails verification appears as `approved (not valid)` in the
console and as an `approval_invalid` stop alongside the unchanged `approved` status in JSON.
If the run still needs delivery, review it and repeat the approval command shown in the stop at the terminal.
A failed check gives a reason. Touch ID needs a valid signature and an enrolled key even after the
requirement changes. Tracker approval comments name the method and, for a signature, the fingerprint.
The operator name is a label supplied by the caller. Touch ID does not identify which enrolled finger
was used.

A [change set](change-sets.md) also requires one interactive confirmation of the full set digest or one Touch ID signature with operation `approve-change-set`, in addition to every run approval.

## Release and deployment confirmations

Configure `approval` before preparing a [release](releases.md). Each of the four actions
below needs a fresh confirmation at the operator terminal. With `touch-id`, compare the
action, repository or target, versions and first 12 digest characters on the terminal
and in the system prompt. With `terminal`, type the entire requested digest once.
Both methods store a proof. Only Touch ID signs it.

Each compact JSON statement starts with `purpose` (`metaphor-factory approval`),
`version` (1) and `operation`, in that order. The next fields depend on the action.

* `approve-release` uses `repository`, `release_version`, `tag`, `commit`, `digest`
  (prepared record) and `artifacts`. Each artifact in configuration order has
  `name` then `sha256` from the reviewed files.
* `approve-deployment`, `approve-way-back` and `settle-deployment` use `target`,
  `kind` (`test` or `production`), `environment`, `configuration` (the host binding),
  `release` (release record digest), `release_version`, `previous`, `digest`,
  `database`, `observed` and `reason`. The confirmed digest identifies the production
  approval or the pending deployment before recovery. Only way back sets `database`
  to `restore`. Only settlement sets `observed` to the running version and `reason`
  to the operator's explanation. All other uses of these last three fields are null.
  The reason appears on the terminal and stays out of the Touch ID prompt.
  For outstanding production hotfixes, the approval receipt and the single
  `approve-deployment` statement also include `hotfixes` and `expires_at`.
  These follow `reason` in the statement. Each entry lists `incident`, `run`,
  `base` and `revision`, sorted by run. Expiry is the signing time plus the
  shortest applicable `approval_seconds`. The prompt names every incident.

Both formats end with `operator`, `method`, `key` (fingerprint or null) and `signed_at`
(Unix seconds). Each operation has its own bytes. A run signature cannot authorize
publication, deployment or recovery. See [deployments](deployments.md) for the
one-use approval and the evidence retained after a manual recovery.

### Which decisions have signatures

This table assumes `approval.presence` is `touch-id`. In terminal mode the same
confirmations record unsigned statements. Production hotfixes and production
incident recovery always require Touch ID. For `deploy approve`, `back` and
`settle`, touch once or type the requested digest once in terminal mode.
Without approval settings, these commands retain their typed confirmations.
Production `deploy start` still asks for the release digest. A command without a signature may still require a terminal.

| Operation | Signed |
| --- | --- |
| Run or console approval of a tested revision | Yes, `approve-run` |
| Change set approval | Yes, `approve-change-set` |
| Release approval | Yes, `approve-release` |
| Production deployment approval | Yes, `approve-deployment` |
| Manual way back on either kind of target | Yes, `approve-way-back` |
| Manual settlement on either kind of target | Yes, `settle-deployment` |
| Standing test recovery rule or one incident plan | Yes, `allow-recovery` or `approve-recovery` |
| `deploy start` | No separate signature. Production consumes a signed deployment approval and asks for the release digest. Both kinds require an approved release. |
| Automatic way back and practice on test targets | No |
| Technical plan, finding, gate and limit decisions | No |
| Questions, instruction choices, report decisions and cancellation | No |
| `stop --all` and `start --all` (history actions `stop-all` and `start-all`) | No |
| `watch off`, recovery rule withdrawal and change set close | No |

## When the integration target moves

With [moved-target checks](moved-target.md), the proof stays tied to the **approved revision**.
The recheck records why the review still covers a different final commit. Factory verifies the proof
before comparison, after a deliverable result, before each push and when publishing to the tracker
or completing the issue. Retries check again, even with a saved receipt. Returning a held issue to
`todo` needs no proof, including when a previous return failed.

Approving again with a proof moves the run to the time of its newest approval. Run ID breaks ties
within the same second. Once an attempt has a recorded recheck, its turn is over. A new approval
does not put that attempt back in line.

## Machines without Touch ID

Set `"approval": {"presence": "terminal", "enrolment": "approval-files/keys.json"}`.
No key file or helper is needed to type the full tested revision once. Keep the public enrolment to
verify existing signatures. Terminal proofs have no signature. A successful check means their recorded
facts still agree. This method accepts either a terminal proof or a verified Touch ID signature.
Touch ID accepts only Touch ID. Both refuse unsigned approvals.

## Upgrade and recover

Back up the database before upgrading. The first write upgrades it to schema 45. Existing approvals
have no proof and appear as `unsigned`. Without an `approval` object, the original approval commands,
JSON and tracker comment format continue to work. An unsigned tracker comment has no method or
fingerprint. Enabling a requirement means repeating any unsigned approval still needed for delivery.
A stored signature always needs its enrolment. Removing the configuration cannot make that signature
pass as unsigned.

A lost or damaged key file, a changed set of enrolled fingers or a reset Mac can make the key
unusable. Choose a **new** key file, run `approval enrol`, check the fingerprint and add the entry
as above. Decide whether to retain the old public entry. Keeping it permits verification without
the old private file. Removing it makes those signatures unverifiable. Review and approve pending,
unintegrated work again. A fresh approval replaces the proof for that run and attempt. Neither
enrolment command overwrites an existing file.

## Limits

`approval status` and `run audit` can only show what the local files say. Factory determines the
current `administrator` level from file and directory ownership and permissions at the time of
the check. The audit shows the protection level recorded with each proof.

This does not protect against a machine administrator. A program running as the operator can edit
the local database, which is why Factory checks proofs again when using them. It can replace Factory
or its helper, change the configuration to allow new unsigned approvals, or substitute an
account-protected enrolment. The fingerprint in proofs and tracker comments makes a key change
visible. An administrator-protected enrolment prevents the account from replacing that file.
Replacing the helper alone cannot produce a valid signature for an existing trusted key without
using that key. Deleting the private file stops new signatures and forges nothing.

Another program can start its own prompt with any reason text. A program can also imitate a terminal,
so terminal mode stops only plain scripts and mistakes. The verified Codex sandbox checks access to
existing approval files. Isolated gates receive their configured mounts. There is no general file
deny list for native gates or unsandboxed provider processes running under the operator account.
Keep approval files out of all shared inputs and use isolation for untrusted work.

## Manual check of release and deployment on the Mac

Automation has not tested real Touch ID for these four actions. Use an isolated,
disposable stack with disposable data and credentials. Configure it as a production
target with `way_back` set to `propose`. Use a test repository and a check that fails
only on the new version. Configure Touch ID and enrol a key before preparing.

1. Run `release prepare`, inspect `release show` and run `release approve` with
   the digest and operator. Cancel once and check that no approval appeared.
   Retry, touch once and check the method, fingerprint and verification. Publish
   only to the disposable repository and check `release verify`.
2. Run `deploy approve` for that release with the operator. Expect a new touch.
   Check `deploy show`. Run `deploy start` and type the release digest. Expect
   no touch at start and a proposed return after the failed check.
3. Run `deploy back` with the proposed digest and operator. Check the database
   restore warning before touching. Check the restored version and both proofs
   in `deploy show`. A second start must require a new deployment approval.
4. Approve and start again. Resolve the failed deployment manually, check data
   and service health, then run `deploy settle` with the current digest, operator
   and reason. Check the unchanged-stack message and touch once. Verify the
   settlement proof and confirm that the stack history did not change.

## Manual check on the Mac

From the source tree, build the helper with
`scripts/build-presence-helper.sh "$FACTORY_INSTALL/bin/metaphor-factory-presence"`.
Use a disposable reviewed run and the configuration above. Set `RUN` and `REVISION` to its run
number and full tested revision. Run these commands in the operator's terminal.

```sh
metaphor-factory approval status
metaphor-factory approval enrol
metaphor-factory approval status
metaphor-factory run approve "$RUN" --revision "$REVISION" --operator owner
metaphor-factory run approve "$RUN" --revision "$REVISION" --operator owner </dev/null
metaphor-factory run audit "$RUN"
```

Confirm the first approval with a touch. The redirected invocation should refuse before asking for
a touch. Check for one verified `touch-id` approval with the expected fingerprint.

The owner can also run the ignored `host_one_touch` test from the source tree. It creates a
temporary key, asks for one touch and verifies the signature in Rust.

```sh
FACTORY_REAL_PRESENCE_HELPER="$FACTORY_INSTALL/bin/metaphor-factory-presence" \
  cargo test --locked --offline --lib presence::tests::host_one_touch -- --ignored --exact
```

We have not yet observed what the helper reports if the person cancels, uses a wrong finger or
does not answer. We also have not observed whether the prompt closes when Factory stops the
helper after 120 seconds. Factory treats these failures as “not confirmed” and records no approval.
