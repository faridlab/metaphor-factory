use std::time::{Duration, Instant};

use super::{Exception, Scanner, end_day};

#[test]
fn findings_only_identify_the_location_rule_and_fingerprint() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let scanner = Scanner::new(directory.path(), &[]);
    for (prefix, rule) in [
        ("ghp_", "provider"),
        ("github_pat_", "provider"),
        ("sk-proj-", "provider"),
        ("xoxb-", "provider"),
        ("AKIA", "provider"),
        ("metaphor_live_", "product"),
        ("reelay_test_", "product"),
        ("PRODUCT_API_KEY=", "credential"),
        ("Authorization: Bearer ", "bearer"),
    ] {
        let suffix = "A7".repeat(16);
        let value = format!("{prefix}{suffix}");
        let patch = format!(
            "--- a/example.rs\n+++ b/example.rs\n@@ -7,2 +7,2 @@\n context\n-old\n+{value}"
        );
        let error = scanner.patch(&patch).unwrap_err();
        for message in [error.to_string(), format!("{error:?}")] {
            assert!(!message.contains(&suffix));
            assert!(message.contains("example.rs") && message.contains(rule));
        }
        assert!(error.to_string().contains("example.rs:8"));
    }
    scanner.check("notes", "Asia Pacific and metaphor_factory")?;
    scanner.check("notes", "bearer credentials and client_secret: String")?;
    scanner.check("source", "let api_key = std::env::var(name);")?;
    scanner.check("notes", &format!("{}short", "ghp_"))?;
    Ok(())
}

#[test]
fn exceptions_are_local_exact_and_time_limited() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let scanner = Scanner::new(directory.path(), &[]);
    let value = format!("METAPHOR_TOKEN={}", "test-value-7");
    let finding = scanner.check("fixture", &value).unwrap_err();
    assert!(!format!("{finding:?}").contains("test-value-7"));
    let super::ScanError::Found { fingerprint, .. } = finding else {
        anyhow::bail!("expected a credential finding");
    };
    assert_eq!(fingerprint.len(), 64);
    let mut exceptions = [Exception {
        fingerprint,
        reason: "Published example from the test suite".into(),
        expires: "2099-01-01".into(),
    }];
    let allowed = Scanner::new(directory.path(), &exceptions);
    allowed.check("other", &value)?;
    let second = format!("{}{}", "ghp_", "B".repeat(36));
    assert!(
        allowed
            .check("other", &format!("{value} {second}"))
            .is_err()
    );
    assert!(allowed.check("other", &format!("{value}x")).is_err());
    let separate = tempfile::tempdir()?;
    assert!(
        Scanner::new(separate.path(), &exceptions)
            .check("other", &value)
            .is_err()
    );
    "2000-02-29".clone_into(&mut exceptions[0].expires);
    let expired = Scanner::new(directory.path(), &exceptions);
    assert_eq!(
        expired.check("other", &value).unwrap_err().to_string(),
        scanner.check("other", &value).unwrap_err().to_string()
    );
    assert_eq!(end_day("1970-01-01"), Some(0));
    assert_eq!(end_day("2000-02-29"), Some(11016));
    assert_eq!(end_day("2100-02-29"), None);
    assert_eq!(end_day("2027-02-30"), None);
    Ok(())
}

#[test]
fn scans_the_last_line_of_a_quarter_megabyte_patch_in_two_seconds() {
    let mut patch = String::from("+++ b/main.rs\n@@ -0,0 +1,9000 @@\n");
    let tail = format!("\n+{}{}", "ghp_", "C".repeat(36));
    patch.push_str(&"+let example = some_function();\n".repeat(9000));
    patch.truncate(256 * 1024 - tail.len());
    patch.push_str(&tail);
    let start = Instant::now();
    assert!(Scanner::default().patch(&patch).is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn gate_output_stops_before_storage_even_when_the_redactor_would_hide_it() {
    use crate::gate_diagnostics::{GateCheck, StdoutKind};
    let mut command = std::process::Command::new("sh");
    command.args([
        "-c",
        "printf 'ok\\n%s%s' 'ghp_' '012345678901234567890123456789012345' >&2",
    ]);
    let mut check = GateCheck::run(
        command,
        StdoutKind::Diagnostic,
        Duration::from_secs(120),
        &std::sync::atomic::AtomicBool::new(false),
        Scanner::default(),
    );
    let error = check.diagnostics().unwrap_err();
    assert!(error.to_string().contains("stderr:2"));
    assert!(!format!("{error:?}").contains("012345"));
}

#[test]
fn policy_rejects_incomplete_ambiguous_and_invalid_exceptions() {
    use crate::workflow::Policy;
    use serde_json::json;
    let fixture = json!({
        "fingerprint": "0".repeat(64), "reason": "User guide", "expires": "2030-03-01"
    });
    let accepts = |exceptions| {
        let policy = json!({
            "version": 1, "write_paths": ["src"], "timeout_seconds": 10, "attempts": 1,
            "gates": [{"name":"check", "operation":{"kind":"native", "program":"true", "args":[]}}],
            "secret_exceptions": exceptions
        });
        Policy::decode(policy.to_string().as_bytes()).is_ok()
    };
    assert!(accepts(json!([fixture])));
    assert!(!accepts(json!([fixture, fixture])));
    for (field, invalid) in [
        ("reason", " "),
        ("fingerprint", "short"),
        ("expires", "2030-02-29"),
    ] {
        let mut item = fixture.clone();
        item[field] = json!(invalid);
        assert!(!accepts(json!([item])));
    }
}

#[test]
fn dit_checks_the_final_body_before_invoking_the_cli() {
    let tracker = crate::dit::Tracker::Checkout(std::path::Path::new("/dev/null"));
    let body = format!("comment {}{}", "xoxb-", "7".repeat(32));
    let error = tracker
        .invoke(None, "issue", &["comment", "fixture", &body])
        .unwrap_err();
    assert!(error.to_string().contains("DIT comment:1"));
    assert!(!format!("{error:?}").contains(&body));
}

#[test]
fn fingerprints_match_the_hmac_sha256_reference_vector() -> anyhow::Result<()> {
    use std::io::Write as _;
    // RFC 4231 case 1. Padding a short HMAC key with zeros leaves the MAC unchanged.
    let directory = tempfile::tempdir()?;
    let mut key_file = tempfile::NamedTempFile::new_in(directory.path())?;
    key_file.write_all(&[0x0b; 20])?;
    key_file.write_all(&[0; 12])?;
    key_file.persist(directory.path().join("secret-scan.key"))?;
    assert_eq!(
        super::fingerprint(Some(directory.path()), "Hi There")?,
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    Ok(())
}

#[test]
fn rejects_secrets_in_removed_lines_context_and_file_names() {
    let sample = format!("{}{}", "sk-", "Q".repeat(32));
    let scanner = Scanner::default();
    for line in ['-', ' '] {
        let patch = format!("--- a/path.rs\n+++ b/path.rs\n@@ -42 +17 @@\n{line}{sample}");
        let error = scanner.patch(&patch).unwrap_err();
        let location = if line == '-' {
            "path.rs:42"
        } else {
            "path.rs:17"
        };
        assert!(error.to_string().contains(location));
    }
    let error = scanner.patch(&format!("+++ b/{sample}.txt")).unwrap_err();
    assert!(!format!("{error:?}").contains(&sample));
    let marker = format!("-----BEGIN {} KEY-----", "PRIVATE");
    assert!(scanner.check("private.txt", &marker).is_err());
    assert!(crate::model_policy::safe_identifier(&sample).is_none());
}

#[test]
fn sensitive_names_distinguish_source_code_from_data_and_keys() {
    use std::path::Path;
    for path in [
        "src/secret_scan.rs",
        "src/tokenizer.rs",
        "ui/password_reset.tsx",
        "credentials/parse.PY",
        "src/api-key.ts",
        "src/private_key.go",
        "src/settings.json",
    ] {
        assert!(!super::sensitive_path(Path::new(path)), "{path}");
    }
    let token_path = format!("src/ghp_{}.rs", "A7".repeat(16));
    assert!(super::sensitive_path(Path::new(&token_path)));
    for path in [
        "secrets.json",
        "config/credentials.YAML",
        "token.toml",
        "private_key.ini",
        "api-key.txt",
        "password",
        "credentials/values.csv",
        "token.rs.bak",
        ".env.ts",
        ".ssh/load.rs",
        "signing.pem",
    ] {
        assert!(super::sensitive_path(Path::new(path)), "{path}");
    }
}
