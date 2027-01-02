# Require a person for run approvals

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
   It is the SHA-256 digest of the 65 uncompressed public key bytes, in hex. Counts include
   stored approvals for keys removed from the file. Counts alone do not establish validity.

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

Factory signs the exact bytes of one compact JSON object. The fields in order are the purpose
`metaphor-factory approval`, version 1, operation `approve-run`, run, attempt, recorded issue reference
or null, tested revision, policy digest, accepted finding IDs and severities sorted by ID, sorted skipped
gates, operator, method, key fingerprint and `signed_at` in Unix seconds. Technical plan decisions and
individual finding decisions have no separate signature.

Factory checks the returned key and signature, reads the facts again and records the approval and
proof together. It checks the stored bytes and current facts before integration, before publishing
approval or pull request evidence to the tracker and before completing the issue, including shared
tracker retries. It also checks approvals used for slice progression, rewrite removal and solution
origins. Release and deployment confirmations keep their own procedures. A production [hotfix](hotfix.md) additionally needs Touch ID. Terminal presence alone cannot approve it. The version 1 statement uses the same purpose and operation `approve-hotfix`, followed by target, incident, run, base, revision, release digest, from and to versions, configuration digest, expiry, operator, method, key and signing time. Each signature covers one deployment attempt. If the signing key leaves enrolment, approve again with a currently enrolled key. [Service recovery](service-recovery.md) uses separate statements for test rules and single steps. Production recovery always requires Touch ID.

`run audit RUN` shows each method, key, protection at approval, times and current verification result.
A failed check gives a reason. Touch ID needs a valid signature and an enrolled key even after the
requirement changes. Tracker approval comments name the method and, for a signature, the fingerprint.
The operator name is a label supplied by the caller. Touch ID does not identify which enrolled finger
was used.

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
