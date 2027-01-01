use super::{Explanation, Settings};
use crate::secret_scan::Scanner;
use serde_json::json;

#[test]
fn decoded_fields_are_scanned_and_single_line() -> anyhow::Result<()> {
    let state = tempfile::tempdir()?;
    let scanner = Scanner::new(state.path(), &[]);
    let mut report = json!({"explanation":{
        "what_changed":"Changed validation", "why":"Keep inputs consistent",
        "rejected_options":["Normalize inputs"], "how_it_can_fail":"Old inputs can fail",
        "start_reading":["src/validate.rs"]
    }});
    assert!(Explanation::parse(&report.to_string(), scanner)?.is_some());
    for invalid in [
        "line\nbreak".to_owned(),
        "a\u{202e}b".to_owned(),
        "x".repeat(513),
    ] {
        report["explanation"]["what_changed"] = json!(invalid);
        assert!(Explanation::parse(&report.to_string(), scanner)?.is_none());
    }
    report["explanation"]["what_changed"] = json!(format!("ghp_{}", "A7".repeat(16)));
    let encoded = report.to_string().replace("ghp_", "ghp\\u005f");
    assert!(matches!(
        Explanation::parse(&encoded, scanner),
        Err(crate::workflow::WorkflowError::Secret(_))
    ));
    report["explanation"]["what_changed"] = json!("Changed validation");
    report["explanation"]["rejected_options"] = json!(["one", "two", "three", "four"]);
    assert!(Explanation::parse(&report.to_string(), scanner)?.is_none());
    // Invalid bounds must not hide a secret later in the same report.
    report["explanation"]["why"] = json!("x".repeat(241));
    report["explanation"]["rejected_options"][3] = json!(format!("ghp_{}", "A7".repeat(16)));
    let encoded = report.to_string().replace("ghp_", "ghp\\u005f");
    assert!(matches!(
        Explanation::parse(&encoded, scanner),
        Err(crate::workflow::WorkflowError::Secret(_))
    ));
    Ok(())
}

#[test]
fn repair_claims_do_not_repeat_unvalidated_explanations() -> anyhow::Result<()> {
    let report = json!({"fixes":"Checked inputs", "explanation":{"why":"x".repeat(241)}});
    let claims = super::repair_claims(&report.to_string())?;
    assert_eq!(claims, r#"{"fixes":"Checked inputs"}"#);
    Ok(())
}

#[test]
fn area_and_page_paths_cannot_escape_the_repository() -> anyhow::Result<()> {
    for (path, page) in [
        ("../src", "guide.md"),
        ("src", "/guide.md"),
        ("", "guide.md"),
    ] {
        let policy: Settings = serde_json::from_value(json!({"important_areas":[
            {"label":"Validation","path":path,"page":page}
        ]}))?;
        assert!(policy.validate().is_err());
    }
    Ok(())
}
