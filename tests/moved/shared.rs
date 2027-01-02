use super::{
    CHECK, CODEX, Command, Fixture, Path, Result, Value, ensure, fixture_policy, fs, git, install,
    json,
};
use metaphor_factory::workflow::Policy;

fn program(kind: &str, path: &str, args: &[&str]) -> Value {
    json!({"kind":kind,"paths":[path],"rebuild":{"name":"Regenerate","operation":{"kind":"native","program":"regenerate","args":args}}})
}

fn prepare(rule: &Value, base: &str, left: &str, right: &str) -> Result<Fixture> {
    let mut f = Fixture::prepare("push", Some(json!({"merge":true,"shared":[rule]})), &[])?;
    let dir = f.root.path();
    let src = f.path("source");
    let status = Command::new("sh")
        .args(["-ec", base])
        .current_dir(&src)
        .status()?;
    ensure!(status.success());
    git(&src, &["add", "."])?;
    git(&src, &["commit", "--allow-empty", "-qm", "Shared inputs"])?;
    git(&src, &["push", "origin", "HEAD:refs/heads/main"])?;
    f.base = git(&src, &["rev-parse", "HEAD"])?;
    install(
        dir,
        "codex",
        &CODEX
            .replace("echo updated > src/alpha", left)
            .replace("echo updated > src/beta", right),
    )?;
    Ok(f)
}

fn start(mut f: Fixture) -> Result<Fixture> {
    f.review(&["alpha", "beta"])?;
    f.integrate("1")?;
    Ok(f)
}

fn pending(f: &Fixture) -> Result<()> {
    assert!(f.history("2")?.is_null());
    assert_ne!(fs::read_to_string(f.path("tracker/status2"))?, "todo");
    assert_eq!(f.count()?, 0);
    f.verify()
}

const CARGO_BASE: &str = r#"cd src
for pkg in alpha beta gamma; do
  mkdir -p "$pkg/src"
  touch "$pkg/src/lib.rs"
  printf '[package]\nname="%s"\nversion="1.0.0"\nedition="2021"\n' "$pkg" > "$pkg/Cargo.toml"
done
touch lib.rs
cat > Cargo.toml <<'TOML'
[package]
name="demo"
version="1.0.0"
edition="2021"
[dependencies]
alpha={path="alpha"}

[lib]
path="lib.rs"

# Test dependencies

[dev-dependencies]
TOML
cargo update --workspace --offline"#;

#[test]
fn offline_cargo_preserves_repair_rounds_and_runs_checks_once() -> Result<()> {
    let rule = program(
        "lockfile",
        "src/Cargo.lock",
        &["update", "--workspace", "--offline"],
    );
    let f = prepare(
        &rule,
        CARGO_BASE,
        r#"printf 'beta={path="beta"}\n' >> src/Cargo.toml; (cd src && cargo update --workspace --offline)"#,
        r#"if test -f src/first; then echo repaired > src/second; else echo first > src/first; sed '/^alpha=/a\
gamma={path="gamma"}
' src/Cargo.toml > src/tmp && mv src/tmp src/Cargo.toml; (cd src && cargo update --workspace --offline); fi"#,
    )?;
    install(
        f.root.path(),
        "regenerate",
        "#!/bin/sh\ncd src && exec cargo \"$@\"\n",
    )?;
    install(
        f.root.path(),
        "fixture-check",
        &format!("{CHECK}\nif test -f src/first; then test -f src/second; fi\n"),
    )?;
    let path = f.path("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["remediation"] = json!({"gate_attempts":1});
    policy["attempts"] = json!(2);
    fs::write(path, serde_json::to_vec(&policy)?)?;
    let f = start(f)?;
    let result = f.integrate("2")?;
    assert_eq!(result["outcome"], "kept");
    assert_eq!(f.count()?, 1);
    let history = f.history("2")?;
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(
        history[0]["detail"],
        json!({"checks":1,"rebuilt":[{"kind":"lockfile","files":["src/Cargo.lock"]}]})
    );
    assert_eq!(f.remote(&["rev-parse", "main~2"])?, f.approved[0]);
    let source = f.path("source");
    for suffix in ["", "^"] {
        assert_eq!(
            f.remote(&[
                "log",
                "-1",
                "--format=%an %ae %at %B",
                &format!("main{suffix}")
            ])?,
            git(
                &source,
                &[
                    "log",
                    "-1",
                    "--format=%an %ae %at %B",
                    &format!("{}{suffix}", f.approved[1])
                ]
            )?
        );
    }
    let trace = fs::read_to_string(f.path("git.trace"))?;
    assert!(
        trace
            .lines()
            .filter(|line| line.contains("log --first-parent --max-count=2 ")
                && line.contains("--format=%B")
                && line.contains(" -p --text "))
            .count()
            >= 2
    );
    let lock = f.remote(&["show", "main:src/Cargo.lock"])?;
    assert!(lock.contains("beta") && lock.contains("gamma"));
    git(&source, &["checkout", "--detach", &f.tip()?])?;
    ensure!(
        Command::new("cargo")
            .current_dir(source.join("src"))
            .args(["metadata", "--format-version", "1", "--locked", "--offline"])
            .output()?
            .status
            .success()
    );
    f.verify()
}

fn recorded(tool: &str, output: &str) -> Result<Fixture> {
    let (name, ext, args) = if tool == "pnpm" {
        ("pnpm-lock.yaml", "yaml", vec![])
    } else {
        (
            "composer.lock",
            "lock",
            vec!["update", "--no-install", "{packages}"],
        )
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/shared-locks")
        .join(tool);
    let copy = |file: &str| format!("cp '{}/{file}.{ext}' 'src/{name}'", dir.display());
    let f = prepare(
        &program("lockfile", &format!("src/{name}"), &args),
        &copy("base"),
        &format!("{}; echo a > src/alpha", copy("target")),
        &format!("{}; echo b > src/beta", copy("approved")),
    )?;
    install(
        f.root.path(),
        "regenerate",
        &format!(
            r#"#!/bin/sh
set -eu
cmp src/{name} '{}/target.{ext}'
echo "$@" > "$(dirname "$0")/args"
{}
"#,
            dir.display(),
            copy(output)
        ),
    )?;
    start(f)
}

#[test]
fn recorded_pnpm_and_composer_compare_versions_and_arguments() -> Result<()> {
    for (tool, bad, name, approved, actual) in [
        ("pnpm", "rebuilt-newer-gamma", "fx-gamma", "1.0.0", "1.1.0"),
        ("composer", "rebuilt-unpinned", "fx/gamma", "1.1.0", "1.2.0"),
    ] {
        let f = recorded(tool, "rebuilt")?;
        assert_eq!(f.integrate("2")?["outcome"], "kept");
        if tool == "composer" {
            assert_eq!(
                fs::read_to_string(f.path("args"))?,
                "update --no-install fx/delta:1.1.0 fx/gamma:1.1.0\n"
            );
        }
        let f = recorded(tool, bad)?;
        let error = f.refused("2", name)?;
        assert!(
            error.contains(approved) && error.contains(actual),
            "{error}"
        );
        f.held("changed", 0)?;
    }
    let f = recorded("composer", "target")?;
    f.refused("2", "fx/gamma")?;
    f.held("changed", 0)
}

const GENERATE: &str = "#!/bin/sh\ncat src/input* > 'src/out[list]'\n";
fn generated(left: &str, right: &str) -> Result<Fixture> {
    let f = prepare(
        &program("generated", "src/out[list]", &[]),
        "echo z > src/inputZ; cp src/inputZ 'src/out[list]'",
        &format!("echo a > src/inputA; cat src/input* > 'src/out[list]'; {left}"),
        &format!("echo b > src/inputB; cat src/input* > 'src/out[list]'; {right}"),
    )?;
    install(f.root.path(), "regenerate", GENERATE)?;
    start(f)
}

#[test]
fn generated_lines_move_and_a_target_race_restarts_from_the_approval() -> Result<()> {
    let f = generated(":", ":")?;
    fs::write(f.path("advance"), "")?;
    f.refused("2", "target moved again")?;
    assert_eq!(f.integrate("2")?["outcome"], "kept");
    assert_eq!(f.remote(&["show", "main:src/out[list]"])?, "a\nb\nz");
    assert_eq!(f.history("2")?.as_array().unwrap().len(), 2);
    f.verify()
}

#[test]
fn generator_must_reproduce_both_inputs() -> Result<()> {
    let hand = "echo manual >> 'src/out[list]'";
    let f = generated(":", hand)?;
    assert!(
        f.refused("2", "hand-written change in a generated file")?
            .contains("src/out[list]")
    );
    f.held("changed", 0)?;
    let f = generated(hand, ":")?;
    assert!(
        f.refused("2", "fix the target first")?
            .contains("src/out[list]")
    );
    pending(&f)?;
    let source = f.path("source");
    git(&source, &["checkout", "--detach", &f.approved[0]])?;
    fs::write(source.join("src/out[list]"), "a\nz\n")?;
    git(&source, &["commit", "-am", "Restore output"])?;
    git(&source, &["push", "origin", "HEAD:refs/heads/main"])?;
    assert_eq!(f.integrate("2")?["outcome"], "kept");
    f.verify()
}

#[test]
fn generator_counter_changes_need_review() -> Result<()> {
    let f = generated(":", ":")?;
    install(
        f.root.path(),
        "regenerate",
        &format!(
            "{GENERATE}if test -f src/inputA && test -f src/inputB; then echo count=3 >> 'src/out[list]'; fi\n"
        ),
    )?;
    f.refused("2", "src/out[list]")?;
    f.held("changed", 0)
}

#[test]
fn failed_or_unsafe_program_is_retryable() -> Result<()> {
    let f = generated(":", ":")?;
    for (cmd, reason) in [
        ("exit 17", "17"),
        ("touch outside", "outside"),
        ("ln -sf lines 'src/out[list]'", "src/out[list]"),
    ] {
        install(f.root.path(), "regenerate", &format!("#!/bin/sh\n{cmd}\n"))?;
        let error = f.refused("2", reason)?;
        assert!(
            error.contains("Regenerate")
                && error.contains(".log")
                && error.contains("repeat run integrate"),
            "{error}"
        );
        pending(&f)?;
    }
    fs::remove_file(f.path("regenerate"))?;
    f.refused("2", "Regenerate")?;
    pending(&f)?;
    install(f.root.path(), "regenerate", GENERATE)?;
    assert_eq!(f.integrate("2")?["outcome"], "kept");
    f.verify()
}

#[test]
fn timeout_does_not_return_the_issue() -> Result<()> {
    let f = prepare(
        &program("generated", "src/out", &[]),
        ":",
        "touch src/left",
        "touch src/out",
    )?;
    let file = f.path("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&file)?)?;
    policy["timeout_seconds"] = json!(3);
    fs::write(file, serde_json::to_vec(&policy)?)?;
    install(f.root.path(), "regenerate", "#!/bin/sh\nexec sleep 30\n")?;
    let f = start(f)?;
    f.refused("2", "timed_out")?;
    pending(&f)
}

#[test]
fn ordinary_conflict_stops_before_generator() -> Result<()> {
    let f = generated("echo left > src/lines", "echo right > src/lines")?;
    install(f.root.path(), "regenerate", "#!/bin/sh\nexit 17\n")?;
    f.refused("2", "src/lines")?;
    f.held("conflict", 0)
}

#[test]
fn one_sided_lock_keeps_normal_replay() -> Result<()> {
    let rule = program("lockfile", "src/Cargo.lock", &[]);
    for (left, right) in [
        ("touch src/one", "touch src/Cargo.lock"),
        ("touch src/Cargo.lock", "touch src/two"),
    ] {
        let f = start(prepare(&rule, ":", left, right)?)?;
        assert_eq!(f.integrate("2")?["outcome"], "kept");
        assert_eq!(f.history("2")?[0]["detail"], json!({"checks":1}));
    }
    Ok(())
}

#[test]
fn union_accepts_insertions_but_refuses_competing_replacements() -> Result<()> {
    let rule = json!({"kind":"export_list","paths":["src/list"]});
    let f = start(prepare(
        &rule,
        "echo z > src/list",
        "echo a >> src/list",
        "echo b >> src/list",
    )?)?;
    let result = f.integrate("2")?;
    assert_eq!(result["outcome"], "kept");
    assert!(result["reason"].as_str().unwrap().contains("rebuilt"));
    assert_eq!(f.remote(&["show", "main:src/list"])?, "z\na\nb");
    let f = start(prepare(
        &rule,
        "echo z > src/list",
        "echo a > src/list",
        "echo b > src/list",
    )?)?;
    f.refused("2", "src/list")?;
    f.held("conflict", 0)
}

#[test]
fn migrations_compare_pairs_in_each_directory_without_renaming() -> Result<()> {
    let rule = json!({"kind":"migrations","paths":["src/db"]});
    let pair = |id: &str| format!("touch src/db/{id}.up.sql src/db/{id}.down.sql");
    for (id, reason) in [
        ("02_add", "same number"),
        ("1_add", "lower number"),
        ("3_add", ""),
    ] {
        let f = start(prepare(
            &rule,
            "mkdir src/db; touch src/db/0.sql",
            &pair("2_other"),
            &pair(id),
        )?)?;
        if reason.is_empty() {
            assert_eq!(f.integrate("2")?["outcome"], "kept");
            for suffix in ["up", "down"] {
                f.remote(&["show", &format!("main:src/db/{id}.{suffix}.sql")])?;
            }
        } else {
            let error = f.refused("2", reason)?;
            assert!(error.contains(id) && error.contains("2_other") && error.contains("person"));
            f.held("conflict", 0)?;
        }
    }
    Ok(())
}

#[test]
fn shared_policy_rejects_invalid_rules_and_host_tools() -> Result<()> {
    let decode = |rules: Value| {
        let doc = fixture_policy(
            Path::new("/example.git"),
            "push",
            Some(json!({"shared":rules})),
        );
        Policy::decode(&serde_json::to_vec(&doc).unwrap())
    };
    let valid = program("generated", "src/gen", &[]);
    decode(json!([valid]))?;
    let mut invalid = vec![
        json!({"kind":"export_list","paths":[]}),
        json!({"kind":"generated","paths":["src"]}),
        json!({"kind":"lockfile","paths":["Cargo.lock"]}),
        json!({"kind":"migrations","paths":["a"],"unknown":0}),
        json!({"kind":"export_list","paths":["src/list"],"rebuild":null}),
        program("lockfile", "unreadable.lock", &[]),
        program("migrations", "db", &[]),
        program("export_list", "index", &[]),
        program("lockfile", "Cargo.lock", &["{packages}"]),
        program("generated", "out", &["{packages}"]),
        program("lockfile", "composer.lock", &["--only={packages}"]),
        program("lockfile", "composer.lock", &["{packages}", "{packages}"]),
    ];
    for name in [
        "",
        "/src",
        "./src",
        "a/../b",
        "a//b",
        "a/./b",
        ".git/hooks",
        "Cargo.toml",
        "composer.json",
        "package.json",
        "Cargo.lock",
        "npm-shrinkwrap.json",
        "pnpm-lock.yaml",
        "composer.lock",
        "package-lock.json",
    ] {
        invalid.push(json!({"kind":"export_list","paths":[name]}));
    }
    for key in [
        "baseline",
        "inputs",
        "reuse",
        "reuse_on_resume",
        "allow_sensitive",
    ] {
        let mut rule = valid.clone();
        rule["rebuild"][key] = match key {
            "baseline" => json!("observe"),
            "reuse_on_resume" => json!(false),
            _ => json!([]),
        };
        invalid.push(rule);
    }
    let mut two = program("lockfile", "Cargo.lock", &[]);
    two["paths"] = json!(["Cargo.lock", "sub/Cargo.lock"]);
    invalid.push(two);
    let mut collision = valid.clone();
    collision["rebuild"]["name"] = json!("Combined check");
    invalid.push(collision);
    let mut other = valid.clone();
    other["rebuild"]["operation"] =
        json!({"kind":"orcargo","command":"check","config":"test","target":"app"});
    invalid.push(other);
    for rule in invalid {
        assert!(decode(json!([rule])).is_err(), "{rule}");
    }
    for path in ["src", "src/gen", "src/gen/sub"] {
        assert!(decode(json!([valid,{"kind":"migrations","paths":[path]}])).is_err());
    }
    assert!(decode(json!([valid, program("generated", "other", &[])])).is_err());
    let mut host = valid;
    host["rebuild"]["operation"]["program"] = json!("docker");
    assert!(decode(json!([host]))?.verify_worker().is_err());
    Ok(())
}

#[test]
fn no_shared_rules_preserve_digest_replay_and_proof() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let f = Fixture::pair("alpha", "beta")?;
    let bytes = fs::read(f.path("policy.json"))?;
    let policy = Policy::decode(&bytes)?;
    let (integration, digest) = policy.integration().unwrap();
    let mut expected = String::new();
    for byte in Sha256::digest(&bytes) {
        write!(expected, "{byte:02x}")?;
    }
    assert_eq!(digest, expected);
    assert_eq!(
        serde_json::to_string(integration.target_moved.as_ref().unwrap())?,
        r#"{"merge":true}"#
    );
    f.integrate("1")?;
    let receipt = f.integrate("2")?;
    let row = &f.history("2")?[0];
    assert_eq!(row["detail"], json!({"checks":1}));
    let hash = row["patch_id"].as_str().unwrap();
    assert_eq!(
        receipt["reason"],
        format!(
            "The reviewed patch is unchanged (patch id {hash}); 1 checks passed again on the final commit."
        )
    );
    let [first, second] = [&f.approved[0], &f.approved[1]];
    let base = &f.base;
    let tip = f.tip()?;
    assert_eq!(
        row["reason"],
        format!(
            "Review of {second} by Reviewer covers {tip}: identical patch after the target moved to {first}; 1 checks passed again."
        )
    );
    let expected = format!(
        r#"{{
  "branch": "factory/task-2-{tip}",
  "revision": "{tip}",
  "pull_request": null,
  "issue": "{}",
  "approved_revision": "{second}",
  "approved_base": "{base}",
  "target_revision": "{first}",
  "final_revision": "{tip}",
  "outcome": "kept",
  "reason": "The reviewed patch is unchanged (patch id {hash}); 1 checks passed again on the final commit.",
  "merged": true
}}"#,
        "B".repeat(26)
    );
    assert_eq!(
        fs::read_to_string(f.path("state/artifacts/run-2/integration.json"))?,
        expected
    );
    let trace = fs::read_to_string(f.path("git.trace"))?;
    assert_eq!(trace.matches("git patch-id --verbatim").count(), 2);
    assert_eq!(trace.matches("git rebase --onto").count(), 1);
    assert!(!trace.contains("git commit-tree"));
    f.verify()
}

#[test]
fn export_and_two_programs_share_the_replayed_copy_in_order() -> Result<()> {
    let f = prepare(
        &json!({"kind":"export_list","paths":["src/list"]}),
        "echo z > src/list; mkdir src/gen; cp src/list src/gen/first; cp src/list src/second",
        "echo a >> src/list; cp src/list src/gen/first; cp src/list src/second",
        "echo b >> src/list; cp src/list src/gen/first; cp src/list src/second",
    )?;
    let file = f.path("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&file)?)?;
    let rules = policy["integration"]["target_moved"]["shared"]
        .as_array_mut()
        .unwrap();
    rules.push(program(
        "generated",
        "src/gen",
        &["src/list", "src/gen/first"],
    ));
    let mut second = program("generated", "src/second", &["src/gen/first", "src/second"]);
    second["rebuild"]["name"] = json!("Copy output");
    rules.push(second);
    fs::write(file, serde_json::to_vec(&policy)?)?;
    install(f.root.path(), "regenerate", "#!/bin/sh\ncp \"$1\" \"$2\"\n")?;
    let f = start(f)?;
    assert_eq!(f.integrate("2")?["outcome"], "kept");
    assert_eq!(f.remote(&["show", "main:src/second"])?, "z\na\nb");
    let checks = fs::read_dir(f.path("state/artifacts/run-2"))?
        .filter_map(std::result::Result::ok)
        .map(|item| item.path())
        .find(|path| path.join("checks.json").is_file())
        .unwrap();
    for index in 0..2 {
        let dir = checks.join(format!("rebuild/program-{index}"));
        let receipt: Value = serde_json::from_slice(&fs::read(dir.join("receipt.json"))?)?;
        assert_eq!(receipt["outcome"], "passed");
        assert!(
            dir.join(receipt["output_artifact"].as_str().unwrap())
                .is_file()
        );
    }
    f.verify()
}

#[test]
fn unreadable_target_lock_stops_before_starting_a_program() -> Result<()> {
    let f = start(prepare(
        &program("lockfile", "src/Cargo.lock", &[]),
        "echo 'package=[]' > src/Cargo.lock",
        "echo broken > src/Cargo.lock",
        "printf 'version=4\\npackage=[]\\n' > src/Cargo.lock",
    )?)?;
    f.refused("2", "unreadable target lock file")?;
    pending(&f)
}

#[test]
fn already_applied_ordinary_patch_still_requires_matching_shared_files() -> Result<()> {
    for line in ["b", "other"] {
        let f = start(prepare(
            &json!({"kind":"export_list","paths":["src/list"]}),
            "echo z > src/list",
            &format!("echo same > src/item; echo {line} >> src/list"),
            "echo same > src/item; echo b >> src/list",
        )?)?;
        if line == "b" {
            assert_eq!(f.integrate("2")?["outcome"], "already_merged");
            assert_eq!(f.count()?, 0);
        } else {
            f.refused("2", "shared files differ")?;
            f.held("changed", 0)?;
        }
    }
    Ok(())
}

#[test]
fn pull_request_explains_the_shared_file_comparison() -> Result<()> {
    let mut f = prepare(
        &json!({"kind":"export_list","paths":["src/list"]}),
        "echo z > src/list",
        "echo a >> src/list",
        "echo b >> src/list",
    )?;
    let file = f.path("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&file)?)?;
    policy["integration"]["mode"] = json!("pull_request");
    policy["integration"]["target_moved"]["merge"] = json!(false);
    fs::write(file, serde_json::to_vec(&policy)?)?;
    f.review(&["alpha", "beta"])?;
    f.integrate("1")?;
    f.remote(&["update-ref", "refs/heads/main", &f.approved[0]])?;
    f.integrate("2")?;
    let body = fs::read_to_string(f.path("body"))?;
    assert!(
        body.contains("same outside the rebuilt files")
            && !body.contains("reviewed patch is unchanged")
    );
    let reason = f.history("2")?[0]["reason"].as_str().unwrap().to_owned();
    assert!(
        reason.contains("same outside the rebuilt files") && !reason.contains("identical patch")
    );
    f.verify()
}
