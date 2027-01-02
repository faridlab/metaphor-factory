pub(super) const TABLE: &[(&str, &str)] = &[
    (
        "approval-required",
        "The proposed step needs your approval.",
    ),
    (
        "approval-expired",
        "The approval expired or no longer verifies.",
    ),
    (
        "owner-approved",
        "The owner approved this plan for one use.",
    ),
    ("started", "Factory recorded the start of the step."),
    (
        "awaiting-measurements",
        "The command succeeded. Factory is waiting for healthy readings.",
    ),
    (
        "confirmed",
        "The watcher measured recovery and Factory verified the stack.",
    ),
    (
        "rollout-stage",
        "A staged deployment needs a person to review the traffic and decide.",
    ),
    (
        "deployment-active",
        "The target lease is busy or an Orcargo attempt is unfinished.",
    ),
    (
        "orcargo-busy",
        "The shared Orcargo lease was still busy at the deadline.",
    ),
    (
        "emergency-stop",
        "The emergency stop ended recovery for this incident.",
    ),
    (
        "held",
        "The stack is on hold or Factory could not check the hold.",
    ),
    (
        "state-unknown",
        "Factory could not verify the stack state or service versions.",
    ),
    (
        "changed-outside",
        "The stack changed unexpectedly or the last Orcargo attempt failed.",
    ),
    (
        "configuration-changed",
        "The configuration no longer matches the recorded settings.",
    ),
    (
        "version-changed",
        "The running version differs from the released version.",
    ),
    (
        "previous-unverified",
        "Factory could not verify the previous version against the stack history.",
    ),
    ("migration", "The release changed migration files."),
    (
        "migration-unknown",
        "Factory could not prove that migrations are unchanged from the previous version.",
    ),
    (
        "unclear-cause",
        "The measurements and deployment record do not support a safe step.",
    ),
    ("changed", "The plan or its supporting evidence changed."),
    (
        "restart-failed",
        "The restart program did not complete successfully.",
    ),
    (
        "rollback-failed",
        "Factory could not complete and prove the rollback.",
    ),
    (
        "watch-stopped",
        "The watcher was asked to stop before the command ran.",
    ),
    (
        "outcome-unknown",
        "The watcher stopped before it could record the outcome.",
    ),
    (
        "receipt-unresolved",
        "Factory could not confirm the restored deployment.",
    ),
    (
        "not-recovered",
        "The watcher did not measure recovery in time.",
    ),
    (
        "failed-again",
        "The service failed again during the same incident.",
    ),
    (
        "recovered-first",
        "The service recovered before a step ran. Nothing was done.",
    ),
    (
        "incident-closed",
        "Monitoring ended or the incident closed before recovery completed.",
    ),
];

pub(crate) fn message(reason: &str) -> &'static str {
    TABLE
        .iter()
        .find_map(|&(code, text)| (reason == code).then_some(text))
        .unwrap_or("Unknown recovery reason. Check the protected history.")
}
