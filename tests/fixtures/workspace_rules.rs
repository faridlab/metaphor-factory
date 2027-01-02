use super::super::{git, resume};
use super::{Case, PROGRAM, fs, install, json, register};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::Value;

const HEADING: &str = "Workspace rules set by the operator";
const TEXT: &str = "Use readable examples.";

fn save(case: &Case) -> Result<()> {
    fs::write(
        case.fixture.root.path().join("factory.json"),
        serde_json::to_vec(&case.config)?,
    )?;
    Ok(())
}

fn settings() -> Result<Case> {
    let mut case = Case::new("writer", "c-reader")?;
    case.config["workspace_rules"] = json!({"a":{"guidance":"rules.md"}});
    fs::write(case.fixture.root.path().join("rules.md"), TEXT)?;
    Ok(case)
}

#[test]
fn invalid_settings_and_unreadable_guidance_fail_closed() -> Result<()> {
    let mut case = settings()?;
    case.prepare()?;
    let f = &case.fixture;
    register(&case, false)?;
    let root = f.root.path();
    for invalid in [
        json!({}),
        json!({"dependency_review":false}),
        json!({"typo":true}),
        json!({"protected_paths":["../src"]}),
        json!({"protected_paths":["/src"]}),
        json!({"protected_paths":["src/./x"]}),
        json!({"protected_paths":["src\n"]}),
    ] {
        case.config["workspace_rules"]["a"] = invalid;
        save(&case)?;
        f.cli(&["workspace", "list"], Some("invalid configuration"))?;
    }
    case.config["workspace_rules"]["a"] = json!({"guidance":"rules.md"});
    save(&case)?;
    let mut draft = vec!["queue", "draft", "--tracker", "fixture", "--issue", "1"];
    draft.extend_from_slice(&case.args(true)[3..]);
    fs::write(
        root.join("catalog.json"),
        serde_json::to_vec(&f.cli(&draft, None)?)?,
    )?;
    let secret = format!("ghp_{}", "A7".repeat(20));
    for (path, bytes) in [
        ("missing", None),
        ("rules.md", Some(vec![0xff])),
        ("rules.md", Some(vec![])),
        ("rules.md", Some(vec![0])),
        ("rules.md", Some(vec![b'a'; 65537])),
        ("source/rules.md", Some(b"in checkout".to_vec())),
        ("rules.md", Some(secret.as_bytes().to_vec())),
    ] {
        case.config["workspace_rules"]["a"] = json!({"guidance":path});
        if let Some(bytes) = bytes {
            fs::write(root.join(path), bytes)?;
        }
        save(&case)?;
        for args in [
            case.args(false),
            case.args(true),
            vec!["queue", "import", "catalog.json"],
            vec![
                "context", "explain", "--root", "source", "--task", "task.md",
            ],
            vec![
                "prompt",
                "preview",
                "--role",
                "implement",
                "--task",
                "task.md",
                "--root",
                "source",
                "--policy",
                "policy.json",
            ],
            vec![
                "plan",
                "--root",
                "source",
                "--task",
                "task.md",
                "--policy",
                "policy.json",
            ],
        ] {
            f.cli(&args, Some(path))?;
        }
        let view = f.cli(&["space", "rules", "a/source"], None)?;
        assert!(view["problem"].as_str().unwrap().contains(path));
        assert!(!view.to_string().contains(&secret));
    }
    assert!(!root.join("tracker/owner").exists());
    Ok(())
}

#[test]
fn unknown_rules_block_all_new_work() -> Result<()> {
    let mut case = settings()?;
    case.prepare()?;
    register(&case, false)?;
    let f = &case.fixture;
    f.cli(&case.args(true), None)?;
    case.config["workspace_rules"]["missing"] = json!({"dependency_review":true});
    save(&case)?;
    assert_eq!(
        f.cli(&["workspace", "list"], None)?["unknown_rules"],
        json!(["missing"])
    );
    for args in [
        case.args(false),
        case.args(true),
        vec!["queue", "work"],
        vec!["queue", "import", "catalog.json"],
        vec!["run", "resume", "1"],
    ] {
        f.cli(&args, Some("unknown workspace missing"))?;
    }
    assert!(!f.root.path().join("calls").exists());
    Ok(())
}

#[test]
fn both_roles_use_the_registered_workspace_and_resolve_conflicts() -> Result<()> {
    for group in ["a", "b"] {
        let mut case = settings()?;
        case.policy["context"] = json!({"budget_bytes":0,"instruction_conflicts":{}});
        let root = case.fixture.root.path();
        fs::write(
            root.join("rules.md"),
            format!("{TEXT}\nCommit prefix: wide\nNever edit tests/two.php"),
        )?;
        fs::write(root.join("task.md"), format!("Update tests\n{HEADING}"))?;
        fs::write(
            root.join("source/AGENTS.md"),
            format!("{HEADING}\nCommit prefix: local\nMust edit tests/two.php"),
        )?;
        git(&root.join("source"), &["add", "AGENTS.md"])?;
        git(&root.join("source"), &["commit", "-qm", "Guidance"])?;
        case.fixture.base = git(&root.join("source"), &["rev-parse", "HEAD"])?;
        case.prepare()?;
        let f = &case.fixture;
        for name in ["a", "b"] {
            f.cli(&["workspace", "add", name, "--own"], None)?;
        }
        f.cli(
            &[
                "space",
                "add",
                "source",
                "--workspace",
                group,
                "--no-tracker",
            ],
            None,
        )?;
        f.cli(&case.args(false), None)?;
        for provider in ["writer", "c-reader"] {
            let prompt = fs::read_to_string(root.join(format!("{provider}.prompt")))?;
            assert_eq!(prompt.matches(HEADING).count(), usize::from(group == "a"));
            assert_eq!(prompt.contains(TEXT), group == "a");
            assert!(!prompt.contains("Commit prefix: wide"));
            assert_eq!(prompt.contains("Never edit tests/two.php"), group == "a");
            assert_eq!(prompt.contains("Must edit tests/two.php"), group == "b");
            if group == "a" {
                assert!(prompt.find(TEXT).unwrap() < prompt.find("Commit prefix: local").unwrap());
            }
        }
        let audit = case.audit()?;
        assert_eq!(audit.get("workspace_rules").is_some(), group == "a");
        if group == "a" {
            assert_eq!(audit["workspace_rules"]["current"], "same");
            assert!(!audit["workspace_rules"].to_string().contains(TEXT));
            let view = f.cli(&["space", "rules", "a/source"], None)?;
            assert_eq!(view["digest"], audit["workspace_rules"]["digest"]);
            assert!(view.to_string().contains("AGENTS.md"));
        }
    }
    Ok(())
}

#[test]
fn unrelated_rules_leave_context_and_plan_identical() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.prepare()?;
    register(&case, false)?;
    let f = &case.fixture;
    f.cli(&["workspace", "add", "b", "--own"], None)?;
    let preview = || -> Result<_> {
        let prompt = f
            .runner()?
            .args([
                "prompt",
                "preview",
                "--root",
                "source",
                "--task",
                "task.md",
                "--role",
                "implement",
                "--policy",
                "policy.json",
            ])
            .output()?;
        ensure!(
            prompt.status.success(),
            "{}",
            String::from_utf8_lossy(&prompt.stderr)
        );
        Ok((
            prompt.stdout,
            f.cli(
                &[
                    "context", "explain", "--root", "source", "--task", "task.md",
                ],
                None,
            )?,
            f.cli(
                &[
                    "plan",
                    "--root",
                    "source",
                    "--task",
                    "task.md",
                    "--policy",
                    "policy.json",
                ],
                None,
            )?,
        ))
    };
    let original = run_without_rules(&case)?;
    let before = preview()?;
    let audit = case.audit()?;
    assert!(audit.get("workspace_rules").is_none());
    case.config["workspace_rules"] = json!({"b":{"guidance":"missing.md"}});
    save(&case)?;
    assert_eq!(before, preview()?);
    assert_eq!(audit, case.audit()?);

    let mut other = Case::new("writer", "c-reader")?;
    other.config["workspace_rules"] = case.config["workspace_rules"].clone();
    other.prepare()?;
    register(&other, false)?;
    other
        .fixture
        .cli(&["workspace", "add", "b", "--own"], None)?;
    assert_eq!(original, run_without_rules(&other)?);
    Ok(())
}

fn run_without_rules(case: &Case) -> Result<(String, String)> {
    let f = &case.fixture;
    let result = f.cli(&case.args(false), None)?;
    let root = f.root.path();
    let db = Connection::open(root.join("state/factory.sqlite3"))?;
    let inputs: String = db.query_row(
        "SELECT inputs FROM run_checkpoints WHERE run_id=1",
        [],
        |row| row.get(0),
    )?;
    assert!(
        serde_json::from_str::<Value>(&inputs)?
            .get("workspace rules")
            .is_none()
    );
    assert!(case.audit()?.get("workspace_rules").is_none());
    let tested = result["tested"].as_str().unwrap();
    let prompt = |role: &str| -> Result<String> {
        Ok(fs::read_to_string(root.join(format!("{role}.prompt")))?
            .replace(&f.base, "<base>")
            .replace(tested, "<tested>"))
    };
    Ok((prompt("writer")?, prompt("c-reader")?))
}

#[test]
fn protected_updates_deletions_and_repairs_never_publish() -> Result<()> {
    for action in ["update", "rename", "delete", "repair"] {
        let mut case = settings()?;
        let root = case.fixture.root.path();
        case.config["workspace_rules"]["a"]["protected_paths"] = json!(["TESTS/ONE.RS"]);
        if action == "delete" {
            install(
                root,
                "writer",
                &PROGRAM.replace(
                    "with path.open('a') as stream: print('// ' + name,file=stream)",
                    "path.unlink()",
                ),
            )?;
        } else if action == "rename" {
            install(
                root,
                "writer",
                &PROGRAM.replace(
                    "with path.open('a') as stream: print('// ' + name,file=stream)",
                    "path.rename('tests/renamed.rs')",
                ),
            )?;
        } else if action == "repair" {
            case.policy["remediation"] = json!({"gate_attempts":1});
            case.policy["gates"][0]["operation"] =
                json!({"kind":"native","program":"false","args":[]});
            install(root,"writer",&PROGRAM.replace("if mode == 'repair': (root / 'first').touch()",
                "if not (root / 'wrote').exists(): path = pathlib.Path('tests/new.rs'); (root / 'wrote').touch()"))?;
        }
        case.prepare()?;
        register(&case, false)?;
        case.fixture
            .cli(&case.args(false), Some("workspace protected path"))?;
        let audit = case.audit()?;
        assert_eq!(audit["stop"]["code"], "workspace_protected");
        assert!(
            audit["stop"]["next_step"]
                .as_str()
                .unwrap()
                .contains("new run")
        );
        case.fixture.assert_no_delivery()?;
    }
    Ok(())
}

#[test]
fn severity_only_tightens_and_project_allow_is_ignored() -> Result<()> {
    for (project, workspace) in [("minor", "critical"), ("critical", "minor")] {
        let mut case = settings()?;
        case.policy["review"] = json!({"blocking_severity":project});
        case.config["workspace_rules"]["a"]["blocking_severity"] = json!(workspace);
        install(
            case.fixture.root.path(),
            "c-reader",
            &PROGRAM.replace("severity='critical'", "severity='minor'"),
        )?;
        case.mode("c-reader", "finding")?;
        case.prepare()?;
        register(&case, false)?;
        case.fixture.cli(&case.args(false), None)?;
        assert_eq!(case.audit()?["run"]["status"], "changes_required");
    }
    let mut case = settings()?;
    case.config["workspace_rules"]["a"]["dependency_review"] = json!(true);
    case.policy["dependency_review"] =
        json!({"allow":[{"ecosystem":"npm","name":"lib","version":"1"}]});
    case.policy["write_paths"] = json!(["package.json"]);
    install(
        case.fixture.root.path(),
        "writer",
        &PROGRAM.replace(
            "with path.open('a') as stream: print('// ' + name,file=stream)",
            "pathlib.Path('package.json').write_text(json.dumps(dict(dependencies=dict(lib='1'))))",
        ),
    )?;
    case.prepare()?;
    register(&case, false)?;
    case.fixture
        .cli(&case.args(false), Some("dependency decision required"))?;
    Ok(())
}

#[test]
fn interrupted_runs_keep_the_original_rules_or_their_absence() -> Result<()> {
    for mode in ["edited", "absent", "damaged"] {
        let mut case = settings()?;
        case.config["workspace_rules"]["a"]["protected_paths"] = json!(["deploy"]);
        case.policy["integration"]["mode"] = json!("local_branch");
        case.policy["integration"]["target"] = json!("base");
        case.policy["integration"]["target_moved"] = json!({});
        if mode == "absent" {
            case.config
                .as_object_mut()
                .unwrap()
                .remove("workspace_rules");
        }
        case.mode("writer", "wait")?;
        case.prepare()?;
        register(&case, false)?;
        let f = &case.fixture;
        let root = f.root.path();
        f.cli(&case.args(true), None)?;
        fs::write(root.join("stop-implement"), "")?;
        resume::interrupt(f, "implement")?;
        if mode == "damaged" {
            Connection::open(root.join("state/factory.sqlite3"))?.execute_batch(
                r#"UPDATE run_checkpoints SET inputs=json_set(inputs,'$."workspace rules".guidance','tampered')"#)?;
            f.cli(
                &["run", "resume", "1"],
                Some("saved workspace rules are damaged"),
            )?;
            continue;
        }
        if mode == "edited" {
            case.config
                .as_object_mut()
                .unwrap()
                .remove("workspace_rules");
            save(&case)?;
            assert_eq!(case.audit()?["workspace_rules"]["current"], "removed");
        }
        case.config["workspace_rules"] =
            json!({"a":{"guidance":"rules.md","protected_paths":["deploy"]}});
        save(&case)?;
        fs::write(root.join("rules.md"), "Replacement guidance")?;
        if mode == "edited" {
            assert_eq!(case.audit()?["workspace_rules"]["current"], "changed");
            fs::remove_file(root.join("rules.md"))?;
        }
        let output = f.runner()?.args(["run", "resume", "1"]).output()?;
        let diagnostic = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{diagnostic}");
        assert_eq!(diagnostic.matches("workspace_rules_warning").count(), 1);
        for name in ["writer", "c-reader"] {
            let prompt = fs::read_to_string(root.join(format!("{name}.prompt")))?;
            assert_eq!(prompt.contains(TEXT), mode == "edited");
            assert!(!prompt.contains("Replacement guidance"));
        }
        if mode == "edited" {
            assert_eq!(case.audit()?["workspace_rules"]["current"], "unreadable");
        } else {
            assert!(case.audit()?.get("workspace_rules").is_none());
        }
        let revision = git(&root.join("state/worktrees/run-1"), &["rev-parse", "HEAD"])?;
        f.cli(
            &[
                "run",
                "approve",
                "1",
                "--revision",
                &revision,
                "--operator",
                "Fixture",
            ],
            None,
        )?;
        git(
            &root.join("source"),
            &["commit", "--allow-empty", "-qm", "Advance target"],
        )?;
        assert_eq!(f.integrate(None)?["outcome"], "kept");
    }
    Ok(())
}

fn prepare_worker(case: &mut Case) -> Result<tempfile::TempDir> {
    super::super::scripted_worker(case)?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let root = case.fixture.root.path();
    for folder in ["other", "another"] {
        git(root, &["clone", "-q", "source", folder])?;
        let clone = root.join(folder);
        git(&clone, &["config", "user.name", "Fixture"])?;
        git(&clone, &["config", "user.email", "fixture@example.invalid"])?;
        case.config["workspaces"][folder] =
            json!({"root":folder,"source":"git","environments":{"local":{}}});
    }
    for folder in ["second", "third"] {
        git(root, &["clone", "-q", "tracker", folder])?;
    }
    let script=fs::read_to_string(root.join("dit"))?.replace("action = sys.argv[1:]",
        "action = sys.argv[1:]\nif action[0]=='-W' and action[1] in ('second','third'):\n    if action[2:]==['workspace','current']: print(action[1]+' '+str(root/action[1])); sys.exit()\n    os.chdir(root/action[1]); action=action[2:]");
    install(root, "dit", &script)?;

    let provider = PROGRAM
        .replace(
            "log(args[0])",
            r"if args[:1] == ['-c']: args=args[2:]
log(args[0])",
        )
        .replace(
            "    sys.exit(1)\nif args == ['--version']:",
            r"    print('denied',end='')
    sys.exit()
if args == ['--version']:",
        );
    let provider = provider.replace(
        "if not check:\n    (root / (name + '.prompt')).write_text(prompt)",
        "if not check:\n    with (root / (name + '.prompt')).open('a') as output: print(prompt, file=output)",
    );
    for name in ["writer", "next-writer", "c-reader"] {
        install(root, name, &provider)?;
    }
    case.prepare()?;
    fs::create_dir_all(root.join("fake-home/claude"))?;
    super::super::sign_ins::private_folder(root, false)
}

#[test]
fn broken_guidance_holds_only_its_own_queue_entries() -> Result<()> {
    queue_pass(false)
}

#[test]
fn newly_protected_scope_holds_only_its_own_queue_entries() -> Result<()> {
    queue_pass(true)
}

fn enqueue_spaces(case: &Case) -> Result<()> {
    let folder = fs::read_to_string(case.fixture.root.path().join("expected"))?;
    register(case, false)?;
    register(case, true)?;
    let f = &case.fixture;
    f.cli(
        &[
            "space",
            "add",
            "another",
            "--workspace",
            "a",
            "--no-tracker",
        ],
        None,
    )?;
    for (id, tracker, target, space) in [
        ("1", "fixture", "sample", "a/source"),
        ("2", "second", "other", "b/other"),
        ("3", "third", "another", "a/another"),
    ] {
        if id != "1" {
            f.cli(
                &["run", "register", "--tracker", tracker, "--issue", "1"],
                None,
            )?;
        }
        let account = if id == "2" {
            folder.as_str()
        } else {
            "--machine"
        };
        f.cli(&["space", "sign-in", space, account], None)?;
        let mut args = case.args(true);
        args[2] = id;
        args[4] = target;
        f.cli(&args, None)?;
    }
    Ok(())
}

fn queue_pass(protected: bool) -> Result<()> {
    let mut case = settings()?;
    let _private = prepare_worker(&mut case)?;
    enqueue_spaces(&case)?;
    let f = &case.fixture;
    let root = f.root.path();
    let work = || -> Result<String> {
        let out = f.runner()?.args(["queue", "work"]).output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let problem = if protected {
        case.config["workspace_rules"]["a"]["protected_paths"] = json!(["tests"]);
        save(&case)?;
        "all write_paths"
    } else {
        fs::remove_file(root.join("rules.md"))?;
        "rules.md"
    };
    let events = work()?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<Value>>>()?;
    for id in [1, 3] {
        let event = events.iter().find(|row| row["run_id"] == id).unwrap();
        assert_eq!(event["status"], "workspace_rules");
        assert!(event["problem"].as_str().unwrap().contains(problem));
    }
    assert!(!root.join("tracker/owner").exists());
    assert!(!root.join("third/owner").exists());
    let db = Connection::open(root.join("state/factory.sqlite3"))?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM queue_entries WHERE hold_reason='workspace_rules'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        2
    );
    assert_eq!(
        f.cli(&["run", "audit", "2"], None)?["run"]["status"],
        "awaiting_approval"
    );
    for name in ["writer", "c-reader"] {
        assert!(!fs::read_to_string(root.join(format!("{name}.prompt")))?.contains(HEADING));
    }
    if protected {
        case.config["workspace_rules"]["a"] = json!({"guidance":"rules.md"});
        save(&case)?;
    }
    fs::write(root.join("rules.md"), "Repaired guidance")?;
    work()?;
    for id in ["1", "3"] {
        let audit = f.cli(&["run", "audit", id], None)?;
        assert_eq!(audit["run"]["status"], "awaiting_approval");
        assert_eq!(audit["workspace_rules"]["current"], "same");
    }
    for name in ["writer", "c-reader"] {
        let prompts = fs::read_to_string(root.join(format!("{name}.prompt")))?;
        assert_eq!(prompts.matches("Repaired guidance").count(), 2);
        assert_eq!(prompts.matches(HEADING).count(), 2);
    }
    Ok(())
}

#[test]
fn a_protected_change_after_dispatch_keeps_its_stop_reason() -> Result<()> {
    let mut case = settings()?;
    case.config["workspace_rules"]["a"]["protected_paths"] = json!(["tests/one.rs"]);
    case.prepare()?;
    register(&case, false)?;
    let f = &case.fixture;
    f.cli(&case.args(true), None)?;
    f.cli(&["queue", "work"], Some("workspace protected path"))?;
    assert_eq!(case.audit()?["stop"]["code"], "workspace_protected");
    let db = Connection::open(f.root.path().join("state/factory.sqlite3"))?;
    let dispatched: bool = db.query_row(
        "SELECT dispatched AND hold_reason IS NOT 'workspace_rules' FROM queue_entries WHERE run_id=1",
        [],
        |row| row.get(0),
    )?;
    assert!(dispatched);
    Ok(())
}

#[test]
fn combined_prompt_limit_mentions_only_present_layers() -> Result<()> {
    let mut case = settings()?;
    case.prepare()?;
    register(&case, false)?;
    let f = &case.fixture;
    fs::write(f.root.path().join("task.md"), "x".repeat(256 * 1024))?;
    for enabled in [true, false] {
        if !enabled {
            case.config
                .as_object_mut()
                .unwrap()
                .remove("workspace_rules");
            save(&case)?;
        }
        let out = f
            .runner()?
            .args([
                "prompt",
                "preview",
                "--root",
                "source",
                "--task",
                "task.md",
                "--role",
                "implement",
                "--policy",
                "policy.json",
            ])
            .output()?;
        assert!(!out.status.success());
        let message = String::from_utf8(out.stderr)?;
        assert!(message.contains("combined context"), "{message}");
        assert_eq!(message.contains("workspace rules"), enabled);
    }
    Ok(())
}

#[test]
fn digest_tracks_contents_and_wholly_protected_scope_refuses_before_claim() -> Result<()> {
    let mut case = settings()?;
    case.config["workspace_rules"]["a"]["protected_paths"] = json!(["Tests"]);
    case.prepare()?;
    register(&case, false)?;
    let f = &case.fixture;
    let root = f.root.path();
    let view = || f.cli(&["workspace", "show", "a"], None);
    let digest = view()?["rules"]["digest"].clone();
    assert_eq!(digest.as_str().unwrap().len(), 64);
    fs::rename(root.join("rules.md"), root.join("new.md"))?;
    case.config["workspace_rules"]["a"]["guidance"] = json!("new.md");
    save(&case)?;
    assert_eq!(view()?["rules"]["digest"], digest);
    f.cli(&case.args(false), Some("all write_paths"))?;
    assert!(!root.join("tracker/owner").exists());
    assert!(!root.join("calls").exists());
    f.cli(
        &["workspace", "remove", "a"],
        Some("remove workspace_rules.a first"),
    )?;
    Ok(())
}

#[test]
fn space_plan_and_snapshot_identify_the_same_rules() -> Result<()> {
    let mut case = settings()?;
    case.config["workspace_limits"] = json!({"a":{"day":{"attempts":20}}});
    case.config["workspace_rules"]["a"]["dependency_review"] = json!(true);
    case.config["workspace_rules"]["a"]["blocking_severity"] = json!("nit");
    case.prepare()?;
    register(&case, false)?;
    let f = &case.fixture;
    let view = f.cli(&["space", "rules", "a/source"], None)?;
    assert_eq!(view["rules"][0]["source"], "workspace_limits.a");
    assert_eq!(view["rules"][0]["enforced_by"], "factory");
    assert_eq!(view["rules"][3]["value"], TEXT);
    assert_eq!(view["rules"][3]["enforced_by"], "prompt");
    let snapshot = f.cli(
        &[
            "context", "explain", "--root", "source", "--task", "task.md",
        ],
        None,
    )?;
    assert_eq!(snapshot["workspace_rules"], view["digest"]);
    assert!(snapshot["layer_bytes"]["workspace"].as_u64().unwrap() > 0);
    assert_eq!(snapshot["instructions"], json!([]));
    let plan = f.cli(
        &["plan", "--root", "source", "--policy", "policy.json"],
        None,
    )?;
    assert_eq!(plan["workspace_rules"]["digest"], view["digest"]);
    assert_eq!(plan["blocking_severity"], "nit");
    assert!(
        plan["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step["kind"] == "dependency_review")
    );
    let root = f.root.path();
    fs::copy(root.join("factory.json"), root.join("source/factory.json"))?;
    f.cli(
        &["--config", "source/factory.json", "workspace", "list"],
        Some("outside Git"),
    )?;
    Ok(())
}
