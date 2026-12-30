use super::{GateOutcome, OrcargoCommand, orcargo_result};

#[test]
fn orcargo_requires_current_named_evidence() {
    let report = br#"{
        "format":1,"command":"status","environment":"fixture","outcome":"unknown",
        "services":[{"service":"web","outcome":"ok"}],
        "findings":[{"label":"optional backup","outcome":"unknown"}]
    }"#;
    let required = ["web".to_owned()];
    let test = |code, target, mandatory: &[String]| {
        orcargo_result(code, report, OrcargoCommand::Status, target, mandatory).0
    };
    assert!(test(Some(0), "fixture", &required) == GateOutcome::Passed);
    assert!(test(Some(0), "fixture", &[]) == GateOutcome::Unavailable);
    assert!(test(Some(0), "fixture", &["missing".to_owned()]) == GateOutcome::Unavailable);
    assert!(test(Some(0), "production", &required) == GateOutcome::Unavailable);
    assert!(test(Some(1), "fixture", &required) == GateOutcome::Failed);
    assert!(test(Some(2), "fixture", &required) == GateOutcome::Unavailable);
}
