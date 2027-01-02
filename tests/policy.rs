#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Result, ensure};
use metaphor_factory::workflow::Policy;
use serde_json::{Value, json};
use tempfile::TempDir;

fn git(root: &Path, args: &[&str]) -> Result<()> {
    let result = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

fn commit(root: &Path) -> Result<()> {
    git(root, &["add", "-f", "."])?;
    git(root, &["commit", "-qm", "fixture"])
}

fn repo(files: &[(&str, &str)]) -> Result<TempDir> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    fs::create_dir(&root)?;
    git(&root, &["init", "-q"])?;
    for (name, content) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, content)?;
    }
    commit(&root)?;
    Ok(dir)
}

fn invoke(dir: &TempDir, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(dir.path())
        .arg("policy")
        .args(args)
        .args(["--root", "repo"])
        .output()?)
}

fn report(dir: &TempDir, args: &[&str]) -> Result<Value> {
    let output = invoke(dir, args)?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout)?;
    if args[0] == "init" {
        let policy = &value["policy"];
        Policy::decode(&serde_json::to_vec(policy)?)?.verify_worker()?;
        assert_eq!(policy["attempts"], 1);
        assert_eq!(policy["gate_isolation"], "container");
        assert_eq!(policy["review"]["mode"], "context");
        assert_eq!(policy["review"]["require_criteria"], true);
        assert_eq!(
            policy["remediation"],
            json!({"review_rounds":1,"settle_calls":2})
        );
        assert!(policy["context"]["budget_bytes"].is_number());
        for gate in policy["gates"].as_array().unwrap() {
            assert_eq!(gate["baseline"], "must_pass");
            assert_eq!(gate["operation"]["kind"], "native");
            assert!(gate.get("environment_variables").is_none());
            let note = value["notes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|note| note["gate"] == gate["name"])
                .unwrap();
            assert!(note["source"]["file"].is_string());
            assert!(note["source"]["key"].is_string());
            if !args.contains(&"--check") {
                assert_eq!(note["verified"], false);
            }
        }
    }
    Ok(value)
}

fn has_kind(value: &Value, kind: &str) -> bool {
    value["kinds"].as_array().unwrap().contains(&json!(kind))
}

#[test]
fn mixed_workspace_uses_only_tracked_inputs_at_the_requested_commit() -> Result<()> {
    let dir = repo(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"core\"]"),
        ("core/Cargo.toml", "[package]\nname = \"core\""),
        ("core/src/lib.rs", ""),
        (
            "web/package.json",
            r#"{"dependencies":{"react":"*"},"scripts":{"test":"vitest run"}}"#,
        ),
        ("web/src/view.jsx", ""),
        ("web/tests/view.js", ""),
        ("vendor/pkg/package.json", r#"{"scripts":{"test":"other"}}"#),
        ("dist/src/ignore.js", ""),
        ("node_modules/lib/src/bad.js", ""),
    ])?;
    let root = dir.path().join("repo");
    fs::write(
        root.join("web/package.json"),
        r#"{"scripts":{"lint":"eslint src"}}"#,
    )?;
    symlink("web/package.json", root.join("package.json"))?;
    commit(&root)?;
    fs::write(root.join("Cargo.toml"), "")?;
    fs::write(root.join("composer.json"), "{}")?;
    let old = report(
        &dir,
        &["init", "--base", "HEAD~1", "--output", "policy.json"],
    )?;
    assert!(has_kind(&old, "cargo_workspace") && has_kind(&old, "react"));
    assert_eq!(
        old["policy"]["write_paths"],
        json!(["core/src", "web/src", "web/tests"])
    );
    let gates = old["policy"]["gates"].as_array().unwrap();
    assert!(gates.iter().any(|g| g["operation"]["program"] == "cargo"));
    assert!(
        gates
            .iter()
            .any(|g| g["operation"]["args"] == json!(["--prefix", "web", "run", "test"]))
    );
    let saved = fs::read(dir.path().join("policy.json"))?;
    assert_eq!(serde_json::from_slice::<Value>(&saved)?, old["policy"]);
    assert!(
        !invoke(&dir, &["init", "--output", "policy.json"])?
            .status
            .success()
    );
    assert_eq!(
        report(&dir, &["diff", "policy.json", "--base", "HEAD~1"])?["changes"],
        json!([])
    );
    let diff = report(&dir, &["diff", "policy.json"])?;
    assert!(
        diff["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["field"] == "gates")
    );
    assert_eq!(fs::read(dir.path().join("policy.json"))?, saved);
    let new = report(&dir, &["init"])?;
    assert!(has_kind(&new, "cargo_workspace") && !has_kind(&new, "php"));
    assert_eq!(
        new["policy"]["gates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["operation"]["program"] == "npm")
            .count(),
        1
    );
    Ok(())
}

const WORKFLOW: &str = "jobs:\n  verify:\n    steps:\n      - run: eslint src\n";

#[test]
fn each_kind_can_use_a_committed_ci_step_without_a_manifest_test() -> Result<()> {
    for (kind, marker, content, source) in [
        (
            "cargo_crate",
            "Cargo.toml",
            "[package]\nname = \"sample\"",
            "src/lib.rs",
        ),
        ("metaphor", "metaphor.yaml", "version: 1", "src/module.ts"),
        ("mobile", "pubspec.yaml", "name: sample", "lib/main.dart"),
        (
            "mobile",
            "package.json",
            r#"{"dependencies":{"react-native":"*"}}"#,
            "src/main.ts",
        ),
        ("mobile", "android/app/src/main/App.kt", "", "ios/App.swift"),
        ("documentation", "README.md", "# Notes", "docs/guide.md"),
        ("python_cli", "cli.py", "", "tests/test_cli.py"),
    ] {
        let dir = repo(&[
            (marker, content),
            (source, ""),
            (".github/workflows/check.yml", WORKFLOW),
        ])?;
        let value = report(&dir, &["init"])?;
        assert!(has_kind(&value, kind), "{value}");
        assert!(
            value["policy"]["gates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["operation"]
                    == json!({"kind":"native","program":"eslint","args":["src"]}))
        );
        assert!(
            !value["policy"]["write_paths"]
                .to_string()
                .contains(".github")
        );
        assert!(!dir.path().join("factory.json").exists());
    }
    Ok(())
}

#[test]
fn hostile_names_and_shell_commands_stay_out_of_gates() -> Result<()> {
    let dir = repo(&[
        (
            "package.json",
            r#"{"scripts":{"test;touch marker":"touch marker","--help":"evil","test":"lint && touch marker","lint":"eslint src","build":"$(evil)"}}"#,
        ),
        (
            "composer.json",
            r#"{"scripts":{"test":"phpunit","lint":"echo hello | more"}}"#,
        ),
        ("src/file.php", ""),
        ("tests/file.php", ""),
        (
            ".github/workflows/test.yaml",
            "jobs:\n  test:\n    steps:\n      - run: sh -c evil\n      - run: echo ${{ secrets.KEY }}\n      - run: |\n          touch marker\n      - run: echo hi > marker\n      - run: phpunit --strict\n",
        ),
    ])?;
    let value = report(&dir, &["init"])?;
    assert!(has_kind(&value, "php"));
    let gates = value["policy"]["gates"].as_array().unwrap();
    assert_eq!(gates.len(), 3, "{value}");
    assert!(
        gates
            .iter()
            .any(|g| g["operation"]["args"] == json!(["run-script", "test"]))
    );
    assert!(
        gates
            .iter()
            .any(|g| g["operation"]["args"] == json!(["run", "lint"]))
    );
    assert!(!value["policy"].to_string().contains("marker"));
    assert!(value["notes"].to_string().contains("shell"));
    assert!(!dir.path().join("repo/marker").exists());
    Ok(())
}

#[test]
fn checks_run_once_each_on_the_clean_base_only_in_the_offline_worker() -> Result<()> {
    let dir = repo(&[
        ("src/main.py", "committed"),
        ("tests/test_main.py", ""),
        (
            ".github/workflows/check.yml",
            "jobs:\n  verify:\n    steps:\n      - run: pytest\n      - run: phpunit\n",
        ),
    ])?;
    let root = dir.path();
    fs::write(root.join("repo/src/main.py"), "dirty")?;
    let runtime = root.join("engine");
    fs::write(
        &runtime,
        r#"#!/bin/sh
case "$5" in
info) echo '{"OSType":"linux","SecurityOptions":["name=rootless"],"MemTotal":6442450944}' ;;
image) for image do :; done; echo "$image" ;;
run)
    case " $* " in *" --network=none "*) ;; *) exit 125 ;; esac
    while test "$1" != --entrypoint; do
        case "$1" in
            type=bind,*,src=*,dst=/work) mount=${1#*,src=}; mount=${mount%,dst=*} ;;
        esac
        shift || exit 125
    done
    if test "$2" = /bin/sh; then printf '4294967296\n0\n400000 100000\n1024\n'; exit 0; fi
    echo "$2" >> "$(dirname "$0")/calls"
    cd "$mount" || exit 125
    test "$(cat src/main.py)" = committed || exit 125
    test "$2" = phpunit || exit 7 ;;
inspect) echo false ;;
ps) exit 0 ;;
*) exit 125 ;;
esac
"#,
    )?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    let config = json!({"version":1,"state_dir":"state","unattended_worker":{
        "runtime":runtime,"socket":root.join("engine.sock"),"image":format!("sha256:{}", "1".repeat(64))
    }});
    fs::write(root.join("factory.json"), serde_json::to_vec(&config)?)?;
    report(&dir, &["init"])?;
    assert!(!root.join("calls").exists());
    let value = report(&dir, &["init", "--check"])?;
    assert_eq!(fs::read_to_string(root.join("calls"))?, "pytest\nphpunit\n");
    let notes = value["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n["outcome"] == "failed" && n["exit_code"] == 7)
    );
    assert!(
        notes
            .iter()
            .any(|n| n["outcome"] == "passed" && n["verified"] == true)
    );
    assert_eq!(fs::read_to_string(root.join("repo/src/main.py"))?, "dirty");
    assert!(!root.join("state").exists());
    Ok(())
}

#[test]
fn gate_definitions_and_ci_are_outside_the_write_scope() -> Result<()> {
    let dir = repo(&[
        (
            "package.json",
            r#"{"scripts":{"lint":"node src/check.js"}}"#,
        ),
        ("src/check.js", ""),
        ("src/main.js", ""),
        ("src/package.json", "{}"),
        (".github/workflows/ci.yml", WORKFLOW),
        (".github/src/ignored.js", ""),
    ])?;
    let value = report(&dir, &["init"])?;
    let paths = value["policy"]["write_paths"].as_array().unwrap();
    assert!(paths.contains(&json!("src/main.js")));
    for path in paths {
        let path = path.as_str().unwrap();
        for protected in [
            "package.json",
            "src/check.js",
            "src/package.json",
            ".github/workflows/ci.yml",
        ] {
            assert!(!Path::new(protected).starts_with(path));
        }
        assert!(!path.starts_with(".github"));
    }
    assert!(
        value["notes"]
            .to_string()
            .contains("No test command identified")
    );
    Ok(())
}

#[test]
fn workflow_cannot_promote_a_rejected_script_or_a_nested_run_key() -> Result<()> {
    let dir = repo(&[
        (
            "package.json",
            r#"{"dependencies":{"backbone":"*"},"scripts":{"test":"one && two","lint":"eslint .","build":"tsc","prebuild":"one; two"}}"#,
        ),
        ("src/main.js", ""),
        (
            ".github/workflows/check.yml",
            "jobs:\n  verify:\n    steps:\n      - run: npm test\n      - run: npm run build\n      - name: Check\n        run: npm run lint\n      - uses: action\n        with:\n          run: pretend\n      - run: ./check\n        working-directory: elsewhere\n",
        ),
    ])?;
    let value = report(&dir, &["init"])?;
    assert!(has_kind(&value, "backbone"));
    let gates = value["policy"]["gates"].as_array().unwrap();
    assert_eq!(gates.len(), 1, "{value}");
    assert_eq!(gates[0]["operation"]["args"], json!(["run", "lint"]));
    Ok(())
}

#[test]
fn check_refuses_a_repository_supplied_worker_and_output_symlink() -> Result<()> {
    let dir = repo(&[
        ("src/lib.rs", ""),
        ("Cargo.toml", "[package]\nname = \"demo\""),
        ("factory.json", "{}"),
    ])?;
    let root = dir.path();
    symlink("absent", root.join("link"))?;
    assert!(
        !invoke(&dir, &["init", "--output", "link"])?
            .status
            .success()
    );
    assert!(!root.join("absent").exists());
    let missing = invoke(&dir, &["init", "--check"])?;
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("requires a configured worker"));
    let output = invoke(&dir, &["init", "--config", "repo/factory.json", "--check"])?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("outside the repository"));
    Ok(())
}

#[test]
fn truncated_workflows_and_generated_manifests_cannot_supply_commands() -> Result<()> {
    let oversized = format!("{WORKFLOW}# {}\n", "x".repeat(70_000));
    let dir = repo(&[
        ("src/main.rs", ""),
        ("Cargo.toml", "[package]\nname = \"demo\""),
        (
            "package.json",
            r#"{"comment":"@generated","scripts":{"test":"bad"}}"#,
        ),
        (".github/workflows/large.yml", &oversized),
        ("scripts/deploy.js", ""),
        ("vite.config.js", ""),
    ])?;
    let value = report(&dir, &["init"])?;
    assert_eq!(value["policy"]["write_paths"], json!(["src"]));
    assert!(
        value["policy"]["gates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["operation"]["program"] == "cargo")
    );
    Ok(())
}

#[test]
fn a_missing_gate_or_write_path_cannot_produce_a_policy_file() -> Result<()> {
    for files in [
        vec![("docs/guide.md", "# Help")],
        vec![
            ("src/file.js", ""),
            ("package.json", r#"{"scripts":{"test":"one && two"}}"#),
        ],
        vec![("Cargo.toml", "[workspace]")],
    ] {
        let dir = repo(&files)?;
        let output = invoke(&dir, &["init", "--output", "policy.json"])?;
        assert!(!output.status.success());
        assert!(!dir.path().join("policy.json").exists());
        let value: Value = serde_json::from_slice(&output.stdout)?;
        assert!(value["policy"].is_null());
        assert_ne!(value["notes"], serde_json::json!([]));
    }
    Ok(())
}

#[test]
fn only_recognized_checks_become_gates() -> Result<()> {
    let rejected = [
        "cargo publish",
        "gh release create v1",
        "terraform apply -auto-approve",
        "make deploy",
        "cargo install cargo-deny",
        "cargo fmt",
        "cargo fmt --all",
        "cargo fmt -- --check-only",
        "make check deploy",
        "make check-release",
        "./scripts/check-and-publish.sh",
        "npm install",
        "composer install",
        "unknown-tool",
        "eslint --fix src",
        "prettier --write .",
        "format",
        "make check:install",
        "node scripts/test-release.js",
        "cargo fmt --check --write",
    ];
    let allowed = [
        "cargo check",
        "cargo test --locked",
        "cargo clippy -- -D warnings",
        "cargo fmt --all -- --check",
        "cargo deny check",
        "cargo nextest run",
        "python -m pytest -q",
        "ruff check src",
        "make test-unit",
        "./scripts/lint.sh",
    ];
    let mut workflow = String::from("jobs:\n  verify:\n    steps:\n");
    for command in rejected.iter().chain(&allowed) {
        workflow.push_str("      - run: ");
        workflow.push_str(command);
        workflow.push('\n');
    }
    let dir = repo(&[
        ("src/main.py", ""),
        ("scripts/lint.sh", ""),
        (".github/workflows/check.yml", &workflow),
        (
            "package.json",
            r#"{"scripts":{"build:deploy":"tsc --noEmit","check-and-publish":"jest","lint:Release":"eslint .","format":"prettier --check .","test":"cargo publish","lint":"eslint src","check":"vitest run","precheck":"npm install"}}"#,
        ),
        (
            "composer.json",
            r#"{"scripts":{"check":"composer install","test:unit":"vendor/bin/phpunit","verify.release":"phpunit"}}"#,
        ),
    ])?;
    let value = report(&dir, &["init"])?;
    let gates = value["policy"]["gates"].as_array().unwrap();
    assert_eq!(gates.len(), allowed.len() + 2, "{value}");
    for command in allowed {
        let mut words = command.split_whitespace();
        let program = words.next().unwrap();
        let args = json!(words.collect::<Vec<_>>());
        assert!(
            gates
                .iter()
                .any(|g| g["operation"]["program"] == program && g["operation"]["args"] == args),
            "{command}"
        );
    }
    for args in [json!(["run", "lint"]), json!(["run-script", "test:unit"])] {
        assert!(gates.iter().any(|g| g["operation"]["args"] == args));
    }
    for line in 4..4 + rejected.len() {
        assert!(
            value["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["source"]["file"] == ".github/workflows/check.yml"
                    && n["source"]["key"] == format!("run:{line}")
                    && n["reason"]
                        .as_str()
                        .is_some_and(|s| s.contains("review manually"))),
            "{line}: {value}"
        );
    }
    Ok(())
}

const CRATE: &str = "[package]\nname = \"sample\"";

#[test]
fn workspace_members_are_covered_once_and_ci_wins_per_manifest() -> Result<()> {
    let dir = repo(&[
        (
            "Cargo.toml",
            r#"[workspace]
members = ["crates/*", "A", "extras/*"]
exclude = ["crates/solo", "extras/*"]"#,
        ),
        ("A/Cargo.toml", CRATE),
        ("crates/lib/Cargo.toml", CRATE),
        ("crates/solo/Cargo.toml", CRATE),
        ("extras/other/Cargo.toml", CRATE),
        ("outside/Cargo.toml", CRATE),
        ("outside/src/lib.rs", ""),
        ("crates/lib/nested/Cargo.toml", CRATE),
        (
            ".github/workflows/rust.yaml",
            "jobs:\n  verify:\n    steps:\n      - run: cargo test --workspace --locked\n      - run: cargo check --manifest-path=./outside/Cargo.toml --all-targets\n",
        ),
    ])?;
    let value = report(&dir, &["init"])?;
    let gates = value["policy"]["gates"].as_array().unwrap();
    assert_eq!(gates.len(), 10, "{value}");
    for args in [
        json!(["test", "--workspace", "--locked"]),
        json!(["check", "--workspace"]),
        json!([
            "check",
            "--manifest-path=./outside/Cargo.toml",
            "--all-targets"
        ]),
        json!(["test", "--manifest-path", "outside/Cargo.toml"]),
    ] {
        assert!(
            gates.iter().any(|g| g["operation"]["args"] == args),
            "{args}"
        );
    }
    for file in [
        "crates/solo/Cargo.toml",
        "extras/other/Cargo.toml",
        "crates/lib/nested/Cargo.toml",
    ] {
        for cmd in ["check", "test"] {
            assert!(
                gates
                    .iter()
                    .any(|g| g["operation"]["args"] == json!([cmd, "--manifest-path", file]))
            );
        }
    }
    Ok(())
}

#[test]
fn unsupported_workspace_patterns_hold_only_descendant_crates() -> Result<()> {
    for key in ["members", "exclude"] {
        let manifest = format!("[workspace]\n{key} = [\"crates/**/lib\"]");
        let dir = repo(&[
            ("nested/Cargo.toml", &manifest),
            ("nested/other/Cargo.toml", CRATE),
            ("nested/crates/a/lib/Cargo.toml", CRATE),
            ("neighbor/Cargo.toml", CRATE),
            ("neighbor/src/main.rs", ""),
        ])?;
        let value = report(&dir, &["init"])?;
        let gates = value["policy"]["gates"].as_array().unwrap();
        assert_eq!(gates.len(), 4, "{value}");
        assert!(gates.iter().all(|g| matches!(
            g["operation"]["args"][2].as_str(),
            Some("nested/Cargo.toml" | "neighbor/Cargo.toml")
        )));
        assert!(
            value["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["source"]["file"] == "nested/Cargo.toml"
                    && n["source"]["key"] == format!("workspace.{key}")
                    && n["reason"].is_string())
        );
    }
    Ok(())
}

#[test]
fn a_filtered_ci_check_does_not_replace_the_whole_workspace() -> Result<()> {
    for command in [
        "cargo test -p core",
        "cargo test --workspace --lib",
        "cargo test",
        "cargo test --workspace parser",
    ] {
        let workflow = format!("jobs:\n  verify:\n    steps:\n      - run: {command}\n");
        let dir = repo(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"core\"]"),
            ("core/Cargo.toml", "[package]\nname = \"core\""),
            ("core/src/lib.rs", ""),
            (".github/workflows/check.yml", &workflow),
        ])?;
        let value = report(&dir, &["init"])?;
        let gates = value["policy"]["gates"].as_array().unwrap();
        assert!(
            gates
                .iter()
                .any(|gate| gate["operation"]["args"] == json!(["test", "--workspace"])),
            "{command}"
        );
    }
    Ok(())
}
