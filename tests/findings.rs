#![cfg(unix)]

use std::fs;
use std::process::Command;

#[test]
fn findings_command_is_available() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let config = root.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .arg("--config")
        .arg(config)
        .args(["run", "finding", "accept", "--help"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

use std::path::Path;

use metaphor_factory::store::Store;
use serde_json::Value;

struct Fixture {
    dir: tempfile::TempDir,
    revision: String,
}

impl Fixture {
    fn git(&self, args: &[&str]) -> anyhow::Result<String> {
        let out = Command::new("git")
            .current_dir(self.dir.path())
            .args(args)
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    }

    fn cli(&self, args: &[&str], error: Option<&str>) -> anyhow::Result<Value> {
        let out = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .arg("--config")
            .arg(self.dir.path().join("factory.json"))
            .args(args)
            .output()?;
        if let Some(expected) = error {
            assert!(!out.status.success());
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(expected),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return Ok(Value::Null);
        }
        anyhow::ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    fn new() -> anyhow::Result<Self> {
        let mut fixture = Self {
            dir: tempfile::tempdir()?,
            revision: String::new(),
        };
        fixture.git(&["init", "-q"])?;
        fixture.commit()?;
        fixture.revision = fixture.git(&["rev-parse", "HEAD"])?;
        let root = fixture.dir.path();
        fs::write(
            root.join("factory.json"),
            r#"{"version":1,"state_dir":"state"}"#,
        )?;
        fs::write(
            root.join(".git/info/exclude"),
            "factory.json\nstate/\nlegacy.sqlite3\n",
        )?;
        fixture.seed_legacy_copy(root)?;
        Ok(fixture)
    }

    fn commit(&self) -> anyhow::Result<()> {
        self.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "Review fixture",
        ])?;
        Ok(())
    }

    fn seed_legacy_copy(&self, root: &Path) -> anyhow::Result<()> {
        let legacy = root.join("legacy.sqlite3");
        Store::open_for_write(&legacy)?;
        let db = rusqlite::Connection::open(&legacy)?;
        db.execute_batch(
            "DROP TABLE finding_decisions;
         DROP TRIGGER run_retention_status;
         DROP TRIGGER run_retention_replacement;
         DROP TABLE run_retention;
             PRAGMA user_version=8;
             INSERT INTO runs VALUES (1, 'fixture', 1, 'registered');
             INSERT INTO attempts (id, run_id, status, role) VALUES (1, 1, 'completed', 'review');
             INSERT INTO review_findings (attempt_id, id, severity, category, anchored, summary, failure_scenario, suggested_fix)
             VALUES (1, 'critical-1', 'critical', 'security', 0, 'Critical finding text', 'failure', 'fix'),
                    (1, 'major-1', 'major', 'correctness', 0, 'Major finding text', 'failure', 'fix'),
                    (1, 'nit-1', 'nit', 'style', 0, 'Nit finding text', 'failure', 'fix');",
        )?;
        db.execute(
            "INSERT INTO reviews VALUES (1, 1, ?1, 'local', 'policy-1', ?2, 3, 2)",
            rusqlite::params![self.revision, root.to_str()],
        )?;
        drop(db);
        fs::create_dir(root.join("state"))?;
        fs::copy(legacy, root.join("state/factory.sqlite3"))?;
        Ok(())
    }

    fn decision(
        &self,
        action: &str,
        finding: &str,
        extra: &[&str],
        error: Option<&str>,
    ) -> anyhow::Result<Value> {
        let mut args = vec![
            "run",
            "finding",
            action,
            "1",
            finding,
            "--revision",
            &self.revision,
            "--operator",
            "fixture-owner",
        ];
        args.extend_from_slice(extra);
        self.cli(&args, error)
    }

    fn approve(&self, error: Option<&str>) -> anyhow::Result<Value> {
        self.cli(
            &[
                "run",
                "approve",
                "1",
                "--revision",
                &self.revision,
                "--operator",
                "fixture-owner",
            ],
            error,
        )
    }
}

#[test]
fn owner_decisions_clear_only_the_current_review_and_survive_migration() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    f.approve(Some("2 unresolved"))?;
    f.decision("accept", "major-1", &[], Some("--reason"))?;
    f.decision(
        "accept",
        "major-1",
        &["--reason", " "],
        Some("requires a reason"),
    )?;
    f.decision(
        "accept",
        "nit-1",
        &["--reason", "Style is acceptable"],
        None,
    )?;
    f.approve(Some("2 unresolved"))?;
    f.decision(
        "accept",
        "critical-1",
        &["--reason", "Verified externally"],
        Some("repeat the critical"),
    )?;
    f.decision(
        "accept",
        "critical-1",
        &[
            "--reason",
            "Verified externally",
            "--confirm-finding",
            "Critical finding text",
        ],
        None,
    )?;
    f.approve(Some("1 unresolved"))?;
    f.decision("reject", "major-1", &["--reason", "False finding"], None)?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(audit["run"]["status"], "awaiting_approval");
    assert_eq!(audit["review"]["blocking_findings"], 0);
    assert_eq!(audit["finding_decisions"].as_array().map(Vec::len), Some(3));
    assert!(!audit.to_string().contains("Critical finding text"));
    assert!(!audit.to_string().contains("fixture-owner"));
    assert_eq!(f.approve(None)?["accepted_findings"]["critical"], 1);

    f.commit()?;
    f.approve(Some("no longer matches"))?;
    let db = rusqlite::Connection::open(f.dir.path().join("state/factory.sqlite3"))?;
    db.execute_batch("INSERT INTO attempts (id, run_id, status, role) VALUES (2, 1, 'completed', 'review');
        UPDATE reviews SET attempt_id=2, policy='policy-2';
        INSERT INTO review_findings SELECT 2,id,severity,category,file,line,anchored,summary,failure_scenario,suggested_fix,status FROM review_findings WHERE attempt_id=1;")?;
    db.execute(
        "UPDATE reviews SET revision=?1",
        [f.git(&["rev-parse", "HEAD"])?],
    )?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(audit["review"]["blocking_findings"], 2);
    let original = rusqlite::Connection::open(f.dir.path().join("legacy.sqlite3"))?;
    assert_eq!(
        original.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
        8
    );
    Ok(())
}
