use std::fs;
use std::path::Path;
use std::sync::{Arc, atomic::Ordering, mpsc};
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use super::{
    Job, VERSION, compare, compare_run,
    scan::{Budget, Scan},
};
use crate::{git, worktree::Changes};

fn repository() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    git::output(dir.path(), &["init", "-q"])?;
    Ok(dir)
}

fn commit(root: &Path) -> Result<String> {
    git::output(root, &["add", "--all"])?;
    git::output(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Update fixture",
        ],
    )?;
    Ok(git::text(root, &["rev-parse", "HEAD"])?.trim().to_owned())
}

fn start(root: &Path, base: &str, tip: &str) -> Result<Job> {
    Ok(Job::start(
        root,
        &Changes {
            base: base.to_owned().try_into()?,
            tested: tip.to_owned().try_into()?,
            files: Vec::new(),
        },
    ))
}

#[test]
fn crossing_the_file_limit_returns_only_a_partial_note() -> Result<()> {
    let dir = repository()?;
    let root = dir.path();
    for i in 0..512 {
        fs::write(root.join(format!("module_{i}.rs")), "")?;
    }
    let base = commit(root)?;
    fs::write(root.join("large.rs"), "\n".repeat(1_001))?;
    let tip = commit(root)?;
    let job = start(root, &base, &tip)?;
    let early = job.result.recv_timeout(Duration::from_secs(15))?;
    assert!(!job.small.load(Ordering::Acquire));
    let prompt = Job::review_note(Some(&early));
    let (sample, note) = job.finish(Some(early), &base, &tip);
    assert!(sample.is_none());
    let note = note.unwrap();
    assert_eq!(note["status"], "partial", "{note}");
    assert!(note["reason"].as_str().unwrap().contains("512, found 513"));
    let explanation = note["not_compared"].as_str().unwrap();
    for word in ["totals", "trend", "queue", "health compare", "120 s"] {
        assert!(explanation.contains(word), "{explanation}");
    }
    assert_eq!(
        note["added"]["long_files"][0]["sites"][0]["path"],
        "large.rs"
    );
    assert_eq!(
        prompt,
        Some(json!({
            "version": VERSION, "base": base, "revision": tip, "added": note["added"]
        }))
    );

    // Only the base is over the limit. Removing the long file adds nothing.
    let job = start(root, &tip, &base)?;
    let early = job.result.recv_timeout(Duration::from_secs(15))?;
    assert_eq!(Job::review_note(Some(&early)), None);
    let (sample, note) = job.finish(Some(early), &tip, &base);
    assert!(sample.is_none());
    let note = note.unwrap();
    assert_eq!(note["status"], "partial");
    assert_eq!(note["added"], json!({}));
    Ok(())
}

#[test]
fn small_run_keeps_the_full_comparison_and_note_bytes() -> Result<()> {
    let dir = repository()?;
    let root = dir.path();
    fs::write(root.join("a.rs"), "")?;
    let base = commit(root)?;
    fs::write(root.join("a.rs"), "\n".repeat(1_001))?;
    let tip = commit(root)?;
    let expected = compare(root, &base, &tip)?;
    let job = start(root, &base, &tip)?;
    let early = job.result.recv_timeout(Duration::from_secs(15))?;
    assert!(job.small.load(Ordering::Acquire));
    assert_eq!(Job::review_note(Some(&early)), expected.note());
    let (sample, note) = job.finish(Some(early), &base, &tip);
    assert_eq!(
        serde_json::to_vec(&sample.unwrap())?,
        serde_json::to_vec(&expected)?
    );
    assert_eq!(
        serde_json::to_vec(&note)?,
        serde_json::to_vec(&expected.note())?
    );
    Ok(())
}

fn function(statement: &str) -> String {
    format!("fn apply() {{\n{}}}\n", statement.repeat(24))
}

fn added_set(mut added: Value) -> Value {
    let copies = added["copies"].as_array_mut().unwrap();
    for copy in copies.iter_mut() {
        copy.as_object_mut().unwrap().remove("existing");
    }
    copies.sort_by_key(Value::to_string);
    added
}

#[test]
fn changed_files_find_the_same_additions_as_a_full_comparison() -> Result<()> {
    let dir = repository()?;
    let root = dir.path();
    let original = function("process();\n");
    let grouped = function("x += 1;\n");
    fs::write(root.join("original.rs"), &original)?;
    fs::write(root.join("edit.rs"), &grouped)?;
    fs::write(root.join("move.rs"), &grouped)?;
    fs::write(root.join("a.ts"), "import './b';\n")?;
    fs::write(root.join("b.ts"), "export {};\n")?;
    commit(root)?;
    // These blobs end up unchanged, but their history counts cross the threshold.
    let base = commit_activity(root, 0)?;
    for i in 1..8 {
        commit_activity(root, i)?;
    }
    commit_activity(root, 0)?;
    fs::write(root.join("copy.rs"), &original)?;
    for path in ["pair_a.rs", "pair_b.rs"] {
        fs::write(root.join(path), function("let result = a * b;\n"))?;
    }
    fs::write(root.join("edit.rs"), grouped.replacen('+', "-", 1))?;
    fs::rename(root.join("move.rs"), root.join("renamed.rs"))?;
    fs::write(root.join("b.ts"), "import './a';\n")?;
    fs::write(
        root.join("large.rs"),
        format!("fn tall() {{\n{}}}\n", "\n".repeat(1_000)),
    )?;
    let tip = commit(root)?;
    let full = compare(root, &base, &tip)?;
    let added = serde_json::to_value(Scan::new(root, Budget::CHANGED).changed(&base, &tip)?)?;
    for key in ["long_files", "long_functions", "cycles", "frequent_files"] {
        assert_eq!(added[key].as_array().unwrap().len(), 1, "{key}");
    }
    assert_eq!(added["frequent_files"][0]["sites"][0]["path"], "busy.rs");
    let copies = added["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 3);
    let first = copies
        .iter()
        .find(|item| item["sites"][0]["path"] == "copy.rs")
        .unwrap();
    assert_eq!(first["existing"][0]["path"], "original.rs");
    assert_eq!(
        added_set(added),
        added_set(serde_json::to_value(full.added)?)
    );
    Ok(())
}

#[test]
fn only_surviving_matches_in_the_same_tree_supply_copy_context() -> Result<()> {
    let dir = repository()?;
    let root = dir.path();
    let original = function("x += 1;\n");
    let removed = function("send();\n");
    fs::write(root.join("original.rs"), &original)?;
    fs::write(root.join("removed.rs"), &removed)?;
    let base = commit(root)?;
    // The original is still a singleton in the base and a query in the result.
    fs::write(
        root.join("original.rs"),
        format!("// moved lines\n{original}"),
    )?;
    fs::write(root.join("similar.rs"), original.replacen('+', "-", 1))?;
    fs::remove_file(root.join("removed.rs"))?;
    fs::write(root.join("alone.rs"), format!("// separate\n{removed}"))?;
    let tip = commit(root)?;
    let full = compare(root, &base, &tip)?;
    let added = serde_json::to_value(Scan::new(root, Budget::CHANGED).changed(&base, &tip)?)?;
    assert_eq!(added["copies"].as_array().unwrap().len(), 1);
    assert_eq!(added["copies"][0]["sites"][0]["path"], "similar.rs");
    assert_eq!(added["copies"][0]["existing"][0]["path"], "original.rs");
    assert_eq!(added, serde_json::to_value(full.added)?);
    Ok(())
}

fn commit_activity(root: &Path, number: usize) -> Result<String> {
    fs::write(root.join("busy.rs"), format!("// {number}\n"))?;
    fs::write(root.join("binary.rs"), format!("\0{number}"))?;
    commit(root)
}

#[test]
fn full_timeout_gets_a_fresh_budget_and_a_second_failure_reports_both_limits() -> Result<()> {
    let dir = repository()?;
    let root = dir.path();
    fs::write(root.join("a.rs"), "1234")?;
    let base = commit(root)?;
    fs::write(root.join("b.rs"), "5678")?;
    let tip = commit(root)?;
    let attempt = |budget| {
        compare_run(
            root,
            &base,
            &tip,
            || {},
            Budget {
                seconds: 0,
                ..Budget::RUN
            },
            budget,
        )
    };
    let (send, result) = mpsc::channel();
    let job = Job {
        small: Arc::default(),
        result,
        started: std::time::Instant::now(),
    };
    assert!(job.for_review().is_none());
    send.send(attempt(Budget::CHANGED)).unwrap();
    let (sample, note) = job.finish(None, &base, &tip);
    assert!(sample.is_none());
    let note = note.unwrap();
    assert_eq!(note["status"], "partial", "{note}");
    assert!(note["reason"].as_str().unwrap().contains("time limit 0 s"));
    let limited = Budget {
        tree_bytes: Some(7),
        ..Budget::CHANGED
    };
    let failure = attempt(limited);
    let (sample, note) = job.finish(Some(failure), &base, &tip);
    assert!(sample.is_none());
    let note = note.unwrap();
    assert_eq!(note["status"], "skipped");
    let reason = note["reason"].as_str().unwrap();
    for detail in ["time limit 0 s", "tree source limit 7 bytes", "8 bytes"] {
        assert!(reason.contains(detail), "{reason}");
    }
    Ok(())
}
