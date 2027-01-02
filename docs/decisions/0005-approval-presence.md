# 0005 · Verify run approvals with a Touch ID key

Accepted on 2027-01-02.

## Decision

An operator can require Touch ID for run approvals. A small macOS helper asks the Secure Enclave to sign
Factory's statement with a P-256 key protected by the current set of fingerprints. The helper stores the
opaque key representation in an operator file. Factory verifies each signature against a separately
enrolled public key, both when recording the approval and before acting on it.
Factory verifies signatures with the pure Rust `p256` crate, adding one direct dependency and its
indirect dependencies, including `subtle`, whose BSD-3-Clause licence required expanding the
licence allow list.

## Reason

A caller can supply any operator name. A yes or no answer from LocalAuthentication alone could be
skipped or faked by another program under the same account and would leave nothing to verify later.
Creating a permanent Secure Enclave key in the keychain returned OSStatus -34018 in the standalone
helper experiment. CryptoKit could create and reopen the file representation without entitlements.

## Consequences

Keep the key and enrolment files outside Git and Factory state. Retain old public entries to check
historical signatures. A terminal confirmation is available on machines without Touch ID and offers
weaker protection. A hardware key could be added as a second signing method later. See
[operator setup and recovery](../approval-presence.md).
