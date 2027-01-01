#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.org",
        ])
        .args(args)
        .output()?;
    ensure!(output.status.success(), "git {args:?} failed");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn commit(root: &Path) -> Result<String> {
    git(root, &["add", "-A"])?;
    git(root, &["commit", "-qm", "Small change"])?;
    git(root, &["rev-parse", "HEAD"])
}

fn factory(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["--config", "../factory.json", "health"])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn sample(root: &Path, revision: &str) -> Result<Value> {
    Ok(serde_json::from_slice(&factory(
        root,
        &[
            "measure",
            "--workspace",
            "demo",
            "--project",
            ".",
            "--environment",
            "local",
            "--revision",
            revision,
        ],
    )?)?)
}

#[test]
fn ten_changes_show_decay_without_charging_an_unrelated_edit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    fs::create_dir(&root)?;
    git(&root, &["init", "-q"])?;
    fs::write(
        dir.path().join("factory.json"),
        r#"{"version":1,"state_dir":"state",
        "workspaces":{"demo":{"root":"repo","source":"git","environments":{"local":{}}}}}"#,
    )?;
    let original = format!("fn first() {{\n{}}}\n", "    process();\n".repeat(105));
    fs::write(
        root.join("old.rs"),
        format!("{original}{}", "\n".repeat(950)),
    )?;
    fs::write(root.join("a.ts"), "import './b.ts';\n")?;
    fs::write(root.join("b.ts"), "export {};\n")?;
    let base = commit(&root)?;
    let first = sample(&root, &base)?;
    assert_eq!(first["totals"]["long_files"], 1);
    assert_eq!(first["totals"]["long_functions"], 1);
    let mut tip = base.clone();
    for i in 1..=10 {
        fs::write(root.join("busy.rs"), format!("const VALUE: i32 = {i};\n"))?;
        if i == 4 {
            fs::write(root.join("b.ts"), "import './a.ts';\n")?;
        }
        if i == 7 {
            fs::write(root.join("copy.rs"), original.replace("first", "second"))?;
        }
        tip = commit(&root)?;
        let report = sample(&root, &tip)?;
        assert_eq!(report["totals"]["cycles"], u32::from(i >= 4));
        assert_eq!(report["totals"]["copies"], 2 * u32::from(i >= 7));
        assert_eq!(report["changes"]["busy.rs"], i);
    }
    let args = ["compare", "--base", &base, "--revision", &tip];
    let bytes = factory(&root, &args)?;
    fs::write(root.join("copy.rs"), "uncommitted")?;
    assert_eq!(bytes, factory(&root, &args)?);
    let diff: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(diff["added"]["cycles"][0]["sites"][0]["path"], "a.ts");
    let copies = diff["added"]["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0]["sites"].as_array().unwrap().len(), 1);
    assert_eq!(copies[0]["sites"][0]["path"], "copy.rs");
    assert_eq!(copies[0]["existing"][0]["path"], "old.rs");
    assert_eq!(diff["added"]["frequent_files"][0]["value"], 10);
    assert!(diff["added"].get("long_files").is_none());
    git(&root, &["restore", "copy.rs"])?;
    fs::write(root.join("other.rs"), "fn separate() {}\n")?;
    let unrelated = commit(&root)?;
    let change: Value = serde_json::from_slice(&factory(&root, &["compare", "--base", &tip])?)?;
    assert_eq!(change["added"], json!({}));
    sample(&root, &unrelated)?;
    sample(&root, &unrelated)?;
    let trend = || -> Result<Value> {
        Ok(serde_json::from_slice(&factory(
            &root,
            &["trend", "--workspace", "demo", "--project", "."],
        )?)?)
    };
    let history = trend()?;
    assert_eq!(history["points"].as_array().unwrap().len(), 12);
    assert_eq!(history["points"][7]["totals"]["copies"], 2);
    assert_eq!(history["places"].as_array().unwrap().len(), 3);
    let week = history["weeks"].as_array().unwrap().last().unwrap();
    assert_eq!(week["revision"], unrelated);
    assert_eq!(week["places"], history["places"]);
    assert_eq!(
        history["points"][7]["files"]["copies"],
        json!(["copy.rs", "old.rs"])
    );
    assert_eq!(history["places"][0]["proposal"]["status"], "backlog");
    rusqlite::Connection::open(dir.path().join("state/factory.sqlite3"))?
        .execute("UPDATE health_weeks SET week=date(week,'-7 days')", [])?;
    fs::remove_file(root.join("copy.rs"))?;
    fs::write(root.join("old.rs"), "fn first() {}\n")?;
    fs::write(root.join("b.ts"), "// import './a.ts';\nexport {};\n")?;
    let improved = commit(&root)?;
    let report = sample(&root, &improved)?;
    for key in ["long_files", "long_functions", "copies", "cycles"] {
        assert_eq!(report["totals"][key], 0);
    }
    let repaired = trend()?;
    assert_eq!(repaired["points"][12]["totals"]["cycles"], 0);
    assert_eq!(
        repaired["weeks"].as_array().unwrap().last().unwrap()["delta"]["copies"],
        -2
    );
    sample(&root, &unrelated)?;
    let restored = trend()?;
    assert_eq!(restored["points"].as_array().unwrap().len(), 13);
    assert_eq!(restored["places"], history["places"]);
    Ok(())
}

#[test]
fn standalone_measure_reads_only_the_commit_and_resolves_only_local_imports() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git(root, &["init", "-q"])?;
    fs::write(root.join("a.ts"), "import './b';\n")?;
    fs::write(
        root.join("b.ts"),
        "import type { T } from './a';\nimport 'a';\n",
    )?;
    fs::write(
        root.join("generated.rs"),
        format!("// @generated\n{}", "\n".repeat(1200)),
    )?;
    commit(root)?;
    fs::write(root.join("b.ts"), "import './a';\n")?;
    let result: Value = serde_json::from_slice(&factory(root, &["measure"])?)?;
    assert_eq!(result["totals"]["cycles"], 0);
    assert_eq!(result["totals"]["long_files"], 0);
    assert!(!root.join("state").exists());
    Ok(())
}

#[test]
fn project_limit_explains_why_only_the_labelled_repair_advances() -> Result<()> {
    use metaphor_factory::{run::TaskRef, store::Store};
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    fs::create_dir(&root)?;
    git(&root, &["init", "-q"])?;
    fs::write(root.join("old.rs"), "\n".repeat(1050))?;
    let revision = commit(&root)?;
    let config = dir.path().join("factory.json");
    let mut settings = json!({"version":1,"state_dir":"state",
        "workspaces":{"demo":{"root":"repo","source":"git","environments":{"local":{}}}}});
    fs::write(&config, serde_json::to_vec(&settings)?)?;
    sample(&root, &revision)?;
    let db = Store::open_for_write(&dir.path().join("state/factory.sqlite3"))?;
    fs::create_dir(root.join(".dit"))?;
    fs::write(root.join(".dit/config.yaml"), "")?;
    for number in 1..=2_u32 {
        let run = db
            .register(TaskRef::new("fixture".into(), number.try_into()?)?)?
            .id;
        let request = json!({"spec":{"target":{"workspace":"demo","project":".","environment":"local"},
            "base":revision,"policy":"absent","task":"absent"},"tracker_path":root,
            "fingerprint":vec![0;32]});
        db.enqueue_run(run, &format!("{number:026}"), &request.to_string())?;
    }
    let dit = dir.path().join("dit");
    fs::write(
        &dit,
        r#"#!/bin/sh
case "$*" in
  *'ai page '*)
    case "$3" in
      *1) number=1; label=feature ;;
      *2) number=2; label=repair ;;
      *) exit 2 ;;
    esac
    printf '{"schema":"dit.issue-context","version":1,"issue":{"number":%s,"id":"%s","status":"todo","labels":["%s"]}}\n' "$number" "$3" "$label" ;;
  *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&dit, fs::Permissions::from_mode(0o755))?;
    let queue = |view| -> Result<Vec<Value>> {
        let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .env(
                "PATH",
                format!("{}:{}", dir.path().display(), std::env::var("PATH")?),
            )
            .args(["--config", config.to_str().unwrap(), "queue", view])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::Deserializer::from_slice(&output.stdout)
            .into_iter()
            .collect::<serde_json::Result<_>>()?)
    };
    assert_eq!(queue("decisions")?[0], json!([]));
    settings["health_limits"] = json!([{"workspace":"demo","project":".","repair_label":"repair","limits":{"long_files":0}}]);
    fs::write(&config, serde_json::to_vec(&settings)?)?;
    let decisions = &queue("decisions")?[0];
    assert_eq!(decisions[0]["reason"], "health_limit");
    assert_eq!(decisions[0]["exceeded"]["long_files"]["actual"], 1);
    assert_eq!(
        decisions[0]["exceeded"]["long_files"]["files"],
        json!(["old.rs"])
    );
    let limits = serde_json::from_value(json!({"long_files":0}))?;
    assert!(db.health_excess("demo", "other", &limits)?.is_none());
    assert!(db.health_excess("other", ".", &limits)?.is_none());
    assert_eq!(decisions[1]["reason"], "health_repair");
    let list = &queue("list")?[0];
    assert_eq!(list[0]["hold_reason"], "health_limit");
    // The missing inputs stop the repair at preflight. The feature must never reach it.
    queue("work")?;
    let items = db.queue_items()?;
    assert!(items[0].hold_reason.is_none());
    assert_eq!(items[1].hold_reason.as_deref(), Some("inputs_unavailable"));
    settings["health_limits"][0]["limits"]["long_files"] = json!(1);
    fs::write(&config, serde_json::to_vec(&settings)?)?;
    assert_eq!(queue("decisions")?[0], json!([]));
    Ok(())
}

#[test]
fn moved_lines_and_ambiguous_imports_do_not_create_new_findings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git(root, &["init", "-q"])?;
    let body = format!("fn apply() {{\n{}}}\n", "    process();\n".repeat(105));
    fs::write(root.join("logic.rs"), &body)?;
    fs::write(root.join("copy.rs"), body.replace("apply", "calculate"))?;
    fs::write(root.join("a.ts"), "import './b';\n")?;
    fs::write(root.join("b.ts"), "import './a';\n")?;
    fs::write(root.join("b.tsx"), "export {};\n")?;
    let base = commit(root)?;
    fs::write(root.join("logic.rs"), format!("// context\n{body}"))?;
    let moved = commit(root)?;
    let change: Value = serde_json::from_slice(&factory(
        root,
        &["compare", "--base", &base, "--revision", &moved],
    )?)?;
    assert_eq!(change["result"]["totals"]["copies"], 2);
    assert_eq!(change["result"]["totals"]["cycles"], 0);
    assert_eq!(change["added"], json!({}));
    fs::rename(root.join("logic.rs"), root.join("moved.rs"))?;
    commit(root)?;
    let change: Value = serde_json::from_slice(&factory(root, &["compare", "--base", &moved])?)?;
    assert_eq!(change["added"], json!({}));
    fs::remove_file(root.join("b.tsx"))?;
    commit(root)?;
    let measured: Value = serde_json::from_slice(&factory(root, &["measure"])?)?;
    assert_eq!(measured["totals"]["cycles"], 1);
    Ok(())
}

// Vary operators as well as names so every file exercises the copy search.
// The last file deliberately repeats the first function.
fn synthetic_source(index: usize) -> String {
    use sha2::{Digest, Sha256};

    let mut source = String::from("fn calculate(x: i32) -> i32 { x");
    for byte in Sha256::digest(index.to_le_bytes()) {
        source.push(' ');
        source.push(['+', '-', '*', '/', '%', '|', '&', '^'][usize::from(byte & 7)]);
        source.push(' ');
        source.push_str(
            ["x", "1", "!x", "-x", "!2", "-3", "(x)", "(4)"][usize::from((byte >> 3) & 7)],
        );
    }
    source.push_str(" }\n// ");
    source.push_str(&"x".repeat(250));
    source.push('\n');
    source
}

// Build a history without checking out thousands of files.
fn synthetic_tree(root: &Path, count: usize) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;
    git(root, &["init", "-q"])?;
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = std::io::BufWriter::new(child.stdin.take().unwrap());
    writeln!(
        input,
        "commit refs/heads/fixture\nmark :1\ncommitter Test <test@example.org> 1000000000 +0000\ndata 4\nbase\n"
    )?;
    writeln!(
        input,
        "commit refs/heads/fixture\ncommitter Test <test@example.org> 1000000001 +0000\ndata 5\nfiles\nfrom :1"
    )?;
    for i in 0..count {
        let source = synthetic_source(i % (count - 1));
        writeln!(
            input,
            "M 100644 inline module_{i}.rs\ndata {}\n{source}",
            source.len()
        )?;
    }
    writeln!(input, "\ndone")?;
    input.flush()?;
    drop(input);
    ensure!(child.wait()?.success(), "cannot prepare synthetic history");
    git(root, &["rev-parse", "fixture"])
}

#[test]
fn measures_all_three_thousand_files_with_one_blob_and_one_history_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let revision = synthetic_tree(root, 3_000)?;
    let trace = root.join("commands.json");
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .env("GIT_TRACE2_EVENT", &trace)
        .args(["health", "measure", "--revision", &revision])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    let files = report["changes"].as_object().unwrap();
    assert_eq!(files.len(), 3_000);
    assert_eq!(report["totals"]["copies"], 2);
    assert!(files.values().all(|n| n == 1));
    let events = fs::read_to_string(trace)?;
    for command in ["cat-file", "log"] {
        let calls = events
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| {
                row["event"] == "start"
                    && row["argv"]
                        .as_array()
                        .is_some_and(|args| args.iter().any(|arg| arg == command))
            })
            .count();
        assert_eq!(calls, 1, "git {command}");
    }
    let diff: Value = serde_json::from_slice(&factory(
        root,
        &["compare", "--base", "fixture^", "--revision", &revision],
    )?)?;
    assert_eq!(diff["result"], report);
    Ok(())
}

#[test]
#[ignore = "release timing for the explicit health budget"]
fn time_twenty_thousand_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let revision = synthetic_tree(dir.path(), 20_000)?;
    let start = std::time::Instant::now();
    let report = metaphor_factory::health::measure(dir.path(), &revision)?;
    eprintln!("20,000 files in {:?}", start.elapsed());
    let report = serde_json::to_value(report)?;
    assert_eq!(report["changes"].as_object().unwrap().len(), 20_000);
    assert_eq!(report["totals"]["copies"], 2);
    Ok(())
}

#[test]
fn over_limit_tree_cannot_be_recorded_as_healthy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let revision = synthetic_tree(root, 20_001)?;
    let Err(failure) = metaphor_factory::health::measure(root, &revision) else {
        anyhow::bail!("oversized tree returned a partial measurement");
    };
    let message = failure.to_string();
    for expected in ["file limit", "20000", "20001", "smaller"] {
        assert!(message.contains(expected), "{message}");
    }
    Ok(())
}

#[test]
fn three_hundred_identical_functions_form_one_group_in_under_a_second() -> Result<()> {
    use metaphor_factory::{health, store::Store};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git(root, &["init", "-q"])?;
    let body = format!("fn calculate() {{\n{}}}\n", "    process();\n".repeat(20));
    for i in 0..300 {
        fs::write(root.join(format!("module_{i:03}.rs")), &body)?;
    }
    let base = commit(root)?;
    let start = std::time::Instant::now();
    let measurement = health::measure(root, &base)?;
    let report = serde_json::to_value(&measurement)?;
    let elapsed = start.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    assert_eq!(report["version"], 2);
    assert_eq!(report["totals"]["copies"], 300);
    let groups = report["evidence"]["copies"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["value"], 300);
    assert_eq!(groups[0]["sites"].as_array().unwrap().len(), 20);
    assert_eq!(groups[0]["omitted_sites"], 280);
    assert!(report.get("incomplete_coverage").is_none());

    fs::write(root.join("z_new.rs"), &body)?;
    let tip = commit(root)?;
    let comparison = health::compare(root, &base, &tip)?;
    let diff = serde_json::to_value(&comparison)?;
    assert_eq!(diff["base"], report);
    assert_eq!(diff["result"]["totals"]["copies"], 301);
    assert_eq!(
        diff["result"]["evidence"]["copies"][0]["omitted_sites"],
        281
    );
    let added = diff["added"]["copies"].as_array().unwrap();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["value"], 1);
    assert_eq!(added[0]["sites"].as_array().unwrap().len(), 1);
    assert_eq!(added[0]["sites"][0]["path"], "z_new.rs");
    assert_eq!(added[0]["existing"][0]["path"], "module_000.rs");
    assert!((1..=2).contains(&added[0]["existing"].as_array().unwrap().len()));
    let repaired = serde_json::to_value(health::compare(root, &tip, &base)?)?;
    assert_eq!(repaired["added"], json!({}));
    let db = Store::open_for_write(&root.join("state.sqlite3"))?;
    db.record_health("demo", ".", Some(&measurement), &comparison.result)?;
    let limits = serde_json::from_value(json!({"copies":300}))?;
    let limit = db.health_excess("demo", ".", &limits)?.unwrap();
    assert_eq!(limit["exceeded"]["copies"]["actual"], 301);
    assert_eq!(
        limit["exceeded"]["copies"]["files"]
            .as_array()
            .unwrap()
            .len(),
        301
    );
    let trend = db.health_trend("demo", ".", "repair")?;
    assert_eq!(trend["points"][1]["files"]["copies"][300], "z_new.rs");
    Ok(())
}
