use super::{FixtureProvider, command, fixture_worker, initialize_source, with_fixture_tracker};
use anyhow::Result;
use metaphor_factory::{
    dit::Tracker,
    provider::{Adapter, Capabilities, Event, Invocation, ProviderError, Request},
    run::TaskRef,
    store::Store,
    workflow::{self, Inputs, Policy},
};
use serde_json::{Value, json};

use std::{
    fs, os::unix::fs::PermissionsExt, path::Path, process::Command, sync::atomic::AtomicBool,
};

const MARKER: &str = "private-example-2874c655";
const IMPLEMENT: &str = r#"cat >>../../writer-prompts
if test -f answer; then echo correct >answer; else cp ../../mode answer; fi
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"{\"changed_files\":[\"answer\"],\"gates_run\":[]}"}'"#;
const REVIEW: &str = r#"cat >../../review-prompt
echo '{"event":"started","session":"reader"}'
cat ../../result"#;

const CRITERION: &str = "ac-edfffccf42091751a55757a7895be48b2e71069023542e111e88c619789c2d4f";

struct Provider(FixtureProvider<'static>);

impl Adapter for Provider {
    fn verify_hidden(
        &mut self,
        _: &Path,
        _: &Tracker<'_>,
        _: &AtomicBool,
        file: &Path,
        _: Option<&metaphor_factory::presence::Settings>,
    ) -> Result<(), metaphor_factory::isolation::IsolationError> {
        assert!(file.is_absolute() && file.is_file());
        Ok(())
    }

    fn permission_profile(&self, _: bool) -> &'static str {
        if self.0.script == REVIEW {
            "tools-disabled"
        } else {
            "fixture"
        }
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        self.0.probe()
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.0.prepare(request)
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        self.0.decode(line)
    }
}

fn provider(script: &'static str) -> Provider {
    Provider(FixtureProvider {
        script,
        cancel_on_start: None,
    })
}

fn cases() -> Value {
    let scenario = |id: &str, line: &str| {
        json!({
            "id": id, "criterion":CRITERION, "version":7, "program":"./echo-line",
            "stdin":format!("{line}\n"), "exit_code":if id=="second" {4} else {0}, "stdout":format!("{line}\n")
        })
    };
    json!({"version":1, "scenarios":[scenario("first","two"), scenario("second",MARKER)]})
}

fn policy(path: &Path) -> Value {
    json!({
        "version":1,"write_paths":["answer"], "timeout_seconds":120, "attempts":1,
        "remediation":{"gate_attempts":1}, "hidden_scenarios":path,
        "review":{"require_criteria":true,"criterion_gates":{(CRITERION):["hidden"]}},
        "gates":[{"name":"visible","operation":{"kind":"native","program":"./visible","args":[]}}]
    })
}

fn scan(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        assert!(!path.to_string_lossy().contains(MARKER));
        if entry.file_type()?.is_dir() {
            scan(&path)?;
        } else if entry.file_type()?.is_file() {
            let bytes = fs::read(&path)?;
            assert!(
                !bytes
                    .windows(MARKER.len())
                    .any(|part| part == MARKER.as_bytes()),
                "{}",
                path.display()
            );
        }
    }
    Ok(())
}

#[test]
fn hidden_acceptance() -> Result<()> {
    with_fixture_tracker("hidden::hidden_acceptance", || {
        for mode in ["hardcoded", "partial", "correct", "none", "worker"] {
            exercise(mode)?;
        }
        Ok(())
    })
}

fn add_program(source: &Path) -> Result<()> {
    fs::write(
        source.join("echo-line"),
        r#"#!/bin/sh
test ! -e spilled || exit 9
read -r line
if test "$line" != one; then
    echo "$line" > spilled
    echo "$line" >&2
fi
case "$(cat answer):$line" in
correct:*|worker:*|partial:*|*:one) echo "$line" ;;
*) echo "wrong $line" ;;
esac
case "$line" in one|two) exit 0 ;; esac
test "$(cat answer)" = partial && exit 0
exit 4
"#,
    )?;
    fs::write(
        source.join("visible"),
        "#!/bin/sh\ntest \"$(echo one | ./echo-line)\" = one\n",
    )?;
    for file in ["echo-line", "visible"] {
        fs::set_permissions(source.join(file), fs::Permissions::from_mode(0o755))?;
    }
    command(source, "git", &["add", "echo-line", "visible"])?;
    command(source, "git", &["commit", "-qm", "Add fixture"])?;
    Ok(())
}

fn exercise(mode: &str) -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let owner = tempfile::tempdir()?;
    let path = owner.path().join("cases.json");
    fs::write(&path, cases().to_string())?;
    let source = root.join("source");
    initialize_source(&source)?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), "hidden")?;
    add_program(&source)?;
    let base = command(&source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    let mut document = policy(&path);
    let gate = if mode == "none" {
        document.as_object_mut().unwrap().remove("hidden_scenarios");
        document["review"]["criterion_gates"][CRITERION] = json!(["visible"]);
        "visible"
    } else {
        "hidden"
    };
    let file = owner.path().join("policy.json");
    fs::write(&file, document.to_string())?;
    let mut policy = Policy::decode(&fs::read(&file)?)?;
    policy.bind_path(&source, &file)?;
    let report = json!({"summary":"checked","findings":[],"criteria":[{"id":CRITERION,"evidence":{"kind":"gate","gate":gate}}]});
    fs::write(
        root.join("result"),
        format!(
            "{}\n",
            json!({"event":"completed","output":report.to_string()})
        ),
    )?;
    fs::write(root.join("mode"), mode)?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let worker = (mode == "worker")
        .then(|| fixture_worker(&root))
        .transpose()?;
    let ready = workflow::execute(
        &store,
        &Tracker::Checkout(&source),
        &Inputs {
            run,
            source: &source,
            workspace_root: &root,
            expected_base: &base,
            scope: Path::new("."),
            state_dir: &root,
            environment: "fixture",
            task: "Echo each line",
            brief: None,
            policy: &policy,
            orcargo: None,
            worker: worker.as_ref(),
        },
        &mut provider(IMPLEMENT),
        &mut provider(REVIEW),
        &AtomicBool::new(false),
    )?;
    assert!(root.join("dit-calls").is_file());
    let review = fs::read_to_string(root.join("review-prompt"))?;
    assert!(review.contains("general case") && review.contains("known examples"));
    assert!(review.contains(if mode == "none" {
        "Hidden scenarios: no"
    } else {
        "Hidden scenarios: yes"
    }));
    assert!(!serde_json::to_string(&store.audit(run)?)?.contains(MARKER));
    scan(&root)?;
    if mode != "none" {
        check_receipts(&root, mode, ready.tested.as_str())?;
    }
    Ok(())
}

fn check_receipts(root: &Path, mode: &str, tested: &str) -> Result<()> {
    let prompts = fs::read_to_string(root.join("writer-prompts"))?;
    assert!(prompts.contains("Hidden scenarios"));
    let repair = matches!(mode, "hardcoded" | "partial");
    assert_eq!(
        prompts.contains(&format!("{CRITERION}: a hidden scenario failed")),
        repair
    );
    let gate = |round, index| -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(root.join(format!(
            "artifacts/run-1/round-{round}/gate-{index}.json"
        )))?)?)
    };
    assert_eq!(gate(1, 0)?["outcome"], "passed");
    let first = gate(1, 1)?;
    assert_eq!(first["outcome"], if repair { "failed" } else { "passed" });
    assert_eq!(first["hidden"]["scenarios"][0]["criterion"], CRITERION);
    assert_eq!(first["hidden"]["scenarios"][0]["version"], 7);
    assert_eq!(
        first["hidden"]["scenarios"].as_array().unwrap().len(),
        if mode == "hardcoded" { 1 } else { 2 }
    );
    assert_eq!(first["image_digest"].is_string(), mode == "worker");
    if repair {
        let report = fs::read_to_string(first["hidden"]["details"].as_str().unwrap())?;
        let failed: Value = serde_json::from_str(report.lines().next_back().unwrap())?;
        assert_eq!(failed["passed"], false);
        if mode == "partial" {
            assert_eq!(failed["stderr"], format!("{MARKER}\n"));
            assert_eq!(failed["exit_code"], 0);
            assert_eq!(failed["scenario"]["exit_code"], 4);
        } else {
            assert_eq!(failed["stdout"], "wrong two\n");
        }
    }
    let last = gate(if repair { 2 } else { 1 }, 1)?;
    assert_eq!(last["outcome"], "passed");
    assert_eq!(last["revision"], tested);
    let details = Path::new(last["hidden"]["details"].as_str().unwrap());
    assert_eq!(details.metadata()?.permissions().mode() & 0o077, 0);
    assert!(fs::read_to_string(details)?.contains(MARKER));
    Ok(())
}

#[test]
fn reject_exposed_or_invalid_scenarios_and_retire_only_one_version() -> Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    let path = root.path().join("cases.json");
    let file = root.path().join("policy.json");
    fs::write(&file, policy(&path).to_string())?;
    let decoded = Policy::decode(&fs::read(&file)?)?;
    let plan = serde_json::to_value(decoded.plan())?;
    assert_eq!(plan["steps"][2]["kind"], "hidden_gate");
    assert_eq!(plan["steps"][3]["depends_on"], "hidden");
    assert!(plan.to_string().contains("workspace-write"));
    assert!(!plan.to_string().contains("cases.json"));
    let bind = || -> Result<()> {
        let mut policy = Policy::decode(&fs::read(&file)?)?;
        policy.bind_path(&source, &file)?;
        Ok(())
    };
    fs::write(source.join("inside"), cases().to_string())?;
    std::os::unix::fs::symlink(source.join("inside"), &path)?;
    assert!(bind().is_err());
    fs::remove_file(&path)?;
    fs::hard_link(source.join("inside"), &path)?;
    assert!(bind().is_err());
    fs::remove_file(&path)?;
    for (key, value) in [
        ("shell", json!("echo")),
        ("program", json!("../escape")),
        ("program", json!("sh -c echo")),
        ("program", json!("/bin/sh")),
        ("exit_code", json!(256)),
        ("stdin", json!("x".repeat(65537))),
        ("version", json!(0)),
        ("criterion", json!("unknown")),
    ] {
        let mut invalid = cases();
        invalid["scenarios"][0][key] = value;
        fs::write(&path, invalid.to_string())?;
        assert!(bind().is_err(), "{key}");
    }
    fs::write(&path, cases().to_string())?;
    bind()?;
    assert!(workflow::mark_visible(&path, "first", 8).is_err());
    assert!(
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .arg("mark-visible")
            .arg("--file")
            .arg(&path)
            .args(["--id", "first", "--version", "7"])
            .status()?
            .success()
    );
    assert!(bind().is_err());
    let mut replacement = cases();
    replacement["scenarios"][0]["version"] = json!(8);
    fs::write(&path, replacement.to_string())?;
    bind()
}

#[test]
fn deny_a_scenario_under_redirected_worktrees_before_claiming() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let source = root.join("source");
    let state = root.join("state");
    let private = root.join("owner");
    for dir in [&source, &state, &private] {
        fs::create_dir(dir)?;
    }
    std::os::unix::fs::symlink(&private, state.join("worktrees"))?;
    let file = private.join("cases.json");
    fs::write(&file, cases().to_string())?;
    let path = root.join("policy.json");
    fs::write(&path, policy(&file).to_string())?;
    let mut policy = Policy::decode(&fs::read(&path)?)?;
    policy.bind_path(&source, &path)?;
    let store = Store::open_for_write(&state.join("factory.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let result = workflow::execute(
        &store,
        &Tracker::Checkout(&source),
        &Inputs {
            run,
            source: &source,
            workspace_root: root,
            expected_base: &"a".repeat(40).try_into()?,
            scope: Path::new("."),
            state_dir: &state,
            environment: "fixture",
            task: "Echo each line",
            brief: None,
            policy: &policy,
            orcargo: None,
            worker: None,
        },
        &mut provider(IMPLEMENT),
        &mut provider(REVIEW),
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(workflow::WorkflowError::HiddenPolicy)));
    assert!(store.attempts(run)?.is_empty());
    Ok(())
}
