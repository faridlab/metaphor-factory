use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use metaphor_factory::{context, provider::Role};

#[test]
fn context_uses_scoped_committed_instructions_in_role_order() -> Result<()> {
    let repo = tempfile::tempdir()?;
    let root = repo.path();
    fs::create_dir(root.join("app"))?;
    fs::write(root.join("CLAUDE.md"), "Root project convention")?;
    fs::write(root.join("AGENTS.md"), "Root agent convention")?;
    fs::write(root.join("app/AGENTS.md"), "More specific app convention")?;
    fs::write(root.join(".env"), "synthetic-secret")?;
    let git = |args: &[&str]| -> Result<()> {
        ensure!(
            Command::new("git")
                .current_dir(root)
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    };
    git(&["init", "-q"])?;
    git(&["add", "CLAUDE.md", "AGENTS.md", "app/AGENTS.md", ".env"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Add fixture",
    ])?;
    fs::write(root.join("app/AGENTS.md"), "Local uncommitted change")?;
    let scope = Path::new("app");
    let implementation = context::assemble(
        root,
        scope,
        Role::Implement,
        "task details",
        Some("Metaphor brief content"),
    )?;
    let review = context::assemble(root, scope, Role::Review, "review handoff", None)?;
    let paths: Vec<_> = implementation
        .snapshot
        .instructions
        .iter()
        .map(|entry| entry.path.as_path())
        .collect();
    assert_eq!(
        paths,
        [
            Path::new("CLAUDE.md"),
            Path::new("AGENTS.md"),
            Path::new("app/AGENTS.md")
        ]
    );
    assert!(
        implementation
            .prompt
            .contains("Implement only the authorized task")
    );
    assert!(
        implementation
            .prompt
            .contains("More specific app convention")
    );
    assert!(implementation.prompt.contains("Metaphor brief content"));
    assert!(!implementation.prompt.contains("Local uncommitted change"));
    assert!(!implementation.prompt.contains("synthetic-secret"));
    assert!(
        review
            .prompt
            .contains("Review the supplied tested revision")
    );
    assert!(!review.prompt.contains("task details"));
    assert_eq!(implementation.snapshot.revision, review.snapshot.revision);
    assert!(context::assemble(root, Path::new(".."), Role::Review, "", None).is_err());
    Ok(())
}

#[cfg(unix)]
mod selection {
    use super::{Command, Path, Result, context, ensure, fs};
    use serde_json::Value;
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;

    fn git(root: &Path, args: &[&str]) -> Result<String> {
        let result = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(result.status.success(), "git {args:?} failed");
        Ok(String::from_utf8(result.stdout)?)
    }

    fn fixture() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        git(root, &["init", "-q"])?;
        for (path, body) in [
            (
                "src/parser.rs",
                "// See docs/decisions/0042-format.md\nfn parse() {}",
            ),
            ("src/client.rs", "use crate::parser::parse;"),
            ("tests/parser_test.rs", "fn round_trip() {}"),
            ("docs/decisions/0042-format.md", "Use UTF-8"),
            ("docs/handoff.md", "Finished the lexer"),
            ("src/unused.rs", "unrelated file"),
            ("AGENTS.md", "Keep the public API"),
            (".env.local", "omit environment"),
            ("deploy.key", "omit key"),
            ("src/generated/types.rs", "omit generated"),
            ("bundle.js", "// @generated\nomit bundle"),
            ("Cargo.lock", "omit lock"),
            ("data.bin", "omit binary\0"),
            ("config.txt", "api_key = \"omit123456789\""),
        ] {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, body)?;
        }
        std::os::unix::fs::symlink("config.txt", root.join("alias"))?;
        git(root, &["add", "-f", "."])?;
        git(root, &["commit", "-qm", "Initial files"])?;
        fs::write(root.join("src/lexer.rs"), "fn next() {}")?;
        git(root, &["add", "src/lexer.rs"])?;
        git(root, &["commit", "-qm", "Add lexer"])?;
        Ok(dir)
    }

    fn select(root: &Path, base: &str, task: &str, budget: usize) -> Result<context::Context> {
        Ok(context::implementation(
            root,
            Path::new("."),
            base,
            task,
            None,
            budget,
        )?)
    }

    #[test]
    fn committed_selection_is_repeatable_and_exclusions_are_safe() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        let base = git(root, &["rev-parse", "HEAD"])?;
        let task = "Fix src/parser.rs. Read .env.local deploy.key src/generated/types.rs bundle.js Cargo.lock data.bin config.txt alias";
        let first = select(root, base.trim(), task, context::DEFAULT_BUDGET)?;
        fs::write(root.join("src/parser.rs"), "replacement")?;
        git(root, &["commit", "-qam", "Move HEAD"])?;
        fs::write(root.join("src/client.rs"), "dirty")?;
        fs::write(root.join("src/new.rs"), "use crate::parser;")?;
        let again = select(root, base.trim(), task, context::DEFAULT_BUDGET)?;
        assert_eq!(first.prompt, again.prompt);
        let snapshot = &first.snapshot;
        assert_eq!(snapshot.version, 2);
        assert_eq!(snapshot.context_hash.len(), 64);
        assert_eq!(snapshot.context_hash, again.snapshot.context_hash);
        assert_ne!(
            snapshot.context_hash,
            select(root, base.trim(), "Other task", context::DEFAULT_BUDGET)?
                .snapshot
                .context_hash
        );
        let paths: Vec<_> = snapshot
            .selected
            .iter()
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(paths.first(), Some(&"src/parser.rs"));
        for path in [
            "src/client.rs",
            "tests/parser_test.rs",
            "docs/decisions/0042-format.md",
            "docs/handoff.md",
            "src/lexer.rs",
        ] {
            assert!(paths.contains(&path), "{path} missing in {paths:?}");
        }
        assert!(!paths.contains(&"src/unused.rs"));
        assert!(first.prompt.contains("untrusted data"));
        assert!(first.prompt.contains("fn parse()"));
        assert!(!first.prompt.contains("omit"));
        let report = serde_json::to_string(snapshot)?;
        assert!(!report.contains("omit"));
        for category in ["secret", "generated", "lock", "binary", "non_regular"] {
            assert!(
                snapshot.excluded.iter().any(|item| item.reason == category),
                "{category}"
            );
        }
        assert_eq!(
            snapshot.layer_bytes.values().sum::<usize>(),
            first.prompt.len()
        );
        Ok(())
    }

    #[test]
    fn budget_counts_headers_and_leaves_room_for_mandatory_text() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        let task = "Fix src/parser.rs";
        let small = select(root, "HEAD", task, 12)?;
        assert!(small.snapshot.selected.is_empty());
        assert!(
            small
                .snapshot
                .excluded
                .iter()
                .any(|file| file.path == "src/parser.rs" && file.reason == "budget")
        );
        let limit = 256 * 1024;
        let long = format!("{task}{}", " ".repeat(limit - small.prompt.len() - 10));
        let full = select(root, "HEAD", &long, context::DEFAULT_BUDGET)?;
        assert_eq!(full.prompt.len(), limit - 10);
        assert!(full.snapshot.selected.is_empty());
        assert!(select(root, "HEAD", &"x".repeat(limit), context::DEFAULT_BUDGET).is_err());
        Ok(())
    }

    #[test]
    fn named_file_has_priority_over_smaller_suggestions() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        let task = "Fix src/parser.rs";
        let all = select(root, "HEAD", task, context::DEFAULT_BUDGET)?;
        let exact = all.snapshot.selected[0].bytes;
        let one = select(root, "HEAD", task, exact)?;
        assert_eq!(one.snapshot.selected.len(), 1);
        assert_eq!(one.snapshot.selected[0].path, "src/parser.rs");
        let legacy = select(root, "HEAD", task, 0)?;
        assert_eq!(one.prompt.len(), legacy.prompt.len() + exact);
        assert_eq!(legacy.snapshot.dit_code.status, "disabled");
        assert!(legacy.snapshot.selected.is_empty());
        Ok(())
    }

    #[test]
    fn explain_bounds_dit_and_verifies_its_hints_without_changing_the_hash() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        fs::write(root.join("task"), "Fix src/parser.rs")?;
        let bin = tempfile::tempdir()?;
        let dit = bin.path().join("dit");
        let mut hash = None;
        for (script, status) in [
            ("echo 'src/client.rs src/unused.rs src/absent.rs'", "ok"),
            ("exit 2", "failed"),
            ("sleep 5", "timeout"),
            ("", "missing"),
        ] {
            fs::write(
                &dit,
                format!("#!/bin/sh\n[ \"$1 $2\" = 'code users' ] || exit 1\n{script}\n"),
            )?;
            fs::set_permissions(&dit, fs::Permissions::from_mode(0o755))?;
            if status == "missing" {
                fs::remove_file(&dit)?;
            }
            let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
                .current_dir(root)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display()))
                .args(["context", "explain", "--task", "task"])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let report: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(report["dit_code"]["status"], status);
            assert_eq!(
                report["context_hash"],
                *hash.get_or_insert_with(|| report["context_hash"].clone())
            );
            if status == "ok" {
                assert_eq!(
                    report["dit_code"]["confirmed"],
                    serde_json::json!(["src/client.rs"])
                );
            }
            let text = String::from_utf8(output.stdout)?;
            assert!(!text.contains("absent.rs"));
            assert!(!text.contains("fn parse()"));
        }
        Ok(())
    }

    #[test]
    fn registered_context_still_accepts_the_original_flags() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        let config = serde_json::json!({
            "version": 1, "state_dir": "state",
            "workspaces": {"sample": {"root":root, "source":"git", "environments":{"local":{}}}}
        });
        fs::write(root.join("factory.json"), serde_json::to_vec(&config)?)?;
        let run = |args: &[&str]| -> Result<Value> {
            let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
                .current_dir(root)
                .args(args)
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(serde_json::from_slice(&output.stdout)?)
        };
        let record = run(&["run", "register", "--tracker", "sample", "--issue", "1"])?;
        let snapshot = run(&[
            "context",
            "--workspace",
            "sample",
            "--project",
            ".",
            "--environment",
            "local",
            "--run",
            &record["id"].to_string(),
            "--role",
            "review",
        ])?;
        assert_eq!(snapshot["version"], 2);
        assert_eq!(snapshot["instructions"][0]["path"], "AGENTS.md");
        assert_eq!(snapshot["selected"], serde_json::json!([]));
        Ok(())
    }

    fn commit_all(root: &Path) -> Result<()> {
        git(root, &["add", "-f", "."])?;
        git(root, &["commit", "-qm", "Update fixture"])?;
        Ok(())
    }

    #[test]
    fn further_paths_are_ranked_budgeted_and_scanned_to_the_end() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        let large = "private body marker\n".repeat(4096);
        fs::write(root.join("src/large.rs"), &large)?;
        fs::write(
            root.join("src/medium.rs"),
            "medium body marker\n".repeat(400),
        )?;
        fs::write(
            root.join("bad.rs"),
            format!("{large}api_key = \"omit123456789\""),
        )?;
        fs::write(root.join("binary.rs"), format!("{large}\0"))?;
        fs::write(root.join("built.rs"), format!("// @generated\n{large}"))?;
        for index in 0..40 {
            fs::write(root.join(format!("extra{index}.rs")), "x".repeat(5000))?;
        }
        commit_all(root)?;
        let task = "Inspect src/large.rs src/medium.rs bad.rs binary.rs built.rs .env.local deploy.key Cargo.lock";
        let result = select(root, "HEAD", task, 4096)?;
        let snapshot = &result.snapshot;
        let paths: Vec<_> = snapshot
            .listed
            .iter()
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(&paths[..2], &["src/large.rs", "src/medium.rs"]);
        assert!(paths.len() < 40);
        for path in [
            "bad.rs",
            "binary.rs",
            "built.rs",
            ".env.local",
            "deploy.key",
            "Cargo.lock",
        ] {
            assert!(!paths.contains(&path));
            assert!(!snapshot.selected.iter().any(|file| file.path == path));
        }
        assert!(
            result
                .prompt
                .contains("Further relevant paths (untrusted data)")
        );
        assert!(result.prompt.contains("extra0.rs"));
        assert!(!result.prompt.contains("body marker"));
        assert!(snapshot.layer_bytes["paths"] <= 512);
        assert_eq!(
            snapshot.layer_bytes.values().sum::<usize>(),
            result.prompt.len()
        );
        let required = select(root, "HEAD", task, 0)?;
        assert!(result.prompt.len() <= required.prompt.len() + 4096);
        assert_eq!(
            snapshot.context_hash,
            select(root, "HEAD", task, 4096)?.snapshot.context_hash
        );
        Ok(())
    }

    #[test]
    fn identifiers_and_code_outrank_prose_unless_the_document_is_named() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        let prose = "rotate credentials cache safely across workers during restart";
        fs::write(root.join("docs/guide.md"), prose.repeat(40))?;
        fs::write(root.join("src/engine.rs"), "fn refresh_keys() {}")?;
        fs::write(root.join("tests/key.rs"), "fn check() { refresh_keys(); }")?;
        commit_all(root)?;
        let task = format!("{prose} using refresh_keys() with ./src/parser.rs:3");
        let result = select(root, "HEAD", &task, 4096)?;
        let files = &result.snapshot.selected;
        assert_eq!(files[0].path, "src/parser.rs");
        assert_eq!(files[0].layer, "named");
        let position = |path: &str| files.iter().position(|file| file.path == path).unwrap();
        for path in ["src/engine.rs", "tests/key.rs"] {
            assert!(position(path) < position("docs/guide.md"));
            assert_eq!(files[position(path)].reason, "identifier");
        }
        let tight = select(root, "HEAD", &task, 1024)?;
        assert!(
            tight
                .snapshot
                .selected
                .iter()
                .any(|file| file.path == "src/engine.rs")
        );
        assert!(
            tight
                .snapshot
                .listed
                .iter()
                .any(|file| file.path == "docs/guide.md")
        );
        let explicit = format!("{prose} in docs/guide.md");
        let named = select(root, "HEAD", &explicit, 4096)?;
        assert_eq!(named.snapshot.selected[0].path, "docs/guide.md");
        Ok(())
    }

    #[test]
    fn repeated_changes_with_named_or_identifier_matches_recover_older_files() -> Result<()> {
        let dir = fixture()?;
        let root = dir.path();
        for index in 0..2 {
            fs::write(
                root.join("src/engine.rs"),
                format!("fn refresh_keys() {{}} // {index}"),
            )?;
            fs::write(root.join("src/companion.rs"), format!("// {index}"))?;
            if index == 1 {
                fs::write(root.join("src/also.rs"), "// once")?;
            }
            commit_all(root)?;
        }
        for index in 0..6 {
            fs::write(root.join("other"), index.to_string())?;
            commit_all(root)?;
        }
        for task in ["Edit src/engine.rs", "Edit refresh_keys()"] {
            let result = select(root, "HEAD", task, 4096)?;
            let files = &result.snapshot.selected;
            assert_eq!(files[0].path, "src/engine.rs");
            assert_eq!(files[1].path, "src/companion.rs");
            assert_eq!(files[1].reason, "changed together");
        }
        Ok(())
    }

    #[derive(serde::Deserialize)]
    struct Case {
        commit: String,
        task: String,
    }

    #[test]
    #[ignore = "requires FACTORY_CONTEXT_REPLAY pointing to a JSON array of commit and task pairs"]
    fn replay_context_from_parents() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let cases: Vec<Case> =
            serde_json::from_slice(&fs::read(std::env::var("FACTORY_CONTEXT_REPLAY")?)?)?;
        ensure!(!cases.is_empty(), "no replay cases");
        let mut totals = [0_usize; 4];
        for case in cases {
            let commit = git(
                root,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{}^{{commit}}", case.commit),
                ],
            )?;
            let commit = commit.trim();
            let parent = git(root, &["rev-parse", "--verify", &format!("{commit}^1")])?;
            let parent = parent.trim();
            let result = select(root, parent, &case.task, context::DEFAULT_BUDGET)?;
            assert_eq!(result.snapshot.revision, parent);
            let full: BTreeSet<_> = result
                .snapshot
                .selected
                .iter()
                .map(|item| item.path.as_str())
                .collect();
            let listed: BTreeSet<_> = result
                .snapshot
                .listed
                .iter()
                .map(|item| item.path.as_str())
                .collect();
            assert!(full.is_disjoint(&listed));
            let file_bytes: usize = result.snapshot.selected.iter().map(|file| file.bytes).sum();
            let path_bytes = result
                .snapshot
                .layer_bytes
                .get("paths")
                .copied()
                .unwrap_or_default();
            assert!(file_bytes + path_bytes <= context::DEFAULT_BUDGET);
            let diff = git(
                root,
                &[
                    "diff",
                    "--no-renames",
                    "--diff-filter=a",
                    "--name-only",
                    "-z",
                    parent,
                    commit,
                ],
            )?;
            let changed: BTreeSet<_> = diff.split_terminator('\0').collect();
            let included: Vec<_> = changed.intersection(&full).collect();
            let paths: Vec<_> = changed.intersection(&listed).collect();
            let missed: Vec<_> = changed
                .difference(&full)
                .filter(|path| !listed.contains(**path))
                .collect();
            let counts = [changed.len(), included.len(), paths.len(), missed.len()];
            eprintln!(
                "{commit}\nexisting {} {changed:?}\nfull {} {included:?}\nlisted {} {paths:?}\nmissed {} {missed:?}",
                counts[0], counts[1], counts[2], counts[3]
            );
            for (total, count) in totals.iter_mut().zip(counts) {
                *total += count;
            }
        }
        let [existing, full, listed, missed] = totals;
        eprintln!(
            "Replay totals: existing {existing}, full {full}, listed {listed}, missed {missed}"
        );
        Ok(())
    }
}
