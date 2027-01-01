#![cfg(unix)]

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::fs;
use std::process::Command;

const QUICK: &str = include_str!("fixtures/quick.v1.json");

fn preview(text: &str) -> Result<Value> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("candidate.json"), text)?;
    let policy = json!({"version":1,"write_paths":["src"],"attempts":1,"timeout_seconds":20,
        "gates":[{"name":"two","operation":{"kind":"native","program":"true","args":[]}}]});
    fs::write(dir.path().join("policy.json"), serde_json::to_vec(&policy)?)?;
    let out = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(dir.path())
        .args([
            "plan",
            "--policy",
            "policy.json",
            "--workflow",
            "candidate.json",
        ])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[test]
fn invalid_workflow_rules_identify_the_step_and_cause() -> Result<()> {
    for (pointer, value, step, reason) in [
        ("/id", json!("../file"), "workflow", "ID"),
        ("/version", json!(""), "workflow", "version"),
        ("/inputs/task", json!("revision"), "edit", "text"),
        ("/inputs/base", json!("text"), "edit", "revision"),
        ("/outputs/0", json!("shell"), "workflow", "output"),
        ("/steps/0/id", json!("gate-0"), "gate-0", "reserved"),
        ("/steps/0/id", json!("bad path"), "bad path", "ID"),
        ("/steps/1/id", json!("edit"), "edit", "duplicate"),
        ("/steps/1/after", json!(["absent"]), "smoke", "unknown"),
        (
            "/steps/1/after",
            json!(["edit", "edit"]),
            "smoke",
            "duplicate",
        ),
        (
            "/steps/1/after",
            json!(vec!["edit"; 65]),
            "smoke",
            "too many",
        ),
        ("/steps/1/after", json!([]), "smoke", "unreachable"),
        ("/steps/1/after", json!(["rest"]), "smoke", "cycle"),
        ("/steps/1/gate", json!("absent"), "smoke", "unknown gate"),
        ("/steps/2/after", json!(["edit"]), "rest", "smoke"),
        ("/steps/3/after", json!(["smoke"]), "inspect", "gates"),
        (
            "/steps/5/after",
            json!(["publish", "rest"]),
            "sign",
            "review",
        ),
        (
            "/steps/5/after",
            json!(["publish", "edit"]),
            "sign",
            "gates",
        ),
        ("/steps/5/kind", json!("integrate"), "sign", "approval"),
        ("/steps/4/kind", json!("review"), "publish", "duplicate"),
        (
            "/limits/timeout_seconds",
            json!(21),
            "workflow",
            "timeout_seconds",
        ),
    ] {
        let mut definition: Value = serde_json::from_str(QUICK)?;
        *definition.pointer_mut(pointer).unwrap() = value;
        let plan = preview(&definition.to_string())?;
        assert!(
            plan["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| { e["step"] == step && e["reason"].as_str().unwrap().contains(reason) }),
            "{pointer}: {plan}"
        );
    }
    Ok(())
}

#[test]
fn invalid_conditions_agents_limits_and_extra_fields_are_never_ignored() -> Result<()> {
    for (index, key, value) in [
        (3_usize, "when", json!("planning")),
        (0, "agent", json!("missing-agent")),
        (3, "agent", json!("backend-engineer")),
        (2, "agent", json!("code-reviewer")),
        (5, "when", json!("if success")),
        (2, "command", json!("true")),
        (0, "kind", json!("shell")),
    ] {
        let mut definition: Value = serde_json::from_str(QUICK)?;
        definition["steps"][index][key] = value;
        let plan = preview(&definition.to_string())?;
        assert!(
            plan["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["step"] == definition["steps"][index]["id"]),
            "{plan}"
        );
    }
    for key in ["attempts", "gate_attempts", "review_rounds"] {
        let mut definition: Value = serde_json::from_str(QUICK)?;
        definition["limits"][key] = json!(2);
        assert!(
            preview(&definition.to_string())?["errors"]
                .to_string()
                .contains(key)
        );
    }
    Ok(())
}

#[test]
fn shipped_workflow_can_be_listed_inspected_and_checked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for args in [&["list"][..], &["show", "feature.v1"], &["check"]] {
        let result = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .arg("workflow")
            .args(args)
            .output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("feature.v1"));
    }
    Ok(())
}

#[test]
fn every_integration_path_must_include_gates_review_and_owner_approval() -> Result<()> {
    let mut definition: Value = serde_json::from_str(QUICK)?;
    definition["steps"].as_array_mut().unwrap().push(json!({
        "id":"deliver","kind":"integrate","when":"integration","after":["sign","edit"]
    }));
    let plan = preview(&definition.to_string())?;
    for required in ["gates", "review", "approval"] {
        assert!(plan["errors"].as_array().unwrap().iter().any(|e|
            e["step"] == "deliver" && e["reason"].as_str().unwrap().contains(required)), "{plan}");
    }
    Ok(())
}

#[test]
fn policy_assignments_and_planning_cannot_be_removed() -> Result<()> {
    use metaphor_factory::workflow::definition::{File, preview};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("candidate.json");
    let mut definition: Value = serde_json::from_str(QUICK)?;
    definition["steps"][3]["agent"] = json!("code-reviewer");
    fs::write(&path, serde_json::to_vec(&definition)?)?;
    let policy = json!({"version":1,"write_paths":["src"],"attempts":2,"timeout_seconds":20,
        "agents":{"review":"security-engineer"},"planning":{"always":true},
        "gates":[{"name":"two","operation":{"kind":"native","program":"true","args":[]}}]});
    let plan = preview(
        &serde_json::to_vec(&policy)?,
        Some(&File::candidate(&path)?),
        &[],
        &metaphor_factory::registry::Registry::default(),
        &[],
        None,
        false,
    )?;
    let errors = plan["errors"].as_array().unwrap();
    assert!(errors.iter().any(|e| e["step"] == "plan"));
    assert!(
        errors
            .iter()
            .any(|e| e["step"] == "inspect" && e["reason"].as_str().unwrap().contains("policy"))
    );
    Ok(())
}

#[test]
fn catalogue_refuses_bad_pins_shadowing_and_repository_files() -> Result<()> {
    use metaphor_factory::workflow::definition::{Catalogue, Import};
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("quick.json");
    let import = |text: &str, version: &str| -> Result<Import> {
        fs::write(&path, text)?;
        let mut sha256 = String::new();
        for byte in Sha256::digest(text.as_bytes()) {
            write!(sha256, "{byte:02x}")?;
        }
        Ok(serde_json::from_value(
            json!({"path":path,"version":version,"sha256":sha256}),
        )?)
    };
    assert!(Catalogue::load(&[import(QUICK, "2")?]).is_err());
    assert!(Catalogue::load(&[import(&QUICK.replace("quick.v1", "feature.v1"), "1")?]).is_err());
    let imports = [import(QUICK, "1")?];
    assert!(Catalogue::load(&imports)?.get("quick.v1").is_ok());
    fs::write(&path, format!("{QUICK}\n"))?;
    assert!(Catalogue::load(&imports).is_err());
    fs::write(&path, QUICK)?;
    fs::create_dir(dir.path().join(".git"))?;
    assert!(Catalogue::load(&imports).is_err());
    Ok(())
}

#[test]
fn malformed_oversized_or_positional_json_cannot_be_checked() -> Result<()> {
    use metaphor_factory::workflow::definition::File;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("candidate.json");
    fs::write(&path, vec![b' '; 65_537])?;
    assert!(File::candidate(&path).is_err());
    for text in [
        "{".to_owned(),
        "[]".to_owned(),
        QUICK.replace("\"version\":", "\"version\":\"1\",\"version\":"),
        QUICK.replace("\"steps\":", "\"extra\":true,\"steps\":"),
        QUICK.replace("{\"timeout_seconds\": 15}", "[15,1,0,0]"),
    ] {
        assert!(preview(&text)?["errors"][0].is_object());
    }
    Ok(())
}

#[test]
fn catalogue_checks_keep_feature_policies_usable_and_validate_bugfix_paths() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let check = |policy: &Value| -> Result<std::process::Output> {
        fs::write(dir.path().join("policy.json"), serde_json::to_vec(policy)?)?;
        Ok(Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .args(["workflow", "check", "--policy", "policy.json"])
            .output()?)
    };
    let mut policy = json!({"version":1,"write_paths":["src"],"attempts":1,"timeout_seconds":20,
        "gates":[{"name":"two","operation":{"kind":"native","program":"true","args":[]}}]});
    let output = check(&policy)?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("bugfix.v1"));
    policy["workflow"] = json!("bugfix.v1");
    let output = check(&policy)?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("test_paths"));
    Ok(())
}

#[test]
fn bugfix_paths_cannot_skip_reproduction_or_proof() -> Result<()> {
    let mut definition: Value = serde_json::from_str(include_str!("../workflows/bugfix.v1.json"))?;
    definition["steps"][1]["after"] = json!([]);
    definition["steps"][3]["after"] = json!(["fix"]);
    let result = preview(&definition.to_string())?;
    for (step, required) in [("fix", "reproduce"), ("gates", "prove")] {
        assert!(
            result["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["step"] == step && e["reason"].as_str().unwrap().contains(required)),
            "{result}"
        );
    }
    Ok(())
}

#[test]
fn refactor_paths_cannot_bypass_the_base_or_final_comparison() -> Result<()> {
    let mut definition: Value =
        serde_json::from_str(include_str!("../workflows/refactor.v1.json"))?;
    definition["steps"][2]["after"] = json!(["plan"]);
    definition["steps"][4]["after"] = json!(["refactor"]);
    let result = preview(&definition.to_string())?;
    for (step, required) in [("refactor", "describe"), ("gates", "compare")] {
        assert!(
            result["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["step"] == step && e["reason"].as_str().unwrap().contains(required)),
            "{result}"
        );
    }
    Ok(())
}

#[test]
fn edit_check_preserves_every_shipped_file_and_rejects_invalid_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let draft = dir.path().join("draft.json");
    let check = |id: &str| {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .args(["workflow", "edit-check", id, "draft.json"])
            .output()
    };
    for entry in fs::read_dir("workflows")? {
        let bytes = fs::read(entry?.path())?;
        let definition: Value = serde_json::from_slice(&bytes)?;
        let id = definition["id"].as_str().unwrap();
        let raw = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .args(["workflow", "show", id, "--raw"])
            .output()?;
        assert!(raw.status.success());
        assert_eq!(raw.stdout, bytes);
        fs::write(&draft, raw.stdout)?;
        let output = check(id)?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout.as_slice(), b"");
        assert_eq!(fs::read(&draft)?, bytes);
    }
    let original = include_str!("../workflows/feature.v1.json");
    let changed = original.replace("\"version\": \"1\"", "\"version\" :  \"2\"");
    fs::write(&draft, &changed)?;
    let output = check("feature.v1")?;
    assert!(output.status.success());
    let diff = String::from_utf8(output.stdout)?;
    assert!(diff.contains("-  \"version\": \"1\",\n+  \"version\" :  \"2\",\n"));
    assert_eq!(fs::read_to_string(&draft)?, changed);

    let formatted = original.trim_end().replace('\n', "\r\n");
    fs::write(&draft, &formatted)?;
    let output = check("feature.v1")?;
    assert!(output.status.success());
    let diff = String::from_utf8(output.stdout)?;
    assert!(diff.contains("+{\r\n") && diff.contains("\\ No newline at end of file"));
    assert_eq!(fs::read_to_string(&draft)?, formatted);

    fs::write(&draft, original.replace("[\"tracker\"]", "[\"absent\"]"))?;
    let invalid = check("feature.v1")?;
    assert!(!invalid.status.success());
    assert_eq!(invalid.stdout.as_slice(), b"");
    assert!(String::from_utf8(invalid.stderr)?.contains("approve: unknown dependency absent"));
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}
