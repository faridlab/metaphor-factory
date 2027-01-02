#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use metaphor_factory::{gates::Gate, handoff::Revision, workflow::Policy};
use serde_json::{Value, json};

const LONG_VALUE: &str = "orchards";
const SHORT_VALUE: &str = "7";

fn gate(name: &str, variables: &[&str], script: &str) -> Value {
    json!({
        "name": name,
        "environment_variables": variables,
        "operation": {"kind": "native", "program": "/bin/sh", "args": ["-c", script]}
    })
}

fn policy(gates: &[Value]) -> Value {
    json!({"version": 1, "write_paths": ["src"], "timeout_seconds": 5, "attempts": 1, "gates": gates})
}

fn gate_environment<'a>(plan: &'a Value, name: &str) -> Result<&'a Value> {
    let steps = plan["steps"].as_array().context("missing plan steps")?;
    let step = steps.iter().find(|step| step["name"] == name);
    step.and_then(|step| step.get("environment"))
        .context("missing gate environment in plan")
}

fn init_repo(root: &Path) -> Result<Revision> {
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(output.status.success(), "fixture Git command failed");
        Ok(String::from_utf8(output.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["commit", "--allow-empty", "-qm", "Create fixture revision"])?;
    Ok(git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?)
}

fn run_gate(
    definition: &Value,
    root: &Path,
    revision: &Revision,
    receipt_path: &Path,
) -> Result<(Value, String)> {
    let gate: Gate = serde_json::from_value(definition.clone())?;
    let mut record = gate.run(
        root,
        revision,
        "fixture",
        Duration::from_secs(120),
        &AtomicBool::new(false),
    )?;
    record.persist(receipt_path)?;
    let receipt: Value = serde_json::from_slice(&fs::read(receipt_path)?)?;
    let log_name = receipt["output_artifact"]
        .as_str()
        .context("missing log name")?;
    let log = fs::read_to_string(receipt_path.with_file_name(log_name))?;
    Ok((receipt, log))
}

fn assert_gate_plan(root: &Path, policy_path: &Path, gates: &[Value]) -> Result<()> {
    fs::write(policy_path, serde_json::to_vec(&policy(gates))?)?;
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["plan", "--check-environment", "--policy"])
        .arg(policy_path)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: Value = serde_json::from_slice(&output.stdout)?;
    let environment = gate_environment(&plan, "allowed gate")?;
    assert_eq!(environment["allow_sensitive"], json!(["TEST_TOKEN"]));
    assert_eq!(
        environment["withheld_credentials"],
        json!(["TEST_TOKEN_MORE", "test_token"])
    );
    let filtered = environment["filtered_in_current_shell"]
        .as_array()
        .context("missing filtered shell names")?;
    assert!(!filtered.contains(&json!("TEST_TOKEN")));
    assert_eq!(
        environment["warning"],
        "This gate will receive the listed secret-like variables when present. Value lines shorter than 8 bytes are not searched for in output. Credential assignments are still masked."
    );
    let other_environment = gate_environment(&plan, "other gate")?;
    assert_eq!(
        other_environment["withheld_credentials"],
        json!(["TEST_TOKEN"])
    );
    assert_eq!(other_environment.get("warning"), None);
    assert!(!plan.to_string().contains(LONG_VALUE));
    Ok(())
}

#[test]
fn a_host_gate_can_receive_one_exact_name_and_masks_its_output() -> Result<()> {
    if std::env::var_os("FACTORY_SENSITIVE_FIXTURE").is_none() {
        for value in [LONG_VALUE, SHORT_VALUE] {
            let result = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "a_host_gate_can_receive_one_exact_name_and_masks_its_output",
                ])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("FACTORY_SENSITIVE_FIXTURE", "enabled")
                .env("TEST_TOKEN", value)
                .env("FIXTURE_SECRET", format!("before-{value}-after"))
                .env("TEST_TOKEN_MORE", "other")
                .env("test_token", "lowercase")
                .status()?;
            ensure!(result.success(), "gate fixture failed");
        }
        return Ok(());
    }

    let repo = tempfile::tempdir()?;
    let artifacts = tempfile::tempdir()?;
    let revision = init_repo(repo.path())?;
    let mut allowed = gate(
        "allowed gate",
        &["TEST_TOKEN", "TEST_TOKEN_MORE", "test_token"],
        r#"set -eu
test -z "${TEST_TOKEN_MORE+x}${test_token+x}"
printf '%s\n' "$TEST_TOKEN"
printf 'before-%s-after\n' "$TEST_TOKEN"
printf 'TEST_TOKEN=%s\n' "$TEST_TOKEN"
printf '%s\n' "$TEST_TOKEN" >&2
exit 23"#,
    );
    allowed["allow_sensitive"] = json!(["TEST_TOKEN"]);
    let withheld = gate("other gate", &["TEST_TOKEN"], "test -z \"${TEST_TOKEN+x}\"");
    assert_gate_plan(
        repo.path(),
        &artifacts.path().join("policy.json"),
        &[allowed.clone(), withheld.clone()],
    )?;

    let (receipt, log) = run_gate(
        &allowed,
        repo.path(),
        &revision,
        &artifacts.path().join("gate-0.json"),
    )?;
    assert_eq!(receipt["exit_code"], 23);
    assert_eq!(receipt["environment_variables"], json!(["TEST_TOKEN"]));
    assert!(!receipt.to_string().contains(LONG_VALUE));
    let value = std::env::var("TEST_TOKEN")?;
    let displayed = if value == SHORT_VALUE {
        SHORT_VALUE
    } else {
        "[redacted]"
    };
    assert_eq!(
        log,
        format!(
            "[stdout]\n{displayed}\n[redacted]\nTEST_TOKEN=[redacted]\n\n[stderr]\n{displayed}\n"
        )
    );

    let (receipt, _) = run_gate(
        &withheld,
        repo.path(),
        &revision,
        &artifacts.path().join("gate-1.json"),
    )?;
    assert_eq!(receipt["outcome"], "passed");
    assert_eq!(receipt.get("environment_variables"), None);
    Ok(())
}

#[test]
fn omitted_option_preserves_plan_receipt_and_digest() -> Result<()> {
    let bytes = br#"{"version":1,"write_paths":["src"],"timeout_seconds":5,"attempts":1,"gates":[{"name":"legacy gate","environment_variables":["TEST_TOKEN"],"operation":{"kind":"native","program":"/bin/sh","args":["-c","test -z \"${TEST_TOKEN+x}\""]}}]}"#;
    let document: Value = serde_json::from_slice(bytes)?;
    let plan = serde_json::to_value(Policy::decode(bytes)?.plan())?;
    assert_eq!(
        plan["policy"],
        "1500501d94308627313d2413a348db413b6dfdf597511c6978846252cf1c15db"
    );
    assert_eq!(
        gate_environment(&plan, "legacy gate")?,
        &json!({
            "requested": ["TEST_TOKEN"],
            "withheld_credentials": ["TEST_TOKEN"]
        })
    );
    let legacy_gate: Gate = serde_json::from_value(document["gates"][0].clone())?;
    assert_eq!(
        serde_json::to_string(&legacy_gate)?,
        concat!(
            r#"{"name":"legacy gate","operation":{"kind":"native","program":"/bin/sh","args":["-c","test -z \"${TEST_TOKEN+x}\""]},"#,
            r#""baseline":null,"reuse_on_resume":false,"environment_variables":["TEST_TOKEN"],"resources":[]}"#
        )
    );
    let repo = tempfile::tempdir()?;
    let artifacts = tempfile::tempdir()?;
    let revision = init_repo(repo.path())?;
    let (mut receipt, _) = run_gate(
        &document["gates"][0],
        repo.path(),
        &revision,
        &artifacts.path().join("gate.json"),
    )?;
    let fields = receipt.as_object_mut().context("expected a gate receipt")?;
    for field in [
        "started_at",
        "finished_at",
        "duration_ms",
        "output_artifact",
    ] {
        assert!(fields.remove(field).is_some());
    }
    assert_eq!(
        receipt,
        json!({
            "name": "legacy gate",
            "revision": revision,
            "environment": "fixture",
            "outcome": "passed",
            "exit_code": 0,
            "orcargo": null,
            "version": 2,
            "command": ["/bin/sh", "-c", "[redacted]"],
            "failure_reason": null,
            "output_truncated": false,
            "policy": null
        })
    );
    Ok(())
}

fn assert_rejected(document: &Value, expected: &[&str]) -> Result<()> {
    let error = Policy::decode(&serde_json::to_vec(document)?)
        .err()
        .context("invalid policy was accepted")?
        .to_string();
    for &message in expected {
        assert!(error.contains(message), "{error}");
    }
    Ok(())
}

#[test]
fn forbidden_credentials_are_rejected() -> Result<()> {
    for variable in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "AWS_SECRET_ACCESS_KEY",
        "GITHUB_TOKEN",
        "SSH_AUTH_SOCK",
        "GIT_DIR",
        "FIXTURE_PRIVATE_KEY",
        "app_openai_setting",
        "aws_fixture",
        "GH_CONFIG_DIR",
        "gemini_fixture",
        "MISTRAL_FIXTURE",
        "GROQ_FIXTURE",
        "OPENROUTER_FIXTURE",
        "ZAI_FIXTURE",
        "ZHIPU_FIXTURE",
        "XAI_FIXTURE",
        "DEEPSEEK_FIXTURE",
        "COHERE_FIXTURE",
        "TOGETHER_FIXTURE",
        "HF_FIXTURE",
        "HUGGINGFACE_FIXTURE",
        "cf_fixture",
        "ARM_FIXTURE",
        "ALIBABA_FIXTURE",
        "ALICLOUD_FIXTURE",
        "OCI_FIXTURE",
        "HCLOUD_FIXTURE",
        "VERCEL_FIXTURE",
        "NETLIFY_FIXTURE",
        "HEROKU_FIXTURE",
        "BITBUCKET_FIXTURE",
        "GITEA_FIXTURE",
        "FORGEJO_FIXTURE",
    ] {
        let mut definition = gate("fixture gate", &[variable], "true");
        definition["allow_sensitive"] = json!([variable]);
        assert_rejected(
            &policy(&[definition]),
            &[variable, "reserved credential or configuration name"],
        )?;
    }
    Ok(())
}

#[test]
fn operator_can_allow_application_credential_names() -> Result<()> {
    let names = ["APP_TOKEN", "DATABASE_URL"];
    let mut definition = gate("fixture gate", &names, "true");
    definition["allow_sensitive"] = json!(names);
    Policy::decode(&serde_json::to_vec(&policy(&[definition]))?)?;
    Ok(())
}

#[test]
fn allow_sensitive_requires_distinct_requested_shell_names() -> Result<()> {
    for (names, allowed, variable, reason) in [
        (
            &["test_token"][..],
            &["TEST_TOKEN"][..],
            "TEST_TOKEN",
            "missing from environment_variables",
        ),
        (
            &["TEST_TOKEN"],
            &["TEST_TOKEN", "TEST_TOKEN"],
            "TEST_TOKEN",
            "more than once",
        ),
        (
            &["TEST-KEY"],
            &["TEST-KEY"],
            "TEST-KEY",
            "not a shell variable name",
        ),
    ] {
        let mut definition = gate("fixture gate", names, "true");
        definition["allow_sensitive"] = json!(allowed);
        assert_rejected(&policy(&[definition]), &[variable, reason, "fixture gate"])?;
    }
    Ok(())
}

#[test]
fn a_container_gate_refuses_sensitive_environment_overrides() -> Result<()> {
    let mut definition = gate("container gate", &["TEST_TOKEN"], "true");
    definition["allow_sensitive"] = json!(["TEST_TOKEN"]);
    let mut document = policy(&[definition]);
    let error = Policy::decode(&serde_json::to_vec(&document)?)?
        .verify_worker()
        .expect_err("a configured worker must refuse the override");
    assert!(error.to_string().contains("TEST_TOKEN"));
    document["gate_isolation"] = json!("container");
    assert_rejected(&document, &["TEST_TOKEN", "environment variables"])
}

#[test]
fn a_private_security_gate_refuses_sensitive_environment_overrides() -> Result<()> {
    let definition = gate("fixture gate", &[], "true");
    let mut document = policy(&[definition]);
    document["workflow"] = json!("security.v1");
    document["write_paths"] = json!([]);
    document["security"] = json!({
        "revision": "0123456789abcdef0123456789abcdef01234567",
        "folders": ["src"],
        "checks": ["fixture gate"]
    });
    Policy::decode(&serde_json::to_vec(&document)?)?;

    document["gates"][0]["allow_sensitive"] = json!(["TEST_TOKEN"]);
    assert_rejected(
        &document,
        &["TEST_TOKEN", "missing from environment_variables"],
    )?;
    document["gates"][0]["environment_variables"] = json!(["TEST_TOKEN"]);
    assert_rejected(&document, &["only the allowed checks"])
}

#[test]
fn allowing_a_sensitive_variable_changes_the_policy_digest() -> Result<()> {
    let mut definition = gate("fixture gate", &["TEST_TOKEN"], "true");
    let digest = |gate: &Value| -> Result<Value> {
        let bytes = serde_json::to_vec(&policy(std::slice::from_ref(gate)))?;
        let plan = serde_json::to_value(Policy::decode(&bytes)?.plan())?;
        Ok(plan["policy"].clone())
    };
    let before = digest(&definition)?;
    assert!(before.is_string());
    definition["allow_sensitive"] = json!(["TEST_TOKEN"]);
    assert_ne!(digest(&definition)?, before);
    Ok(())
}
