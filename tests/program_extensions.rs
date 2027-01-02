#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, ensure};
use metaphor_factory::{
    extensions::Registrations, gates::Gate, handoff::Revision, registry::Registry, run::TaskRef,
    store::Store, workflow::Policy,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PASS: &str = r#"echo '{"interface":1,"status":"passed","findings":[]}'"#;

fn pin(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::new();
    for byte in Sha256::digest(bytes) {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn install(root: &Path, kind: &str, permissions: &str, body: &str) -> Result<Value> {
    let path = root.join("tool");
    let script = format!(
        r#"#!/bin/sh
input=$(/bin/cat)
case "$input" in
  *'"interface":1,'*|*'"interface":1}}'*) ;;
  *) exit 2 ;;
esac
case "$input" in
  *describe*)
    echo '{{"interface":1,"name":"fixture","kind":"{kind}","interfaces":[1],"permissions":{permissions}}}'
    exit 0 ;;
esac
{body}
"#
    );
    fs::write(&path, &script)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    let timeout = if body.contains("sleep 60") {
        3_000
    } else {
        120_000
    };
    let mut config = json!({"version":1,"state_dir":"state","extensions":{"programs":[{
        "name":"fixture","command":path,"kind":kind,"interface":1,
        "sha256":pin(script.as_bytes()),
        "permissions":["output","env:FIXTURE_TOOL"],"timeout_ms":timeout,"output_bytes":512
    }]}});
    if kind == "gate" {
        config["extensions"]["programs"][0]["permissions"] =
            json!(["output", "env:FIXTURE_TOOL", "checkout"]);
    } else {
        config["notifications"] =
            json!({"channel":{"type":"extension","name":"fixture"},"group_seconds":0});
    }
    fs::write(root.join("factory.json"), config.to_string())?;
    Ok(config)
}

fn cli(root: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .env("FIXTURE_TOOL", "allowed")
        .env("FIXTURE_OTHER", "withheld")
        .args(args)
        .output()?)
}

fn registry(root: &Path, config: &Value) -> Result<Registry> {
    let registrations: Registrations = serde_json::from_value(config["extensions"].clone())?;
    let mut registry = Registry::default();
    registrations.bind(&root.join("factory.json"), &mut registry)?;
    Ok(registry)
}

fn revision(root: &Path) -> Result<Revision> {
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
        ensure!(output.status.success(), "git fixture failed");
        Ok(String::from_utf8(output.stdout)?)
    };
    git(&["init", "-q"])?;
    fs::write(root.join("tracked"), "original")?;
    git(&["add", "tracked"])?;
    git(&["commit", "-qm", "Create fixture"])?;
    Ok(git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?)
}

fn gate(registry: &Registry) -> Result<Gate> {
    let mut gate: Gate = serde_json::from_value(json!({
        "name":"mandatory","operation":{"kind":"extension","name":"fixture"},"reuse_on_resume":true
    }))?;
    gate.bind_extension(registry)?;
    Ok(gate)
}

#[test]
fn bad_programs_produce_unavailable_receipts_and_stop_descendants() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let source = root.join("source");
    fs::create_dir(&source)?;
    let tested = revision(&source)?;
    let child = root.join("child");
    let spawn = format!(
        "sleep 60 </dev/null >/dev/null 2>&1 & echo $! > '{}'\n{PASS}",
        child.display()
    );
    let marker = root.join("ran");
    let forbidden = format!("touch '{}'\n{PASS}", marker.display());
    for (permissions, body) in [
        ("[]", "kill -KILL $$"),
        ("[]", "exit 1"),
        ("[]", "while :; do echo excessive >&2; done"),
        (
            "[]",
            r#"echo '{"interface":1,"status":{"passed":null},"findings":[]}'"#,
        ),
        (
            "[]",
            r#"echo '{"interface":1,"status":"passed","findings":[["bad"]]}'"#,
        ),
        (
            "[]",
            r#"echo '{"interface":1,"status":"passed","findings":[],"permissions":["checkout"]}'"#,
        ),
        ("[]", "sleep 60"),
        ("[]", "while :; do echo excessive; done"),
        (
            "[]",
            r#"echo '{"interface":0,"status":"passed","findings":[]}'"#,
        ),
        (
            "[]",
            r#"echo '{"interface":1,"status":"passed","findings":[],"approve":true}'"#,
        ),
        (
            "[]",
            r#"echo '{"interface":1,"status":"skipped","findings":[]}'"#,
        ),
        (
            "[]",
            r#"echo '{"interface":1,"status":"passed","findings":[{"text":"bad","path":"../outside"}]}'"#,
        ),
        ("[]", "echo broken"),
        (r#"["loopback"]"#, forbidden.as_str()),
        ("[]", spawn.as_str()),
    ] {
        let config = install(root, "gate", permissions, body)?;
        let check = gate(&registry(root, &config)?)?;
        let record = check.run(
            &source,
            &tested,
            "local",
            Duration::from_secs(120),
            &AtomicBool::new(false),
        )?;
        assert_eq!(
            serde_json::to_value(record)?["outcome"],
            "unavailable",
            "{body}"
        );
    }
    assert!(!marker.exists());
    let pid = nix::unistd::Pid::from_raw(fs::read_to_string(child)?.trim().parse()?);
    assert_eq!(
        nix::sys::signal::kill(pid, None),
        Err(nix::errno::Errno::ESRCH)
    );
    Ok(())
}

#[test]
fn receipt_uses_private_revision_and_rechecks_digest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let source = root.join("source");
    fs::create_dir(&source)?;
    let tested = revision(&source)?;
    let config = install(
        root,
        "gate",
        r#"["checkout"]"#,
        r#"
test ! -e .git && test "$(cat tracked)" = original || exit 1
echo altered > tracked
echo '{"interface":1,"status":"passed","findings":[{"text":"TOKEN=example-synthetic-canary","path":"tracked","line":1}]}'
"#,
    )?;
    let check = gate(&registry(root, &config)?)?;
    let run = || {
        check.run(
            &source,
            &tested,
            "local",
            Duration::from_secs(120),
            &AtomicBool::new(false),
        )
    };
    let record = run()?;
    let receipt = serde_json::to_value(&record)?;
    assert_eq!(receipt["outcome"], "passed");
    assert_eq!(receipt["revision"], tested.as_str());
    assert_eq!(receipt["extension"]["name"], "fixture");
    assert_eq!(receipt["extension"]["interface"], 1);
    assert_eq!(
        receipt["extension"]["sha256"],
        config["extensions"]["programs"][0]["sha256"]
    );
    assert!(!receipt.to_string().contains("example-synthetic-canary"));
    assert_eq!(fs::read_to_string(source.join("tracked"))?, "original");
    fs::write(root.join("tool"), "#!/bin/sh\nexit 0")?;
    assert_eq!(serde_json::to_value(run()?)?["outcome"], "unavailable");
    let list = cli(root, &["extension", "list"])?;
    assert_eq!(
        serde_json::from_slice::<Value>(&list.stdout)?[0]["digest"],
        "changed"
    );
    Ok(())
}

#[test]
fn kit_requires_both_negative_cases_and_checks_between_calls() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let body = format!(
        r#"test -f index.html && test "$FIXTURE_TOOL" = allowed && test -z "$FIXTURE_OTHER" || exit 1
{PASS}"#
    );
    let permissions = r#"["checkout","env:FIXTURE_TOOL"]"#;
    install(root, "gate", permissions, &body)?;
    let check = || cli(root, &["extension", "check", "fixture"]);
    let output = check()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for replacement in [
        "*) exit 0 ;;",
        "*) echo invalid; exit 2 ;;",
        "'' ) exit 0 ;; *) exit 2 ;;",
    ] {
        let script = fs::read_to_string(root.join("tool"))?.replace("*) exit 2 ;;", replacement);
        repin(root, &script)?;
        assert!(!check()?.status.success());
        install(root, "gate", permissions, &body)?;
    }
    let installed = fs::read_to_string(root.join("tool"))?;
    repin(
        root,
        &installed.replace(r#""interfaces":[1]"#, r#""interfaces":[0]"#),
    )?;
    let old = check()?;
    assert!(!old.status.success());
    assert!(String::from_utf8_lossy(&old.stderr).contains("unsupported extension interface"));
    let script = installed.replace("exit 0 ;;", "echo '#' >> \"$0\"; exit 0 ;;");
    repin(root, &script)?;
    let output = check()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("digest"));
    Ok(())
}

fn repin(root: &Path, script: &str) -> Result<()> {
    fs::write(root.join("tool"), script)?;
    let path = root.join("factory.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["extensions"]["programs"][0]["sha256"] = json!(pin(script.as_bytes()));
    fs::write(path, config.to_string())?;
    Ok(())
}

#[test]
fn failed_delivery_is_recorded_and_cannot_approve() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    install(
        root,
        "notification",
        "[]",
        r#"echo '{"interface":1,"status":"passed","findings":[],"approve":true}'"#,
    )?;
    let store = Store::open_for_write(&root.join("state/factory.sqlite3"))?;
    let run = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    store.enqueue_run(
        run,
        "one",
        r#"{"spec":{"target":{"project":"sample"},"task":"private"}}"#,
    )?;
    store.wait_for_owner(run, true)?;
    assert!(cli(root, &["notify", "run"])?.status.success());
    assert_eq!(serde_json::to_value(store.notices()?)?[0]["state"], "retry");
    install(root, "notification", "[]", PASS)?;
    assert!(cli(root, &["notify", "test"])?.status.success());
    Ok(())
}

#[test]
fn unused_registration_leaves_native_policy_unchanged() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let config = install(root, "gate", "[]", "exit 1")?;
    let registry = registry(root, &config)?;
    let mut document = json!({"version":1,"write_paths":["src"],"timeout_seconds":2,"attempts":1,
        "gates":[{"name":"lint","operation":{"kind":"native","program":"true","args":[]}}]});
    let mut policy = Policy::decode(&serde_json::to_vec(&document)?)?;
    let source = root.join("source");
    fs::create_dir(&source)?;
    let tested = revision(&source)?;
    let preview = |policy: &mut Policy, catalogue: &Registry| -> Result<_> {
        use metaphor_factory::provider::{Adapter, Request, Role};
        let [entry, _] = policy.resolve_providers(catalogue)?;
        let context = policy.implementation_context(
            &source,
            Path::new("."),
            tested.as_str(),
            "Review the change",
            None,
        )?;
        let invocation = entry
            .install(&metaphor_factory::spaces::Account::default())
            .prepare_probed(
                &Request {
                    role: Role::Implement,
                    checkout: &source,
                    prompt: &context.prompt,
                },
                None,
                false,
            )?;
        let args: Vec<_> = invocation
            .command
            .get_args()
            .map(std::ffi::OsStr::to_owned)
            .collect();
        Ok((
            args,
            context.prompt,
            serde_json::to_value(context.snapshot)?,
            serde_json::to_value(policy.plan())?,
        ))
    };
    let original = preview(&mut policy, &Registry::default())?;
    assert_eq!(original, preview(&mut policy, &registry)?);
    let mut native: Gate = serde_json::from_value(document["gates"][0].clone())?;
    native.bind_extension(&registry)?;
    let record = native.run(
        &source,
        &tested,
        "local",
        Duration::from_secs(120),
        &AtomicBool::new(false),
    )?;
    let evidence = serde_json::to_value(record)?;
    assert_eq!(evidence["outcome"], "passed");
    assert!(evidence.get("extension").is_none());
    assert_eq!(policy.extension_digest()?, None);
    assert!(
        serde_json::to_value(policy.plan())?
            .get("extensions")
            .is_none()
    );
    document["gates"][0]["operation"] = json!({"kind":"extension","name":"fixture"});
    let mut selected = Policy::decode(&serde_json::to_vec(&document)?)?;
    assert!(selected.resolve_providers(&Registry::default()).is_err());
    selected.resolve_providers(&registry)?;
    assert!(selected.extension_digest()?.is_some());
    assert!(selected.verify_worker().is_err());
    let path = source.join("policy.json");
    fs::write(&path, document.to_string())?;
    assert!(selected.bind_path(&source, &path).is_err());
    document["gates"][0]["operation"]["command"] = json!("/bin/true");
    assert!(Policy::decode(&serde_json::to_vec(&document)?).is_err());
    Ok(())
}
