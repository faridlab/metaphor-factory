#![cfg(unix)]

use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

const PROJECTS: [&str; 3] = ["library", "service", "website"];

#[test]
fn tests_exact_copies_and_resumes_after_rejected_second_push() -> Result<()> {
    let f = Fixture::new()?;
    let revisions = f.review_with_workspace_rules()?;
    let view = f.approve()?;
    let (digest, data): (String, String) =
        f.db()?
            .query_row("SELECT digest,proof FROM change_set_approvals", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
    let proof: Value = serde_json::from_str(&data)?;
    let at = serde_json::from_str::<Value>(proof["statement"].as_str().unwrap())?["signed_at"]
        .as_i64()
        .unwrap();
    let parts = PROJECTS
        .iter()
        .zip(&revisions)
        .map(|(name, revision)| format!(r#"{{"project":"{name}","revision":"{revision}"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        proof["statement"],
        format!(
            r#"{{"purpose":"metaphor-factory approval","version":1,"operation":"approve-change-set","name":"update","digest":"{digest}","parts":[{parts}],"operator":"owner","method":"terminal","key":null,"signed_at":{at}}}"#
        )
    );
    let evidence = &view["checks"][0];
    assert_eq!(evidence["inputs"]["consumer"]["revision"], revisions[1]);
    assert_eq!(evidence["inputs"]["producers"][0]["revision"], revisions[0]);
    assert_eq!(evidence["changed"], json!(["pin"]));
    f.fail(
        &["run", "integrate", "1", "--policy", "library.json"],
        "changeset integrate update",
    )?;
    let hook = f.path("service.git/hooks/pre-receive");
    install(&hook, "#!/bin/sh\nexit 1\n")?;
    let report = f.failed_integration()?;
    assert_eq!(report["parts"][0]["state"], "merged");
    assert_eq!(report["parts"][1]["state"], "not merged");
    assert!(
        report
            .to_string()
            .contains("Nothing was reverted. Merged parts stay merged.")
    );
    assert_eq!(f.tip("library")?, revisions[0]);
    for name in ["service", "website"] {
        assert_eq!(f.tip(name)?, f.base(name)?);
    }
    fs::remove_file(hook)?;
    install(
        &f.path("library.git/hooks/pre-receive"),
        "#!/bin/sh\nexit 1\n",
    )?;
    // Lose the result of the successful delivery and the failed attempt.
    f.db()?.execute(
        "UPDATE change_set_steps SET state='started', finished_at=NULL",
        [],
    )?;
    assert_eq!(f.show()?["parts"][0]["state"], "merged");
    f.integrate()?;
    f.integrate()?;
    for (name, sha) in PROJECTS.iter().zip(revisions) {
        assert_eq!(f.tip(name)?, sha);
        assert_eq!(git(&f.source(name), &["status", "--porcelain"])?, "");
        assert_eq!(git(&f.remote(name), &["tag"])?, "");
        assert_eq!(git(&f.remote(name), &["branch", "--list", "other"])?, "");
        assert_eq!(fs::read_to_string(f.source(name).join("pin"))?, "old\n");
        assert_eq!(git(&f.remote(name), &["show", "main:pin"])?, "old");
    }
    assert_eq!(
        fs::read_to_string(f.path("workspace/modules/library/value"))?,
        "old"
    );
    assert_eq!(f.cli(&["audit", "verify"])?["state"], "intact");
    let mut config = f.json("factory.json")?;
    config["retention_days"] = json!(0);
    f.save("factory.json", &config)?;
    let preview = f.cli(&["clean"])?;
    assert!(preview.to_string().contains("open change set update"));
    Ok(())
}

#[test]
fn consumer_failure_and_silent_fallback_block_approval() -> Result<()> {
    let f = Fixture::new()?;
    f.review()?;
    for (mode, message) in [
        ("incompatible", "service with library"),
        ("fallback", "released version"),
        ("edit", "producer"),
        ("stop", "service with library"),
    ] {
        fs::write(f.path("mode"), mode)?;
        f.fail(&["changeset", "test", "update"], message)?;
        assert_ne!(f.show()?["checks"][0]["outcome"], "passed");
        assert_eq!(f.tip("library")?, f.base("library")?);
        assert!(f.approve_set("bad").is_err());
    }
    Ok(())
}

#[test]
fn approval_binds_members_files_and_latest_pass() -> Result<()> {
    let f = Fixture::new()?;
    f.review()?;
    let view = f.approve()?;
    f.cli(&["changeset", "test", "update"])?;
    assert_eq!(view["digest"], f.show()?["digest"]);
    for file in ["set.json", "library.json"] {
        let path = f.path(file);
        let old = fs::read(&path)?;
        fs::write(&path, [old.as_slice(), b" "].concat())?;
        assert_eq!(f.show()?["approved"], false);
        f.failed_integration()?;
        fs::write(path, old)?;
    }
    let first = view["checks"][0]["id"].as_i64().unwrap();
    f.db()?.execute(
        "UPDATE change_set_checks SET outcome='interrupted',finished_at=NULL WHERE id=?1",
        [first],
    )?;
    f.failed_integration()?;
    let retry = f.cli(&["changeset", "test", "update"])?;
    assert_ne!(retry["checks"][0]["id"], first);
    assert_eq!(retry["checks"][1]["id"], view["checks"][1]["id"]);
    f.approve_current()?;
    f.cli(&["changeset", "test", "update", "--again"])?;
    assert_ne!(f.show()?["digest"], view["digest"]);
    f.failed_integration()?;
    f.approve_current()?;
    let sha = f.run("library", "4")?;
    assert_ne!(view["parts"][0]["revision"], sha);
    assert!(f.show()?["reason"].as_str().unwrap().contains("library"));
    f.failed_integration()?;
    assert_eq!(f.tip("library")?, f.base("library")?);
    f.cli(&["changeset", "test", "update"])?;
    f.approve_run("4", &sha)?;
    f.approve_current()?;
    f.integrate()?;
    assert_eq!(f.tip("library")?, sha);
    Ok(())
}

#[test]
fn noninteractive_and_unsigned_approvals_are_refused_and_close_frees_runs() -> Result<()> {
    let f = Fixture::new()?;
    let revisions = f.review()?;
    let view = f.approve()?;
    let digest = view["digest"].as_str().unwrap();
    f.fail(
        &[
            "changeset",
            "approve",
            "update",
            "--digest",
            digest,
            "--operator",
            "owner",
        ],
        "terminal",
    )?;
    let mut config = f.json("factory.json")?;
    config["approval"] = json!({"presence":"terminal","enrolment":"keys"});
    f.save("factory.json", &config)?;
    f.terminal(
        &revisions[0],
        &["run", "approve", "1", "--revision", &revisions[0]],
    )?;
    f.terminal(
        &revisions[2],
        &["run", "approve", "3", "--revision", &revisions[2]],
    )?;
    assert_eq!(f.show()?["parts"][0]["proof"], "terminal");
    assert!(f.approve_set(digest).is_err());
    assert!(f.show()?.to_string().contains("unsigned"));
    f.failed_integration()?;
    f.cli(&["changeset", "close", "update", "--operator", "owner"])?;
    config.as_object_mut().unwrap().remove("approval");
    f.save("factory.json", &config)?;
    f.cli(&["run", "integrate", "1", "--policy", "library.json"])?;
    assert_eq!(f.tip("library")?, revisions[0]);
    Ok(())
}

#[test]
fn moved_target_never_replays_or_returns_issue() -> Result<()> {
    let f = Fixture::new()?;
    f.review()?;
    f.approve()?;
    let remote = f.remote("service");
    let other = git(
        &remote,
        &["commit-tree", "main^{tree}", "-p", "main", "-m", "Other"],
    )?;
    git(&remote, &["update-ref", "refs/heads/main", &other])?;
    let view = f.failed_integration()?;
    assert!(view.to_string().contains("target of service moved"));
    assert_eq!(f.tip("service")?, other);
    assert_eq!(f.tip("website")?, f.base("website")?);
    assert_eq!(
        f.db()?.query_row(
            "SELECT count(*) FROM integration_rechecks WHERE run_id=2",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        0
    );
    assert_eq!(fs::read_to_string(f.path("tracker/status2"))?, "review");
    Ok(())
}

#[test]
fn target_changes_between_comparison_and_push() -> Result<()> {
    let f = Fixture::new()?;
    f.review()?;
    f.approve()?;
    let real = Command::new("sh").args(["-c", "command -v git"]).output()?;
    ensure!(real.status.success());
    let git_path = String::from_utf8(real.stdout)?;
    // The new target is an ancestor. An ordinary fast-forward alone would
    // overwrite the rewind even though the observed target is no longer there.
    let remote = f.remote("service");
    let old = git(&remote, &["rev-parse", "main^"])?;
    install(
        &f.path("git"),
        &format!(
            r#"#!/bin/sh
set -eu
real='{}'
case " $* " in
    *" push "*"service.git "*":refs/heads/main "*)
        "$real" -C "$FIXTURE/service.git" update-ref refs/heads/main "{old}"
        ;;
esac
exec "$real" "$@"
"#,
            git_path.trim()
        ),
    )?;
    let view = f.failed_integration()?;
    assert_eq!(view["parts"][0]["state"], "merged");
    assert_eq!(view["parts"][1]["state"], "not merged");
    assert_eq!(f.tip("service")?, old);
    assert_eq!(f.tip("website")?, f.base("website")?);
    assert_eq!(fs::read_to_string(f.path("tracker/status2"))?, "review");
    assert_eq!(
        f.db()?.query_row(
            "SELECT count(*) FROM integration_rechecks WHERE run_id=2 AND outcome!='unchanged'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn pull_request_waits_for_merge_then_reconciles_tracker_failure() -> Result<()> {
    for squash in [false, true] {
        let f = Fixture::new()?;
        let mut policy = f.json("library.json")?;
        policy["integration"] = json!({"mode":"pull_request","target":"main","remote":"origin",
        "approved_push_url":f.remote("library"),"repository":"example/library","branch_prefix":"factory/task-","complete_on_merge":true});
        f.save("library.json", &policy)?;
        let revisions = f.review()?;
        f.approve()?;
        // The PR exists even when its first tracker publication fails.
        fs::write(f.path("stop"), "")?;
        let failed = f.failed_integration()?;
        assert_eq!(failed["parts"][0]["state"], "waiting_for_merge");
        assert!(failed["parts"][0]["error"].is_string());
        assert!(f.path("pr").exists());
        fs::remove_file(f.path("stop"))?;
        for _ in 0..2 {
            let waiting = f
                .command()?
                .args(["changeset", "integrate", "update"])
                .output()?;
            assert_eq!(waiting.status.code(), Some(3), "{waiting:?}");
            assert_eq!(f.tip("service")?, f.base("service")?);
        }
        let remote = f.remote("library");
        fs::rename(&remote, f.path("away"))?;
        assert_eq!(f.show()?["parts"][0]["state"], "unknown");
        f.failed_integration()?;
        fs::rename(f.path("away"), &remote)?;
        let tree = format!("{}^{{tree}}", revisions[0]);
        let mut args = vec!["commit-tree", tree.as_str(), "-m", "Merge", "-p", "main"];
        if !squash {
            args.extend(["-p", revisions[0].as_str()]);
        }
        let merged = git(&remote, &args)?;
        git(&remote, &["update-ref", "refs/heads/main", &merged])?;
        let mut pr = f.json("pr")?;
        pr[0]["state"] = json!("MERGED");
        pr[0]["mergeCommit"] = json!({"oid":merged});
        f.save("pr", &pr)?;
        fs::write(f.path("stop"), "")?;
        assert_eq!(f.failed_integration()?["parts"][0]["state"], "merged");
        fs::remove_file(f.path("stop"))?;
        f.integrate()?;
        assert_eq!(fs::read_to_string(f.path("tracker/status1"))?, "done");
    }
    Ok(())
}

#[test]
fn definition_checks_full_graph_and_checkouts_before_writing() -> Result<()> {
    let f = Fixture::new()?;
    let set = f.json("set.json")?;
    let graph = f.json("graph")?;
    for (pointer, value, reason) in [
        ("/parts/2/project", json!("service"), "service"),
        ("/parts/2/project", json!("unknown"), "unknown"),
        ("/parts/2/project", json!("synced"), "synced"),
        ("/parts/2/project", json!("missing"), "missing"),
        ("/parts/0/project", json!("clone"), "push address"),
        ("/parts/1/checks/0/proof", json!(["./test"]), "library"),
        ("/parts/1/checks/0/command/0", json!("/bin/sh"), "shell"),
        ("/parts/1/checks", json!([]), "service"),
        ("/parts/0/depends_on", json!(["website"]), "website"),
        ("/parts/0/depends_on", json!(["adapter"]), "adapter"),
    ] {
        let mut bad = set.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        f.save("set.json", &bad)?;
        f.fail(&["changeset", "define", "set.json"], reason)?;
    }
    let projects = f.json("projects")?;
    let mut linked = projects.clone();
    linked["data"]["projects"][2]["path"] = json!("./library");
    f.save("projects", &linked)?;
    f.save("set.json", &set)?;
    f.fail(&["changeset", "define", "set.json"], "common directory")?;
    f.save("projects", &projects)?;
    let mut unrelated = set.clone();
    unrelated["parts"][0] = json!({"project":"website","policy":"website.json"});
    f.save("set.json", &unrelated)?;
    f.fail(&["changeset", "define", "set.json"], "website")?;
    f.save("set.json", &set)?;
    let mut cycle = graph.clone();
    cycle["data"]["edges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"from":"library","to":"adapter"}));
    f.save("graph", &cycle)?;
    f.fail(&["changeset", "define", "set.json"], "cycle")?;
    f.save("graph", &graph)?;
    let original = f.json("service.json")?;
    let mut isolated = original.clone();
    isolated["gate_isolation"] = json!("container");
    f.save("service.json", &isolated)?;
    f.fail(&["changeset", "define", "set.json"], "container")?;
    f.save("service.json", &original)?;
    assert!(!f.path("state/factory.sqlite3").exists());
    f.cli(&["changeset", "define", "set.json"])?;
    assert_eq!(f.show()?["parts"][0]["project"], "library");
    f.fail(&["changeset", "define", "set.json"], "update")?;
    Ok(())
}

#[test]
fn reads_do_not_migrate_old_databases() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.path("state"))?;
    f.db()?.execute_batch("CREATE TABLE runs(id INTEGER PRIMARY KEY,tracker TEXT,issue INTEGER,status TEXT); PRAGMA user_version=1;")?;
    for version in [1, 51] {
        f.fail(&["changeset", "list"], "upgrade")?;
        f.fail(&["changeset", "show", "update"], "upgrade")?;
        assert_eq!(
            f.db()?
                .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?,
            version
        );
        f.cli(&[
            "run",
            "register",
            "--tracker",
            "fixture",
            "--issue",
            &version.to_string(),
        ])?;
        assert_eq!(f.cli(&["changeset", "list"])?, json!([]));
        if version == 1 {
            f.db()?.execute_batch("DROP TABLE change_set_steps; DROP TABLE change_set_approvals; DROP TABLE change_set_checks; DROP TABLE change_set_parts; DROP TABLE change_sets; PRAGMA user_version=51;")?;
        }
    }
    Ok(())
}

const CONFIRM: &str = r"
import os,pty,subprocess,sys,select
for key in ('CODEX_THREAD_ID','CODEX_SANDBOX','CLAUDECODE','CLAUDE_CODE_ENTRYPOINT','CI'):
    os.environ.pop(key,None)
master,slave=pty.openpty()
os.write(master,(sys.argv[2]+'\n').encode())
result=subprocess.run([sys.argv[1],*sys.argv[3:],'--operator','owner'],stdin=slave,stderr=slave,timeout=120)
while select.select([master],[],[],0)[0]:
    os.write(2,os.read(master,8192))
sys.exit(result.returncode)
";

const CONSUMER: &str = r#"#!/bin/sh
set -eu
mode=$(cat "$(dirname "$0")/mode")
case "$mode" in
    stop) echo stopped > "$(dirname "$0")/state/stop-all"; sleep 180;;
    edit) echo broken > "$1/src/value";;
    fallback) set -- ;;
esac
dependency=${1:-vendored}
cat "$dependency/src/value" > pin
echo "$dependency/src/value" > resolved
if test "$mode" = incompatible; then grep -q old pin; else grep -Eq 'updated|old|broken' pin; fi
"#;

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let result = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args(args)
        .output()?;
    ensure!(result.status.success(), "{args:?}: {result:?}");
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn install(path: &Path, body: &str) -> Result<()> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn path(&self, file: &str) -> PathBuf {
        self.0.path().join(file)
    }
    fn source(&self, name: &str) -> PathBuf {
        self.path("workspace").join(name)
    }
    fn remote(&self, name: &str) -> PathBuf {
        self.path(&format!("{name}.git"))
    }
    fn tip(&self, name: &str) -> Result<String> {
        git(&self.remote(name), &["rev-parse", "main"])
    }
    fn base(&self, name: &str) -> Result<String> {
        git(&self.source(name), &["rev-parse", "HEAD"])
    }
    fn save(&self, name: &str, data: &Value) -> Result<()> {
        Ok(fs::write(self.path(name), serde_json::to_vec(data)?)?)
    }
    fn json(&self, name: &str) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(self.path(name))?)?)
    }
    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.path("state/factory.sqlite3"))?)
    }

    fn new() -> Result<Self> {
        let f = Self(tempfile::tempdir()?);
        fs::create_dir_all(f.path("workspace/modules/library"))?;
        fs::write(f.path("workspace/modules/library/value"), "old")?;
        fs::write(f.path("workspace/metaphor.yaml"), "")?;
        fs::create_dir_all(f.path("tracker/.dit"))?;
        fs::write(f.path("tracker/.dit/config.yaml"), "fixture")?;
        for id in 1..=4 {
            fs::write(f.path(&format!("tracker/status{id}")), "todo")?;
        }
        for name in ["workspace", "tracker"] {
            init(&f.path(name))?;
        }
        f.save("factory.json",&json!({"version":1,"state_dir":"state","workspaces":{"example":{"root":"workspace","source":"metaphor","environments":{"local":{}}}}}))?;
        f.save("graph",&json!({"version":1,"data":{"nodes":["library","service","website","adapter","missing","clone","synced"],
        "edges":[{"from":"service","to":"adapter"},{"from":"adapter","to":"library"}]}}))?;
        let projects = [
            "library", "service", "website", "missing", "clone", "synced",
        ]
        .map(|name| {
            let path = if name == "synced" {
                "modules/library"
            } else {
                name
            };
            json!({"name":name,"path":path})
        });
        f.save(
            "projects",
            &json!({"version":1,"data":{"projects":projects}}),
        )?;
        for (name, body) in [
            ("metaphor", METAPHOR),
            ("dit", DIT),
            ("gh", GH),
            ("codex", CODEX),
            ("claude", CLAUDE),
            ("test-with", CONSUMER),
            (
                "fixture-check",
                "#!/bin/sh\ngrep -q old vendored/src/value\n",
            ),
        ] {
            install(&f.path(name), body)?;
        }
        fs::write(f.path("mode"), "normal")?;
        for name in PROJECTS {
            f.repository(name)?;
        }
        git(
            &f.path("workspace"),
            &[
                "clone",
                "-q",
                "-b",
                "main",
                f.remote("library").to_str().unwrap(),
                "clone",
            ],
        )?;
        let part = |name: &str, dep: &str| {
            json!({"project":name,"policy":format!("{name}.json"),"checks":[{
            "name":format!("{name} with {dep}"),"seconds":120,"command":[f.path("test-with"),format!("{{producer:{dep}}}")],
            "proof":["./proof",format!("{{producer:{dep}}}")]}]})
        };
        let mut website = part("website", "service");
        website["depends_on"] = json!(["service"]);
        f.save("set.json",&json!({"version":1,"name":"update","issue":"example#12","workspace":"example","environment":"local",
            "parts":[website,part("service","library"),{"project":"library","policy":"library.json"}]}))?;
        Ok(f)
    }

    fn repository(&self, name: &str) -> Result<()> {
        let source = self.source(name);
        let remote = self.remote(name);
        fs::create_dir_all(source.join("src"))?;
        fs::create_dir_all(source.join("vendored/src"))?;
        fs::write(source.join("vendored/src/value"), "old\n")?;
        fs::write(source.join("src/value"), "old\n")?;
        fs::write(source.join("pin"), "old\n")?;
        install(&source.join("proof"), "#!/bin/sh\ncat resolved\n")?;
        init(&source)?;
        git(&source, &["commit", "--allow-empty", "-qm", "Current base"])?;
        fs::create_dir(&remote)?;
        git(&remote, &["init", "--bare", "-q"])?;
        fs::create_dir_all(remote.join("hooks"))?;
        identity(&remote)?;
        git(
            &source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        )?;
        git(&source, &["push", "origin", "HEAD:refs/heads/main"])?;
        self.save(&format!("{name}.json"),&json!({"version":1,"write_paths":["src/"],"timeout_seconds":120,"attempts":1,
        "gates":[{"name":"Pinned","operation":{"kind":"native","program":"fixture-check","args":[]}}],
        "integration":{"mode":"push","target":"main","remote":"origin","branch_prefix":"factory/task-","approved_push_url":remote,"target_moved":{"merge":true}}}))
    }

    fn command(&self) -> Result<Command> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"));
        let path = std::env::join_paths(std::iter::once(self.0.path().to_owned()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))?;
        cmd.current_dir(self.0.path())
            .env("PATH", path)
            .env("FIXTURE", self.0.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null");
        Ok(cmd)
    }
    fn cli(&self, args: &[&str]) -> Result<Value> {
        let output = self.command()?.args(args).output()?;
        ensure!(output.status.success(), "{args:?} {output:?}");
        Ok(serde_json::from_slice(&output.stdout)?)
    }
    fn fail(&self, args: &[&str], reason: &str) -> Result<()> {
        let output = self.command()?.args(args).output()?;
        ensure!(
            !output.status.success() && String::from_utf8_lossy(&output.stderr).contains(reason),
            "{args:?} {output:?}"
        );
        Ok(())
    }
    fn run(&self, name: &str, id: &str) -> Result<String> {
        fs::write(
            self.path("task.md"),
            format!("Update value in {name} for issue {id}."),
        )?;
        self.cli(&["run", "register", "--tracker", "fixture", "--issue", id])?;
        self.cli(&[
            "queue",
            "enqueue",
            id,
            "--workspace",
            "example",
            "--project",
            name,
            "--environment",
            "local",
            "--base",
            &self.base(name)?,
            "--task",
            "task.md",
            "--policy",
            &format!("{name}.json"),
        ])?;
        let result = self.cli(&["queue", "work"])?;
        assert_eq!(result["status"], "awaiting_approval", "{result}");
        if id == "4" {
            self.db()?.execute(
                "UPDATE run_coordination SET predecessor=1 WHERE run_id=4",
                [],
            )?;
        }
        self.cli(&["changeset", "attach", "update", name, "--run", id])?;
        Ok(result["tested_revision"].as_str().unwrap().to_owned())
    }
    fn review_with_workspace_rules(&self) -> Result<Vec<String>> {
        self.cli(&["workspace", "add", "studio", "--own"])?;
        self.cli(&[
            "space",
            "add",
            "workspace/library",
            "--workspace",
            "studio",
            "--no-tracker",
        ])?;
        let original = self.json("factory.json")?;
        let mut config = original.clone();
        config["workspace_rules"] = json!({"studio":{"protected_paths":["deploy"]}});
        self.save("factory.json", &config)?;
        let revisions = self.review()?;
        self.save("factory.json", &original)?;
        let audit = self.cli(&["run", "audit", "1"])?;
        assert_eq!(audit["workspace_rules"]["current"], "removed");
        Ok(revisions)
    }

    fn review(&self) -> Result<Vec<String>> {
        self.cli(&["changeset", "define", "set.json"])?;
        PROJECTS
            .iter()
            .zip(["1", "2", "3"])
            .map(|(name, id)| self.run(name, id))
            .collect()
    }
    fn show(&self) -> Result<Value> {
        self.cli(&["changeset", "show", "update", "--digest"])
    }
    fn approve_run(&self, id: &str, sha: &str) -> Result<()> {
        self.cli(&[
            "run",
            "approve",
            id,
            "--revision",
            sha,
            "--operator",
            "owner",
        ])?;
        Ok(())
    }
    fn approve(&self) -> Result<Value> {
        self.cli(&["changeset", "test", "update"])?;
        for (part, id) in self.show()?["parts"]
            .as_array()
            .unwrap()
            .iter()
            .zip(["1", "2", "3"])
        {
            self.approve_run(id, part["revision"].as_str().unwrap())?;
        }
        self.approve_current()?;
        self.show()
    }
    fn approve_current(&self) -> Result<()> {
        self.approve_set(self.show()?["digest"].as_str().unwrap())
    }
    fn approve_set(&self, digest: &str) -> Result<()> {
        self.terminal(
            digest,
            &["changeset", "approve", "update", "--digest", digest],
        )
    }

    fn terminal(&self, digest: &str, args: &[&str]) -> Result<()> {
        let mut terminal = Command::new("python3");
        for (name, value) in self.command()?.get_envs() {
            terminal.env(name, value.unwrap());
        }
        let output = terminal
            .current_dir(self.0.path())
            .args([
                "-c",
                CONFIRM,
                env!("CARGO_BIN_EXE_metaphor-factory"),
                digest,
            ])
            .args(args)
            .output()?;
        ensure!(output.status.success(), "{output:?}");
        if args.starts_with(&["changeset", "approve"]) {
            let messages = String::from_utf8(output.stderr)?.replace("\r\n", "\n");
            assert!(
                messages.ends_with(&format!(
                    "Type the change set digest to confirm: {digest}\n"
                )),
                "{messages}"
            );
        }
        Ok(())
    }
    fn integrate(&self) -> Result<Value> {
        self.cli(&["changeset", "integrate", "update"])
    }
    fn failed_integration(&self) -> Result<Value> {
        let result = self
            .command()?
            .args(["changeset", "integrate", "update"])
            .output()?;
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        Ok(serde_json::from_slice(&result.stdout)?)
    }
}
fn identity(repo: &Path) -> Result<()> {
    git(repo, &["config", "user.name", "Fixture"])?;
    git(repo, &["config", "user.email", "fixture@example.invalid"])?;
    Ok(())
}
fn init(path: &Path) -> Result<()> {
    git(path, &["init", "-q", "-b", "base"])?;
    identity(path)?;
    git(path, &["add", "."])?;
    git(path, &["commit", "-qm", "Base"])?;
    Ok(())
}
const METAPHOR: &str = r#"#!/bin/sh
case "$*" in
    "graph --json") cat "$FIXTURE/graph";;
    "show projects --json") cat "$FIXTURE/projects";;
    *) exit 1;;
esac
"#;
const CLAUDE: &str = r#"#!/bin/sh
case "$1" in
    --version) echo "0.0.1 (Claude Code)"; exit 0;;
    --help) echo "--restricted --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json"; exit 0;;
    auth) echo '{"loggedIn":true}'; exit 0;;
esac
cat >/dev/null
echo '{"type":"system","subtype":"init","session_id":"fixture"}'
echo '{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"checked","findings":[]}}'
"#;

const DIT: &str = r"#!/usr/bin/env python3
import json,os,pathlib,sys
root = pathlib.Path(os.environ['FIXTURE'])
args = sys.argv[1:]
if args[:2] == ['-W','fixture']:
    os.chdir(root/'tracker')
    args = args[2:]
if args == ['workspace','current']:
    print('fixture '+str(root/'tracker'))
    sys.exit()
actor = args.pop(0)[5:] if args[0].startswith('--me=') else 'fixture'
ids = [x*26 for x in 'ABCD']
def state(n):
    return pathlib.Path('status'+str(n))
if args[0]=='ready':
    items=[dict(number=n,pickable=True,status=state(n).read_text(),locator=dict(id=i)) for n,i in enumerate(ids,1)]
    print(json.dumps(dict(schema='dit.ready',version=1,actor=actor,index=dict(state='current'),ready=dict(items=items))))
    sys.exit()
n = next(i for i,x in enumerate(ids,1) if '#'+str(i) in args or x in args)
issue = ids[n-1]
comments = pathlib.Path('comments'+str(n))
if args[0]=='claim':
    pathlib.Path('owner').write_text(actor)
elif args[:2]==['ai','page']:
    page=dict(id=issue,number=n,status=state(n).read_text())
    if page['status']=='in_progress':
        page['claim']=dict(state='live',by=pathlib.Path('owner').read_text())
    print(json.dumps(dict(schema='dit.issue-context',version=1,issue=page,sections={})))
elif args[:2]==['issue','show']:
    print(comments.read_text() if comments.exists() else '')
elif args[:3]==['issue','comment',issue]:
    if (root/'stop').exists(): sys.exit(1)
    with comments.open('a') as output: print(args[-1],file=output)
elif args[:3]==['issue','set',issue]:
    state(n).write_text(args[3].split('=')[1])
else: raise AssertionError(args)
";

const GH: &str = r"#!/usr/bin/env python3
import json,os,pathlib,sys,subprocess,shutil
root=pathlib.Path(os.environ['FIXTURE'])
args=sys.argv
head=args[args.index('--head')+1]
record=root/'pr'
if args[2]=='list':
    print(record.read_text() if record.exists() else '[]')
else:
    assert args[2]=='create' and not record.exists()
    oid=subprocess.check_output(['git','-C',root/'library.git','rev-parse',head],text=True).strip()
    shutil.copyfile(args[args.index('--body-file')+1],root/'body')
    record.write_text(json.dumps([dict(number=1,url='https://github.com/example/library/pull/1',
        state='OPEN',headRefOid=oid,headRefName=head,baseRefName='main',isCrossRepository=False)]))
";

const CODEX: &str = r#"#!/bin/sh
case "$1" in
    --version) echo "codex-cli 0.0.1"; exit 0;;
    login) exit 0;;
esac
echo '{"type":"thread.started","thread_id":"fixture"}'
case "$(cat)" in
    *"for issue 4"*) echo updated-again > src/value;;
    *) echo updated > src/value;;
esac
python3 - <<'PY'
import json,subprocess
paths=subprocess.check_output(['git','ls-files','-mo','--exclude-standard'],text=True).splitlines()
report=dict(changed_files=paths,gates_run=[],explanation=dict(what_changed='Updated the example',
    why='Keep the example current.',rejected_options=['Leaving it stale'],how_it_can_fail='It can become stale',
    start_reading=paths))
print(json.dumps(dict(type='item.completed',item=dict(type='agent_message',text=json.dumps(report)))))
PY
echo '{"type":"turn.completed"}'
"#;

#[test]
fn merged_step_recovers_warning_after_recording_failed() -> Result<()> {
    let f = Fixture::new()?;
    let revisions = f.review_with_workspace_rules()?;
    f.cli(&[
        "space",
        "add",
        "workspace/service",
        "--workspace",
        "studio",
        "--no-tracker",
    ])?;
    f.cli(&[
        "space",
        "connect",
        "studio/service",
        "studio/library",
        "--reason",
        "reads value",
        "--contract",
        "src",
    ])?;
    f.approve()?;
    f.db()?.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON contract_warnings BEGIN SELECT RAISE(ABORT,'unavailable'); END;")?;
    let report = f.failed_integration()?;
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .contains("changeset integrate")
    );
    assert_eq!(f.tip("library")?, revisions[0]);
    assert!(!f.path("state/artifacts/run-1/integration.json").exists());
    assert_eq!(f.cli(&["space", "warnings"])?, json!([]));
    f.db()?.execute_batch("DROP TRIGGER interrupt")?;
    f.integrate()?;
    assert_eq!(f.tip("library")?, revisions[0]);
    let rows = f.cli(&["space", "warnings"])?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["delivery"], "target");
    assert_eq!(rows[0]["space"], "service");
    assert_eq!(rows[0]["revision"], revisions[0]);
    Ok(())
}
