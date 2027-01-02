# 0007 · Let an administrator set the minimum for approvals

Accepted on 2027-01-02.

## Decision

Read one optional, root-owned requirement when loading the operator configuration.
Use `/Library/Application Support/metaphor-factory/approval-requirement.json` on macOS
and `/etc/metaphor-factory/approval-requirement.json` on other Unix systems. Require
Touch ID or at least terminal confirmation and allow the administrator to pin the
public enrolment. Check ownership and write access from the root folder to each file.
On macOS check ACL entries too and match the names back to the open files.

## Reason

A program running as the operator can remove the approval section or point to a key
it controls. An audit record alone cannot stop delivery. A fixed system path keeps
the minimum independent of the selected configuration and environment. On macOS
`/etc` is a link and a public file in `/private/etc` can be read by the minimal
Codex sandbox. Keeping the pinned file in Application Support preserves the sandbox
check. Other Unix systems use the normal system configuration directory.

## Consequences

An absent requirement preserves existing behaviour. A damaged requirement or a
weaker configuration blocks new decisions and use of stored approvals while keeping
inspection, stopping, cancellation and rule withdrawal available. A policy failure
is distinct from a person declining a prompt. Installation and key changes remain
manual. The protection depends on trusted executables, storage and the system view
of the files. See [setup, checks and limits](../approval-presence.md#put-the-requirement-out-of-reach-of-your-account).
