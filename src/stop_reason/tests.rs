use super::{Reason, Scanner, WorkflowError, gate};
use crate::{
    provider::ProviderError, secret_scan::ScanError, store::StoreError, supervisor::ExecutionError,
    workflow::Policy,
};

fn reason(error: &WorkflowError) -> String {
    Reason::error(error, Scanner::default(), None)
        .unwrap()
        .sentence
}

#[test]
fn gate_summaries_use_only_known_names_and_factory_messages() -> anyhow::Result<()> {
    let policy = Policy::decode(
        br#"{"version":1,"attempts":1,"timeout_seconds":5,"write_paths":["src"],
        "gates":[{"name":"tests","operation":{"kind":"native","program":"true","args":[]}},
        {"name":"tests (full)","operation":{"kind":"native","program":"true","args":[]}}]}"#,
    )?;
    for (message, expected) in [
        ("tests".into(), "The gate \"tests\" did not pass."),
        (
            "tests (full) (failed): private-marker".into(),
            "The gate \"tests (full)\" did not pass.",
        ),
        (
            "tests: private-marker".into(),
            "The gate \"tests\" did not pass.",
        ),
        (
            "tests-extra: private-marker".into(),
            "A mandatory quality gate did not pass.",
        ),
        (
            "hidden: private-marker".into(),
            "The gate \"hidden\" did not pass.",
        ),
        (
            "tests (unreliable results on repeat)".into(),
            "inconsistent results",
        ),
        (
            "tests (existing failure on base (pass/fail only))".into(),
            "also failed on the base",
        ),
        (format!("tests{}", gate::BASELINE), "failed on the base"),
        (format!("tests{}", gate::REPEATED), "unchanged diff"),
        (format!("tests{}", gate::WORKER), "baseline worker"),
        (
            format!("{}private-marker", gate::UNPROVEN),
            "fault was not proven",
        ),
        (gate::REVERTED.into(), "reverted the entire task"),
        (
            format!("{}private-marker", gate::CHAOS),
            "required chaos gate",
        ),
        (
            format!("{}tests/check.rs", gate::PROTECTED),
            "tests/check.rs",
        ),
        (format!("{}checks.sh", gate::CHECK), "checks.sh"),
    ] {
        let error = WorkflowError::GateHeld(message);
        let saved = Reason::error(&error, Scanner::default(), Some(&policy)).unwrap();
        assert!(saved.sentence.contains(expected), "{}", saved.sentence);
        assert!(!saved.sentence.contains("private-marker"));
    }
    Ok(())
}

#[test]
fn scan_location_excludes_the_fingerprint_and_is_checked_again() {
    let found = |file: &str| {
        WorkflowError::Secret(ScanError::Found {
            file: file.into(),
            line: 12,
            rule: "github-token",
            fingerprint: "private-marker".into(),
        })
    };
    assert_eq!(
        reason(&found("src/a.rs")),
        "The secret scan found a possible secret in src/a.rs:12 (rule github-token)."
    );
    assert!(reason(&found("bad\nfile")).contains("withheld"));
    assert!(reason(&found(&format!("ghp_{}", "A7".repeat(16)))).contains("withheld"));
    assert!(reason(&WorkflowError::Secret(ScanError::Key)).contains("fingerprint"));
}

#[test]
fn unreadable_limit_comment_points_to_the_console() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = crate::store::Store::open_for_write(&dir.path().join("state"))?;
    let task = crate::run::TaskRef::new("fixture".into(), 1.try_into()?)?;
    let run = store.register(task)?.id;
    store.record_limit_hold(run, "/example/local")?;
    let action = store.failure_action("provider_limit", &store.run(run)?.task, run)?;
    assert!(action.contains("Factory cannot tell which command lifts this limit"));
    assert!(action.contains("console show 1"));
    assert!(action.contains("keeps the current limits"));
    assert!(!action.contains("confirm"));
    assert!(!action.contains("release-limit") && !action.contains("/example/local"));
    Ok(())
}

#[test]
fn provider_summaries_keep_the_kind_without_the_diagnostic() {
    for (cause, detail) in [
        (
            ProviderError::Unavailable {
                name: "private-marker",
                source: std::io::Error::other("private-marker"),
            },
            "start",
        ),
        (ProviderError::ProbeFailed("private-marker"), "identify"),
        (ProviderError::AuthenticationUnavailable, "sign-in"),
        (ProviderError::ConnectionLost, "connection"),
        (
            ProviderError::Compatibility {
                provider: "private-marker".into(),
                model: "private-marker".into(),
                reason: "connection lost",
            },
            "connection",
        ),
        (
            ProviderError::ModelUnavailable {
                provider: "private-marker".into(),
                model: "private-marker".into(),
            },
            "model",
        ),
        (
            ProviderError::VersionChanged {
                provider: "private-marker".into(),
                accepted: String::new(),
                current: String::new(),
            },
            "version",
        ),
        (ProviderError::InvalidField("private-marker"), "format"),
    ] {
        let text = reason(&WorkflowError::ProviderCompatibility(
            ExecutionError::Protocol(cause),
        ));
        assert!(
            text.contains(detail) && !text.contains("private-marker"),
            "{text}"
        );
    }
    let lost = WorkflowError::Exhausted(StoreError::Execution(ExecutionError::Protocol(
        ProviderError::ConnectionLost,
    )));
    assert!(reason(&lost).contains("connection"));
    for (cause, kind) in [
        (ExecutionError::TimedOut, "time limit"),
        (ExecutionError::Protocol(ProviderError::Failed), "failed"),
    ] {
        let text = reason(&WorkflowError::Exhausted(StoreError::Execution(cause)));
        assert!(
            text.contains(kind) && text.contains("retry budget"),
            "{text}"
        );
    }
}

#[test]
fn role_and_confirmation_failures_offer_specific_actions() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = crate::store::Store::open_for_write(&dir.path().join("state"))?;
    let task = crate::run::TaskRef::new("fixture".into(), 1.try_into()?)?;
    let run = "1".parse()?;
    for (error, code, detail, action) in [
        (
            WorkflowError::FallbackProfile("planning"),
            "fallback_profile",
            "planning",
            "providers.fallback",
        ),
        (
            WorkflowError::Approval(crate::approval::ApprovalError::Presence(
                crate::presence::Refused("private-marker").into(),
            )),
            "approval_refused",
            "declined",
            "terminal",
        ),
        (
            WorkflowError::Dit(crate::dit::DitError::Presence(anyhow::anyhow!(
                "private-marker"
            ))),
            "approval_missing",
            "missing",
            "terminal",
        ),
    ] {
        let summary = Reason::error(&error, Scanner::default(), None).unwrap();
        assert_eq!(summary.code, code);
        assert!(summary.sentence.contains(detail));
        assert!(!summary.sentence.contains("private-marker"));
        let next = store.failure_action(code, &task, run)?;
        assert!(next.contains(action));
        assert_eq!(next.contains("run register"), code == "fallback_profile");
    }
    assert!(Reason::error(&WorkflowError::ProviderSwitched, Scanner::default(), None).is_none());
    Ok(())
}

#[test]
fn repair_summary_prefers_matching_anchors_and_fits_the_stop() {
    use crate::review::{RecordedFinding, ReportedFinding, Severity};
    use std::path::Path;
    let finding = |path: &str, anchored: bool| {
        RecordedFinding::from_report(
            ReportedFinding {
                file: Some(path.into()),
                line: Some(35),
                severity: Severity::Nit,
                summary: "markerword".into(),
                category: "logic".into(),
                failure_scenario: "markerword".into(),
                suggested_fix: "markerword".into(),
            },
            |_| anchored,
        )
    };
    let path = "tests/text.rs";
    let matching = finding(path, true);
    let other = finding("src/other.rs", true);
    let summary = |file: &str, rows: &[&RecordedFinding]| {
        reason(&WorkflowError::GateHeld(gate::repair(
            gate::RepairFile::Added,
            Path::new(file),
            None,
            false,
            rows.iter().copied(),
        )))
    };
    let text = summary(path, &[&other, &matching]);
    assert!(
        text.ends_with(&format!(
            "finding {} (nit, tests/text.rs:35) and 1 more.",
            &matching.id[..16]
        )),
        "{text}"
    );
    assert!(!text.contains("markerword"));
    let text = summary(path, &[&finding("unverified.rs", false)]);
    assert!(text.contains("(nit)") && !text.contains("unverified.rs"));
    let long = format!("tests/{}text.rs", "example/".repeat(40));
    let text = summary(path, &[&finding(&long, true)]);
    assert!(text.contains(path) && !text.contains("finding"));
    let text = summary(&long, &[&matching]);
    assert!(
        text.contains("after the review") && text.contains("text.rs") && text.len() <= 300,
        "{text}"
    );
}

#[test]
fn administrator_problem_is_not_a_declined_touch() {
    let policy = crate::history::Refused::Policy("administrator requirement".into());
    let error = WorkflowError::Approval(crate::approval::ApprovalError::Presence(policy.into()));
    let reason = Reason::classify(&error, None).unwrap();
    assert_eq!(reason.code, "policy");
    assert_eq!(reason.sentence, "administrator requirement");
}
