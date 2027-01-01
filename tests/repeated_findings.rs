#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

use anyhow::{Result, ensure};
use metaphor_factory::store::Store;
use rusqlite::{Connection, params};
use serde_json::Value;

struct History {
    root: tempfile::TempDir,
    db: Connection,
}

impl History {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        fs::write(
            root.path().join("factory.json"),
            r#"{"version":1,"state_dir":"state"}"#,
        )?;
        let path = root.path().join("state/factory.sqlite3");
        Store::open_for_write(&path)?;
        let db = Connection::open(path)?;
        let history = Self { root, db };
        history.review(1, 1, "2020-01-01", "Missing timeout check in src/a.rs:5")?;
        history.review(2, 1, "2020-01-02", "Missing timeout check in worker_id")?;
        history.review(3, 1, "2020-01-03", "Missing timeout check in WorkerPool")?;
        history.db.execute_batch(
            "INSERT INTO run_coordination(run_id, predecessor) VALUES (2,1), (3,2);",
        )?;
        Ok(history)
    }

    fn review(&self, run: i64, issue: i64, day: &str, summary: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO runs VALUES (?1, 'fixture', ?2, 'registered')",
            [run, issue],
        )?;
        self.db.execute(
            "INSERT INTO attempts(id,run_id,status,role,finished_at)
             VALUES (?1,?1,'completed','review',?2)",
            params![run, day],
        )?;
        self.db.execute(
            "INSERT INTO reviews VALUES (?1,?1,'rev','local','policy','.',?2,0)",
            params![run, !summary.is_empty()],
        )?;
        if !summary.is_empty() {
            self.db.execute("INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
                VALUES (?1,'finding-' || ?1,'major','correctness',0,?2,'private scenario','private fix')",
                params![run,summary])?;
        }
        Ok(())
    }

    fn repeated(&self) -> Result<String> {
        self.review(4, 2, "2020-01-04", "Missing timeout check in `connect()`")?;
        self.review(5, 3, "2020-01-05", "missing timeout check in 42.")?;
        let groups = self.groups()?;
        assert_eq!(groups.as_array().map(Vec::len), Some(1));
        Ok(groups[0]["id"].as_str().unwrap().to_owned())
    }

    fn invoke(&self, args: &[&str]) -> Result<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(self.root.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.path().display()),
            )
            .args(["findings"])
            .args(args)
            .output()?)
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let out = self.invoke(args)?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    fn groups(&self) -> Result<Value> {
        let report: Value = serde_json::from_str(&self.run(&["repeated", "--json"])?)?;
        Ok(report["groups"].clone())
    }
}

#[test]
fn independent_issues_form_one_stable_group_with_links() -> Result<()> {
    let h = History::new()?;
    h.db.execute_batch(
        "DROP TABLE finding_rules;
         DROP TABLE finding_proposals;
         PRAGMA user_version=14;",
    )?;
    let path = h.root.path().join("state/factory.sqlite3");
    let snapshot = fs::read(&path)?;
    assert_eq!(h.groups()?, serde_json::json!([]));
    assert_eq!(fs::read(&path)?, snapshot);
    let id = h.repeated()?;
    h.review(6, 4, "2020-01-06", "Missing timeout check in 7")?;
    h.review(7, 5, "2020-01-07", "Missing timeout check in 8")?;
    h.db.execute_batch(
        "UPDATE review_findings SET category='style' WHERE attempt_id=6;
        UPDATE review_findings SET severity='minor' WHERE attempt_id=7;",
    )?;
    h.review(8, 6, "2020-01-08", "Missing retry check in 9")?;
    for run in 9..=11 {
        h.review(run, run, "2020-01-09", "src/f.rs:17 `some_id` 12")?;
    }
    let groups = h.groups()?;
    assert_eq!(groups.as_array().map(Vec::len), Some(1));
    let group = &groups[0];
    assert_eq!(group["id"], id);
    assert_eq!(group["cause"], "missing timeout check in");
    assert_eq!(group["suggestion"]["kind"], "automatic check");
    assert_eq!(group["evidence"].as_array().map(Vec::len), Some(3));
    assert_eq!(group["evidence"][2]["run"], 5);
    assert_eq!(group["evidence"][2]["issue"], 3);
    assert_eq!(group["evidence"][2]["finding"], "finding-5");
    let text = h.run(&["repeated"])?;
    for expected in [
        id.as_str(),
        "fixture",
        "#3",
        "run 5",
        "finding-5",
        "Suggestion",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    let preview = h.run(&["propose", &id])?;
    assert!(preview.contains(&id) && preview.contains("finding-4"));
    assert!(!preview.contains("private"));
    assert_eq!(
        h.db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
        14
    );
    h.run(&["record-rule", &id, "--date", "2020-01-05"])?;
    assert_eq!(h.groups()?[0]["rule"]["introduced"], "2020-01-05");
    Ok(())
}

#[test]
fn citation_warnings_do_not_split_a_repeated_finding() -> Result<()> {
    let h = History::new()?;
    let id = h.repeated()?;
    h.db.execute(
        "UPDATE review_findings SET summary='[unverified decision citation] ' || summary WHERE attempt_id=4",
        [],
    )?;
    let groups = h.groups()?;
    assert_eq!(groups[0]["id"], id);
    assert_eq!(groups[0]["cases"], 3);
    Ok(())
}

#[test]
fn intermediate_reviews_count_once_per_issue_even_after_a_clean_review() -> Result<()> {
    let h = History::new()?;
    let id = h.repeated()?;
    h.db.execute_batch(
        "INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES
             (6,5,'completed','review','2020-01-06'),
             (7,5,'completed','review','2020-01-07');
         INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
             SELECT 6,id,severity,category,anchored,summary,failure_scenario,suggested_fix
             FROM review_findings WHERE attempt_id=5;
         UPDATE reviews SET attempt_id=7, findings=0 WHERE run_id=5;",
    )?;
    let groups = h.groups()?;
    assert_eq!(groups[0]["id"], id);
    assert_eq!(groups[0]["cases"], 3);
    assert_eq!(groups[0]["evidence"].as_array().map(Vec::len), Some(3));
    assert_eq!(groups[0]["evidence"][2]["attempt"], 5);
    Ok(())
}

#[test]
fn older_attempts_keep_their_links_and_rejected_findings_do_not_count() -> Result<()> {
    let h = History::new()?;
    let id = h.repeated()?;
    h.db.execute_batch(
        "INSERT INTO attempts(id,run_id,status,role,finished_at)
             VALUES (10,5,'completed','review','2020-01-05');
         UPDATE reviews SET attempt_id=10, findings=0 WHERE run_id=5;
         INSERT INTO run_coordination(run_id,issue_id) VALUES
             (5,'01K0000000ABCDEFG123456789');",
    )?;
    let preview = h.run(&["propose", &id])?;
    assert!(preview.contains("[[ABCDEFG]]") && preview.contains("attempt 5"));
    h.db.execute_batch(
        "INSERT INTO finding_decisions(attempt_id,finding_id,revision,policy,disposition,operator,reason)
         VALUES (4,'finding-4','rev','policy','rejected','owner','False positive');",
    )?;
    assert_eq!(h.groups()?, serde_json::json!([]));
    Ok(())
}

#[test]
fn compare_distinct_issues_and_reviewed_runs_and_only_flag_inactive_rules() -> Result<()> {
    let h = History::new()?;
    let id = h.repeated()?;
    assert!(!h.run(&["stale-rules", "--days", "30"])?.contains(&id));
    assert!(
        !h.invoke(&["record-rule", &id, "--date", "2020-02-30"])?
            .status
            .success()
    );
    h.run(&["record-rule", &id, "--date", "2020-01-05"])?;
    h.review(6, 6, "2020-01-06", "")?;
    let groups = h.groups()?;
    let rule = &groups[0]["rule"];
    assert_eq!(rule["before"]["cases"], 2);
    assert_eq!(rule["before"]["reviewed_runs"], 4);
    assert_eq!(rule["after"]["cases"], 1);
    assert_eq!(rule["after"]["reviewed_runs"], 2);
    assert!(h.run(&["repeated"])?.contains("too few runs to compare"));
    assert!(h.run(&["stale-rules", "--days", "30"])?.contains(&id));
    let stale: Value = serde_json::from_str(&h.run(&["stale-rules", "--days", "30", "--json"])?)?;
    assert_eq!(stale["groups"][0]["suggestion"]["kind"], "rule review");
    assert!(!h.run(&["stale-rules", "--days", "36500"])?.contains(&id));
    h.review(7, 1, "2020-01-07", "Missing timeout check in src/retry.rs")?;
    h.db.execute_batch("UPDATE attempts SET finished_at=CURRENT_TIMESTAMP WHERE id=7;")?;
    assert!(!h.run(&["stale-rules", "--days", "30"])?.contains(&id));
    assert!(!h.run(&["repeated"])?.contains("too few runs to compare"));
    assert_eq!(h.groups()?[0]["rule"]["after"]["cases"], 1);
    Ok(())
}

#[test]
fn proposal_is_bounded_scanned_and_recovers_a_lost_receipt() -> Result<()> {
    let h = History::new()?;
    let id = h.repeated()?;
    for run in 6..=105 {
        h.review(run, run, "2020-01-06", "Missing timeout check in main.rs")?;
    }
    let root = h.root.path();
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()?
            .success()
    );
    fs::create_dir(root.join(".dit"))?;
    fs::write(root.join(".dit/config.yaml"), "")?;
    let dit = root.join("dit");
    fs::write(
        &dit,
        r##"#!/bin/sh
set -eu
test "$1 $2" = "-W fixture"
shift 2
echo "$1" >> calls
case "$1 $2" in
  "workspace current") echo "fixture $PWD" ;;
  "list "*)
    if test -f ambiguous; then
      echo '2 issues'
    elif test -f proposal; then
      grep -F "$(echo "$2" | cut -d '"' -f 2)" proposal >/dev/null
      printf '#73  backlog  -  Proposal\n1 issue\n'
    else echo '0 issues'; fi ;;
  "issue show") cat proposal ;;
  "issue new")
    test "$3 $4 $5" = "--status backlog --body"
    test ! -f proposal
    printf '%s' "$6" > proposal
    echo "#73 ABCDEFG $7" ;;
  *) exit 1 ;;
esac
"##,
    )?;
    fs::set_permissions(&dit, fs::Permissions::from_mode(0o755))?;
    let preview = h.run(&["propose", &id])?;
    assert!(!root.join("calls").exists());
    assert!(preview.len() < 4096);
    let create = ["propose", &id, "--create"];
    assert!(h.run(&create)?.contains("#73"));
    let body = fs::read_to_string(root.join("proposal"))?;
    assert!(body.contains(&id) && preview.contains(&body));
    assert!(h.run(&create)?.contains("#73"));
    h.db.execute("DELETE FROM finding_proposals", [])?;
    assert!(h.run(&create)?.contains("#73"));
    assert_eq!(h.groups()?[0]["proposal"], "#73");
    h.db.execute("DELETE FROM finding_proposals", [])?;
    fs::write(root.join("ambiguous"), "")?;
    let ambiguous = h.invoke(&create)?;
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("unique DIT proposal"));
    let calls = fs::read(root.join("calls"))?;
    h.db.execute(
        "UPDATE review_findings SET summary=summary || ?1",
        [format!(" ghp_{}", "x".repeat(20))],
    )?;
    let out = h.invoke(&["repeated", "--json"])?;
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["groups"], serde_json::json!([]));
    assert_eq!(report["findings_left_out"], 105);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("ghp_"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("ghp_"));
    assert!(!h.invoke(&["propose", &id])?.status.success());
    assert!(!h.invoke(&create)?.status.success());
    assert_eq!(fs::read(root.join("calls"))?, calls);
    Ok(())
}

#[test]
fn one_bad_finding_does_not_hide_three_good_findings() -> Result<()> {
    let h = History::new()?;
    h.db.execute("DELETE FROM review_findings WHERE attempt_id IN (2,3)", [])?;
    let id = h.repeated()?;
    let secret = format!("ghp_{}", "x".repeat(20));
    h.review(
        6,
        4,
        "2020-01-06",
        &format!("Missing timeout check in {secret}"),
    )?;
    h.db.execute(
        "UPDATE review_findings SET file='private/path.rs' WHERE attempt_id=6",
        [],
    )?;

    for invalid in [false, true] {
        if invalid {
            h.db.execute(
                "UPDATE review_findings SET summary='Missing timeout check in src/a.rs',
                 id='invalid finding' WHERE attempt_id=6",
                [],
            )?;
        }
        let text = h.run(&["repeated"])?;
        let json = h.run(&["repeated", "--json"])?;
        let report: Value = serde_json::from_str(&json)?;
        assert_eq!(report["findings_left_out"], 1);
        assert_eq!(report["groups"][0]["cases"], 3);
        assert!(
            text.contains("1 finding left out: it failed the secret check or has invalid fields")
        );
        let preview = h.run(&["propose", &id])?;
        assert!(preview.contains("finding-5"));
        for output in [&text, &json, &preview] {
            for private in [
                secret.as_str(),
                "finding-6",
                "invalid finding",
                "private/path.rs",
            ] {
                assert!(!output.contains(private));
            }
        }
    }
    Ok(())
}

#[test]
fn ambiguous_titles_and_other_trackers_do_not_inflate_a_pattern() -> Result<()> {
    let h = History::new()?;
    let id = h.repeated()?;
    h.review(6, 4, "2020-01-06", "Missing timeout check in src/b.rs")?;
    h.db.execute("UPDATE runs SET tracker='another' WHERE id=6", [])?;
    for run in 7..=9 {
        h.review(run, run, "2020-01-07", "Missing in src/file.rs")?;
    }
    h.review(
        10,
        10,
        "2020-01-08",
        "Missing timeout check in non-blocking code",
    )?;
    h.review(11, 11, "2020-01-09", "Missing timeout check in code")?;
    h.review(12, 12, "2020-01-10", "Missing timeout check in code")?;
    h.review(13, 13, "2020-01-11", "Missing TLS check")?;
    h.review(14, 14, "2020-01-12", "Missing CSRF check")?;
    h.review(15, 15, "2020-01-13", "Missing JWT check")?;
    let groups = h.groups()?;
    assert_eq!(groups.as_array().map(Vec::len), Some(1));
    assert_eq!(groups[0]["id"], id);
    assert_eq!(groups[0]["cases"], 3);
    Ok(())
}
