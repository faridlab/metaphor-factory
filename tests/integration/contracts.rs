use super::{Fixture, Value, fs, git, json};
use anyhow::Result;
use rusqlite::Connection;

const REASON: &str = "Reads the shared examples";

impl Fixture {
    fn local() -> Result<Self> {
        let f = Self::prepare()?;
        let path = f.root.path().join("policy.json");
        let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
        policy["integration"]["mode"] = json!("local_branch");
        fs::write(path, serde_json::to_vec(&policy)?)?;
        let f = f.review(None)?;
        f.approve(false, None)?;
        Ok(f)
    }

    fn database(&self) -> Result<Connection> {
        Ok(Connection::open(
            self.root.path().join("state/factory.sqlite3"),
        )?)
    }

    fn register_pair(&self, group: &str) -> Result<()> {
        self.cli(&["workspace", "add", group, "--own"], None)?;
        for folder in ["source", "reader"] {
            self.cli(
                &["space", "add", folder, "--workspace", group, "--no-tracker"],
                None,
            )?;
        }
        Ok(())
    }

    fn spaces(&self) -> Result<()> {
        git(self.root.path(), &["clone", "-q", "source", "reader"])?;
        self.register_pair("studio")
    }

    fn connect(&self, paths: &[&str]) -> Result<Value> {
        let mut args = vec![
            "space",
            "connect",
            "studio/reader",
            "studio/source",
            "--reason",
            REASON,
        ];
        for &path in paths {
            args.extend(["--contract", path]);
        }
        self.cli(&args, None)
    }

    fn warnings(&self) -> Result<Value> {
        self.cli(&["space", "warnings"], None)
    }

    fn now(&self) -> Result<Value> {
        Ok(self.cli(&["console", "data", "now"], None)?["data"]["contract_warnings"].clone())
    }
}

#[test]
fn first_delivery_snapshots_one_warning_and_only_acknowledgement_ends_it() -> Result<()> {
    let f = Fixture::local()?;
    f.spaces()?;
    let answer = f.connect(&["TESTS/one.rs", "Tests", "Tests", "future"])?;
    let paths = json!(["TESTS/one.rs", "Tests", "future"]);
    assert_eq!(answer["contracts_not_found"], json!(["future"]));
    assert_eq!(answer["connections"][0]["contracts"], paths);
    assert_eq!(f.warnings()?, json!([]));
    let receipt = f.integrate(None)?;
    let warnings = f.warnings()?;
    assert_eq!(warnings.as_array().unwrap().len(), 1);
    let row = &warnings[0];
    assert_eq!(row["workspace"], "studio");
    assert_eq!(row["space"], "reader");
    assert_eq!(row["changed_space"], "source");
    assert_eq!(row["tracker"], "fixture");
    assert_eq!(row["issue"], 1);
    assert_eq!(row["run_id"], 1);
    assert_eq!(row["revision"], f.revision);
    assert_eq!(row["delivery"], "local_branch");
    assert_eq!(row["reason"], REASON);
    assert_eq!(row["contracts"], paths);
    assert_eq!(row["files_total"], 2);
    assert_eq!(
        row["files"],
        json!([
            {"path":"tests/one.rs","old_path":null,"change":"changed"},
            {"path":"tests/two.php","old_path":null,"change":"changed"}
        ])
    );
    assert_eq!(row["registered"], true);
    assert!(row["later_run_id"].is_null());
    assert_eq!(f.integrate(None)?, receipt);
    f.connect(&["tests/two.php"])?;
    assert_eq!(f.integrate(None)?, receipt);
    f.cli(
        &["space", "disconnect", "studio/reader", "studio/source"],
        None,
    )?;
    assert_eq!(f.warnings()?, warnings);
    f.connect(&["tests"])?;
    f.integrate(None)?;
    assert_eq!(f.warnings()?, warnings);
    assert_eq!(
        f.cli(&["workspace", "list"], None)?["workspaces"][0]["contract_warnings"],
        warnings
    );
    let panel = f.now()?;
    assert_eq!(panel["total"], 1);
    assert!(
        panel["items"][0]["warned_at"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    let mut shown = panel["items"][0].clone();
    shown.as_object_mut().unwrap().remove("command");
    shown["warned_at"] = row["warned_at"].clone();
    assert_eq!(&shown, row);
    let id = row["id"].to_string();
    assert!(
        panel["items"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(&format!("space acknowledge {id}"))
    );
    let acknowledge = |name: &str, error: Option<&str>| {
        f.cli(&["space", "acknowledge", &id, "--operator", name], error)
    };
    acknowledge("", Some("operator"))?;
    acknowledge("a\nb", Some("operator"))?;
    acknowledge(&format!("sk-proj-{}", "Z".repeat(32)), Some("fingerprint"))?;
    f.cli(
        &["space", "acknowledge", "999", "--operator", "reader"],
        Some("unknown"),
    )?;
    let ended = acknowledge("owner", None)?;
    assert_eq!(ended["acknowledged_by"], "owner");
    assert!(ended["acknowledged_at"].is_number());
    acknowledge("another", Some("already"))?;
    f.integrate(None)?;
    assert_eq!(f.warnings()?, json!([]));
    assert_eq!(f.now()?["total"], 0);
    assert_eq!(
        f.cli(&["space", "warnings", "--all"], None)?,
        json!([ended])
    );
    assert_eq!(f.cli(&["audit", "verify"], None)?["state"], "intact");
    check_history(&f)
}

fn check_history(f: &Fixture) -> Result<()> {
    let db = f.database()?;
    let details = |action| -> Result<Value> {
        let data: String = db.query_row(
            "SELECT document FROM history_details JOIN history_entries USING(seq)
            WHERE action=?1 ORDER BY seq DESC LIMIT 1",
            [action],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str::<Value>(&data)?["fields"].clone())
    };
    assert_eq!(details("space-acknowledge")?["operator"], "owner");
    assert_eq!(
        details("space-disconnect")?["previous_contracts"],
        json!(["tests/two.php"])
    );
    assert_eq!(details("space-connect")?["contracts"], json!(["tests"]));
    Ok(())
}

#[test]
fn only_incoming_links_in_the_same_workspace_warn() -> Result<()> {
    let f = Fixture::local()?;
    f.spaces()?;
    f.connect(&["tests/one.rs"])?;
    for (group, folder) in [("studio", "second"), ("other", "third")] {
        git(f.root.path(), &["clone", "-q", "source", folder])?;
        if group == "other" {
            f.cli(&["space", "sign-in", "studio/source", "--machine"], None)?;
            f.cli(&["workspace", "add", group, "--own"], None)?;
        }
        f.cli(
            &["space", "add", folder, "--workspace", group, "--no-tracker"],
            None,
        )?;
    }
    let link = |from, error| {
        f.cli(
            &[
                "space",
                "connect",
                from,
                "studio/source",
                "--reason",
                REASON,
                "--contract",
                "tests",
            ],
            error,
        )
    };
    link("studio/second", None)?;
    link("other/third", Some("different workspaces"))?;
    f.integrate(None)?;
    f.integrate(None)?;
    let rows = f.warnings()?;
    assert_eq!(rows.as_array().unwrap().len(), 2);
    for (name, count) in [("reader", 1), ("second", 2)] {
        assert!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|w| w["space"] == name && w["files_total"] == count)
        );
    }
    assert!(
        f.cli(&["workspace", "show", "other"], None)?
            .get("contract_warnings")
            .is_none()
    );
    Ok(())
}

#[test]
fn delivery_without_a_match_cannot_warn_retroactively() -> Result<()> {
    for paths in [&[][..], &["elsewhere", "test"][..]] {
        let f = Fixture::local()?;
        f.spaces()?;
        let response = f.connect(paths)?;
        if paths.is_empty() {
            assert!(response.get("contracts_not_found").is_none());
            assert!(response["connections"][0].get("contracts").is_none());
            assert!(response.get("contract_warnings").is_none());
            let details: String = f.database()?.query_row(
                "SELECT document FROM history_details JOIN history_entries USING(seq) WHERE action='space-connect'",[],|r|r.get(0))?;
            assert!(!details.contains("contracts"));
        }
        f.cli(
            &[
                "space",
                "connect",
                "studio/source",
                "studio/reader",
                "--reason",
                REASON,
                "--contract",
                "tests",
            ],
            None,
        )?;
        let receipt = f.integrate(None)?;
        assert!(receipt.get("contract_warnings").is_none());
        f.connect(&["tests"])?;
        assert_eq!(f.integrate(None)?, receipt);
        assert_eq!(f.warnings()?, json!([]));
    }
    let f = Fixture::local()?;
    f.integrate(None)?;
    f.spaces()?;
    f.connect(&["tests"])?;
    f.integrate(None)?;
    assert_eq!(f.warnings()?, json!([]));
    Ok(())
}

#[test]
fn warning_survives_move_removal_and_reuse_of_names_and_folders() -> Result<()> {
    let f = Fixture::local()?;
    f.spaces()?;
    f.connect(&["tests"])?;
    f.integrate(None)?;
    let mut original = f.warnings()?;
    assert_eq!(original.as_array().unwrap().len(), 1);
    let root = f.root.path();
    fs::rename(root.join("reader"), root.join("moved"))?;
    f.cli(&["space", "move", "studio/reader", "moved"], None)?;
    assert_eq!(f.warnings()?, original);
    fs::rename(root.join("moved"), root.join("reader"))?;
    f.cli(&["space", "move", "studio/reader", "reader"], None)?;
    f.cli(&["space", "remove", "studio/source"], None)?;
    assert_eq!(f.now()?["total"], 1);
    f.cli(&["space", "remove", "studio/reader"], None)?;
    original[0]["registered"] = json!(false);
    assert_eq!(f.warnings()?, original);
    f.cli(&["workspace", "remove", "studio"], None)?;
    f.register_pair("studio")?;
    assert_eq!(f.warnings()?, original);
    assert_eq!(f.now()?["total"], 0);
    assert!(
        f.cli(&["workspace", "show", "studio"], None)?
            .get("contract_warnings")
            .is_none()
    );
    for key in ["studio/source", "studio/reader"] {
        f.cli(&["space", "remove", key], None)?;
    }
    f.register_pair("other")?;
    f.cli(
        &[
            "space",
            "connect",
            "other/reader",
            "other/source",
            "--reason",
            REASON,
            "--contract",
            "tests",
        ],
        None,
    )?;
    f.integrate(None)?;
    assert_eq!(f.warnings()?, original);
    Ok(())
}

#[test]
fn prepare_stops_before_publication_and_failed_record_can_be_retried() -> Result<()> {
    let f = Fixture::local()?;
    f.spaces()?;
    f.connect(&["tests"])?;
    let db = f.database()?;
    let base = |value: &str| {
        db.execute(
            r#"UPDATE run_checkpoints SET inputs=json_set(inputs,'$."base revision"',?1)"#,
            [value],
        )
    };
    base(&"0".repeat(40))?;
    f.integrate(Some("repeat run integrate"))?;
    f.assert_no_delivery()?;
    base(&f.base)?;
    db.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON contract_warnings BEGIN SELECT RAISE(ABORT,'unavailable'); END;")?;
    f.integrate(Some("repeat run integrate"))?;
    assert!(
        !f.root
            .path()
            .join("state/artifacts/run-1/integration.json")
            .exists()
    );
    assert_eq!(f.warnings()?, json!([]));
    let branches = || {
        git(
            &f.root.path().join("source"),
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/heads/factory/",
            ],
        )
    };
    assert_eq!(branches()?, f.revision);
    db.execute_batch("DROP TRIGGER interrupt")?;
    f.integrate(None)?;
    assert_eq!(branches()?, f.revision);
    assert_eq!(f.warnings()?.as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn pull_request_warns_on_open_only() -> Result<()> {
    let f = Fixture::setup()?;
    f.spaces()?;
    f.connect(&["tests"])?;
    let root = f.root.path();
    let stop = root.join("stop-before-comment");
    fs::write(&stop, "")?;
    f.approve(false, Some("DIT issue failed"))?;
    f.assert_pending()?;
    assert_eq!(f.warnings()?, json!([]));
    fs::remove_file(stop)?;
    f.approve(false, None)?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    f.integrate(None)?;
    let rows = f.warnings()?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["delivery"], "pull_request");
    let record = root.join("pr.json");
    fs::write(
        &record,
        fs::read_to_string(&record)?.replace("OPEN", "MERGED"),
    )?;
    f.integrate(None)?;
    assert_eq!(f.warnings()?, rows);
    Ok(())
}

#[test]
fn only_a_later_review_in_the_dependent_space_is_shown() -> Result<()> {
    let f = Fixture::local()?;
    f.spaces()?;
    f.connect(&["tests"])?;
    let db = f.database()?;
    let attempt = |run| -> Result<()> {
        db.execute(
            "INSERT INTO runs VALUES(?1,'examples',?1,'awaiting_approval')",
            [run],
        )?;
        db.execute(
            "INSERT INTO run_controls(run_id,workspace,project) VALUES(?1,'studio','reader')",
            [run],
        )?;
        db.execute(
            "INSERT INTO attempts(run_id,status,role) VALUES(?1,'completed','review')",
            [run],
        )?;
        Ok(())
    };
    let review = |run| {
        db.execute("INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings,blocking_findings)
        SELECT ?1,max(id),'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','local','policy','checkout',0,0 FROM attempts WHERE run_id=?1",[run])
    };
    attempt(2)?;
    f.integrate(None)?;
    db.execute(
        "INSERT INTO attempts(run_id,status,role) VALUES(2,'completed','review')",
        [],
    )?;
    review(2)?;
    attempt(3)?;
    assert!(f.warnings()?[0]["later_run_id"].is_null());
    review(3)?;
    assert_eq!(f.warnings()?[0]["later_run_id"], 3);
    db.execute(
        "INSERT INTO attempts(run_id,status,role) VALUES(3,'completed','review')",
        [],
    )?;
    assert!(f.warnings()?[0]["later_run_id"].is_null());
    Ok(())
}

#[test]
fn only_contract_connections_require_a_readable_checkout() -> Result<()> {
    let f = Fixture::local()?;
    f.spaces()?;
    let root = f.root.path();
    fs::rename(root.join("source"), root.join("unavailable"))?;
    assert!(f.connect(&["tests"]).is_err());
    assert_eq!(f.connect(&[])?["connections"][0]["reason"], REASON);
    Ok(())
}

#[test]
fn closed_pull_request_does_not_count_as_delivery() -> Result<()> {
    let f = Fixture::setup()?;
    f.spaces()?;
    f.connect(&["tests"])?;
    f.approve(false, None)?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    let record = f.root.path().join("pr.json");
    fs::write(
        &record,
        fs::read_to_string(&record)?.replace("OPEN", "CLOSED"),
    )?;
    f.integrate(None)?;
    assert_eq!(f.warnings()?, json!([]));
    assert_eq!(
        f.database()?
            .query_row("SELECT count(*) FROM contract_checks", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    Ok(())
}
