use super::*;
use crate::{
    git,
    handoff::{GateOutcome, Revision},
    run::TaskRef,
};
use anyhow::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, fs};

const BASE: &str = "CREATE TABLE people(id INTEGER PRIMARY KEY);";
const UP: &str = "ALTER TABLE people ADD COLUMN note TEXT;";
const DOWN: &str = "ALTER TABLE people DROP COLUMN note;";
const DRIVER: &str = r"
import os, pathlib, sqlite3, sys
assert not {'DATABASE_URL', 'PGHOST', 'PGPASSWORD'} & os.environ.keys()
with sqlite3.connect(os.environ['FACTORY_DATABASE']) as db:
    if sys.argv[1] == 'data':
        db.executemany('INSERT INTO people VALUES (?)', ((i,) for i in range(-1, 1999)))
    else:
        file = pathlib.Path(os.environ['FACTORY_MIGRATION']) if sys.argv[1] == 'one' else next(pathlib.Path('db').glob('*.up.sql'))
        db.executescript(file.read_text())
print('password=private-canary')
";

fn sqlite() -> Value {
    let cmd = |op: &str| json!(["/usr/bin/python3", "-I", "-c", DRIVER, op]);
    json!({"paths":["db"],"engine":"sqlite","paired":true,
        "apply_all":cmd("base"),"apply_one":cmd("one"),"rollback_one":cmd("one"),
        "load_data":cmd("data")})
}

fn commit(root: &Path) -> Result<Revision> {
    git::output(root, &["add", "--all"])?;
    git::output(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    )?;
    Ok(git::text(root, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    run: RunId,
    policy: Policy,
    changes: Changes,
}

impl Fixture {
    fn new(settings: &Value, files: &[(&str, &str)]) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("checkout");
        fs::create_dir_all(root.join("db"))?;
        git::output(&root, &["init", "-q"])?;
        fs::write(root.join("db/002.up.sql"), BASE)?;
        fs::write(root.join("db/002.down.sql"), "DROP TABLE people;")?;
        let base = commit(&root)?;
        for (name, data) in files {
            if data.is_empty() {
                fs::remove_file(root.join(name))?;
            } else {
                fs::write(root.join(name), data)?;
            }
        }
        let changes = Changes {
            base,
            tested: commit(&root)?,
            files: files.iter().map(|(name, _)| (*name).into()).collect(),
        };
        let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
        let run = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        let bytes = serde_json::to_vec(&json!({"version":1,"attempts":1,"timeout_seconds":120,
            "write_paths":["db"],"migrations":settings,
            "gates":[{"name":"other","operation":{"kind":"native","program":"true","args":[]}}]}))?;
        let path = dir.path().join("policy.json");
        fs::write(&path, &bytes)?;
        let mut policy = Policy::decode(&bytes)?;
        policy.bind_path(&root, &path)?;
        Ok(Self {
            dir,
            root,
            store,
            run,
            policy,
            changes,
        })
    }

    fn context<'a>(&'a self, cancel: &'a AtomicBool) -> GateRun<'a> {
        GateRun {
            root: &self.root,
            store: &self.store,
            run: self.run,
            policy: &self.policy,
            changes: &self.changes,
            cancel,
            environment: "fixture",
        }
    }

    fn prove(&self) -> Result<GateRecord> {
        let cancel = AtomicBool::new(false);
        let gate = self.context(&cancel);
        let plan = gate.assess()?.unwrap();
        assert!(!plan.held);
        let record = gate.execute(&plan)?;
        self.store.ensure_resources_released(self.run)?;
        for entry in fs::read_dir(self.dir.path())? {
            assert!(!entry?.file_name().to_string_lossy().starts_with("mf"));
        }
        assert!(!record.redacted_log().contains("canary"));
        assert!(!serde_json::to_string(&record)?.contains("canary"));
        Ok(record)
    }
}

#[test]
fn sqlite_round_trip_on_empty_and_populated_base() -> Result<()> {
    let fixture = Fixture::new(
        &sqlite(),
        &[("db/003.up.sql", UP), ("db/003.down.sql", DOWN)],
    )?;
    let cancel = AtomicBool::new(false);
    let gate = fixture.context(&cancel);
    let plan = gate.assess()?.unwrap();
    let directory = fixture.dir.path();
    gate.record(&plan, directory)?;
    let receipt = directory.join("gate-1.json");
    let record = gate.verify(&plan, &receipt)?;
    let saved: Value = serde_json::from_slice(&fs::read(receipt)?)?;
    assert_eq!(saved["name"], "migrations");
    assert_eq!(saved["policy"], fixture.policy.digest);
    assert_eq!(saved["revision"], fixture.changes.tested.as_str());
    assert!(!saved.to_string().contains("canary"));
    fixture.store.ensure_resources_released(fixture.run)?;
    assert!(
        record.outcome == GateOutcome::Passed,
        "{}",
        record.redacted_log()
    );
    for label in [
        "empty",
        "populated",
        "load_data",
        "rollback_one",
        "reapply",
        "duration_ms",
        "not measured",
    ] {
        assert!(record.redacted_log().contains(label), "{label}");
    }
    Ok(())
}

#[test]
fn loss_and_ineffective_rollback_fail_and_clean_up() -> Result<()> {
    for (up, down, reason) in [
        (
            "DELETE FROM people WHERE id=0; ALTER TABLE people ADD COLUMN note TEXT;",
            DOWN,
            "lost rows in table \"people\"",
        ),
        (
            UP,
            "DELETE FROM people; ALTER TABLE people DROP COLUMN note;",
            "lost rows in table \"people\"",
        ),
        (UP, "SELECT 1;", "schema"),
        (UP, "broken SQL", "rollback_one"),
    ] {
        let record = Fixture::new(
            &sqlite(),
            &[("db/003.up.sql", up), ("db/003.down.sql", down)],
        )?
        .prove()?;
        assert!(record.outcome == GateOutcome::Failed);
        assert!(
            record.redacted_log().contains(reason),
            "{}",
            record.redacted_log()
        );
    }
    Ok(())
}

#[test]
fn static_refusal_before_any_database() -> Result<()> {
    for (files, reason) in [
        (vec![("db/003.up.sql", UP)], "down"),
        (
            vec![("db/001.up.sql", UP), ("db/001.down.sql", DOWN)],
            "order",
        ),
        (vec![("db/002.up.sql", UP)], "released"),
        (vec![("db/002.down.sql", "")], "released"),
    ] {
        let fixture = Fixture::new(&sqlite(), &files)?;
        let cancel = AtomicBool::new(false);
        let gate = fixture.context(&cancel);
        let plan = gate.assess()?.unwrap();
        assert!(plan.held && plan.findings.iter().any(|f| f.summary.contains(reason)));
        assert!(matches!(
            gate.record(&plan, fixture.dir.path()),
            Err(WorkflowError::GateHeld(_))
        ));
        assert!(
            fixture
                .dir
                .path()
                .join("migration-assessment.json")
                .is_file()
        );
        fixture.store.ensure_resources_released(fixture.run)?;
    }
    Ok(())
}

#[test]
fn sql_signals_ignore_quoted_text_and_track_the_table() -> Result<()> {
    let mut settings = sqlite();
    settings["require_rls"] = json!(true);
    let sql = r"/* DROP TABLE a; */ -- DROP TABLE b;
SELECT 'DROP TABLE c;', $x$DROP TABLE d;$x$;
CREATE TABLE secure(id int);
ALTER TABLE secure ENABLE ROW LEVEL SECURITY;
CREATE TABLE exposed(id int);
ALTER TABLE a DROP COLUMN x;
ALTER TABLE a ALTER COLUMN y TYPE text;
ALTER TABLE a ADD z int NOT NULL;
ALTER TABLE a ADD ok int NOT NULL DEFAULT 0;
VACUUM FULL a;
DROP TABLE a;
DO $$BEGIN EXECUTE 'DROP TABLE b'; END$$;
SELECT 'unterminated";
    let fixture = Fixture::new(
        &settings,
        &[("db/003.up.sql", sql), ("db/003.down.sql", DOWN)],
    )?;
    let plan = fixture.context(&AtomicBool::new(false)).assess()?.unwrap();
    let at = |line, term: &str| {
        plan.findings.iter().any(|f| {
            f.file.as_deref() == Some(Path::new("db/003.up.sql"))
                && f.line == Some(line)
                && f.summary.contains(term)
        })
    };
    for (line, term) in [
        (5, "row level"),
        (6, "column"),
        (7, "type"),
        (8, "NOT NULL"),
        (10, "rewrite"),
        (11, "table"),
        (12, "unknown"),
        (13, "unknown"),
    ] {
        assert!(at(line, term), "{line}: {term}");
    }
    for line in [1, 2, 3, 4, 9] {
        assert!(!at(line, "drop") && !at(line, "row level") && !at(line, "NOT NULL"));
    }
    Ok(())
}

#[test]
fn recovery_removes_only_the_reserved_sqlite_file() -> Result<()> {
    let fixture = Fixture::new(
        &sqlite(),
        &[("db/003.up.sql", UP), ("db/003.down.sql", DOWN)],
    )?;
    let cancel = AtomicBool::new(false);
    let db = database::Database::create(&fixture.context(&cancel))?;
    let original = PathBuf::from(db.name());
    let moved = original.with_extension("moved");
    fs::rename(&original, &moved)?;
    fs::write(&original, "foreign")?;
    let store = Store::open_for_write(&fixture.store.path)?;
    assert!(store.confirm_stopped(fixture.run).is_err());
    assert_eq!(fs::read_to_string(&original)?, "foreign");
    fs::rename(moved, &original)?;
    assert!(store.confirm_stopped(fixture.run)? > 0);
    assert!(!original.exists());
    store.ensure_resources_released(fixture.run)?;
    Ok(())
}

#[test]
fn invalid_endpoints_and_relative_programs_are_refused() {
    for host in [
        "",
        "example.org",
        "192.0.2.1",
        "127.0.0.1,example.org",
        "postgres://user:secret@localhost/db",
    ] {
        let mut settings = sqlite();
        settings["engine"] = json!("postgres");
        settings["postgres"] = json!({"host":host,"port":5432,"user":"fixture","bin":"/usr/bin"});
        assert!(
            !serde_json::from_value::<Settings>(settings)
                .unwrap()
                .valid()
        );
    }
    let mut settings = sqlite();
    settings["apply_all"] = json!(["./migrate"]);
    assert!(
        !serde_json::from_value::<Settings>(settings)
            .unwrap()
            .valid()
    );
}

#[test]
#[ignore = "requires a dedicated local PostgreSQL cluster, see docs/migrations.md"]
fn postgres_round_trip() -> Result<()> {
    let path = std::process::Command::new("pg_config")
        .arg("--bindir")
        .output()?;
    let bin = PathBuf::from(String::from_utf8(path.stdout)?.trim());
    let psql = bin.join("psql");
    let one = json!([
        "/bin/sh",
        "-ec",
        r#"exec "$1" -X -w -v ON_ERROR_STOP=1 -c "$(cat "$FACTORY_MIGRATION")""#,
        "fixture",
        psql
    ]);
    let settings = json!({"paths":["db"],"engine":"postgres","paired":true,
        "postgres":{"host":"127.0.0.1","port":55432,"user":"factory_test","bin":bin},
        "apply_all":[psql,"-X","-w","-v","ON_ERROR_STOP=1","-f","db/002.up.sql"],
        "apply_one":one,"rollback_one":one,
        "load_data":[psql,"-X","-w","-c","INSERT INTO people SELECT generate_series(-1,1998)"]});
    let record = Fixture::new(
        &settings,
        &[("db/003.up.sql", UP), ("db/003.down.sql", DOWN)],
    )?
    .prove()?;
    assert!(
        record.outcome == GateOutcome::Passed,
        "{}",
        record.redacted_log()
    );
    Ok(())
}

#[test]
fn versions_include_the_complete_laravel_timestamp() {
    let old = Path::new("2027_01_01_130000_add_name.php");
    assert!(!out_of_order(
        old,
        Path::new("2027_01_01_130001_add_note.php")
    ));
    assert!(out_of_order(
        old,
        Path::new("2027_01_01_130000_duplicate.php")
    ));
    assert!(out_of_order(
        Path::new("10_people.sql"),
        Path::new("2_note.sql")
    ));
}

#[test]
fn generator_must_add_rows_and_preserve_base_data() -> Result<()> {
    let mut settings = sqlite();
    settings["apply_all"] = json!([
        "/usr/bin/python3",
        "-I",
        "-c",
        "import os,sqlite3; db=sqlite3.connect(os.environ['FACTORY_DATABASE']); db.executescript('CREATE TABLE people(id INTEGER PRIMARY KEY); INSERT INTO people VALUES(0);')"
    ]);
    settings["load_data"] = json!([
        "/usr/bin/python3",
        "-I",
        "-c",
        "import os,sqlite3; db=sqlite3.connect(os.environ['FACTORY_DATABASE']); db.executescript('DELETE FROM people;')"
    ]);
    let fixture = Fixture::new(
        &settings,
        &[("db/003.up.sql", UP), ("db/003.down.sql", DOWN)],
    )?;
    let record = fixture.prove()?;
    assert!(record.outcome == GateOutcome::Failed);
    assert!(
        record
            .redacted_log()
            .contains("lost rows in table \"people\"")
    );
    Ok(())
}

#[test]
fn default_generator_and_every_new_step_are_exercised() -> Result<()> {
    let mut settings = sqlite();
    settings["load_data"] = Value::Null;
    let fixture = Fixture::new(
        &settings,
        &[
            ("db/003.up.sql", UP),
            ("db/003.down.sql", DOWN),
            ("db/004.up.sql", "CREATE INDEX notes ON people(note);"),
            ("db/004.down.sql", "DROP INDEX notes;"),
        ],
    )?;
    let record = fixture.prove()?;
    assert!(
        record.outcome == GateOutcome::Passed,
        "{}",
        record.redacted_log()
    );
    assert_eq!(
        record
            .redacted_log()
            .matches("reapply duration_ms=")
            .count(),
        4
    );
    assert!(record.redacted_log().contains("\"people\":1024"));
    Ok(())
}

#[test]
fn cancelling_a_running_command_cleans_up_the_database() -> Result<()> {
    let mut settings = sqlite();
    settings["apply_one"] = json!(["/bin/sleep", "30"]);
    let fixture = Fixture::new(
        &settings,
        &[("db/003.up.sql", UP), ("db/003.down.sql", DOWN)],
    )?;
    let cancel = AtomicBool::new(false);
    let gate = fixture.context(&cancel);
    let plan = gate.assess()?.unwrap();
    let path = fixture.dir.path();
    let record = std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..500 {
                if fs::read_dir(path)
                    .unwrap()
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("mf"))
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        gate.execute(&plan)
    })?;
    assert!(record.cancelled());
    fixture.store.ensure_resources_released(fixture.run)?;
    Ok(())
}

#[test]
fn unrelated_changes_skip_the_gate_and_omitting_settings_preserves_the_plan() -> Result<()> {
    let fixture = Fixture::new(&sqlite(), &[("other.txt", "unrelated")])?;
    assert!(fixture.context(&AtomicBool::new(false)).assess()?.is_none());
    let mut document: Value =
        serde_json::from_slice(&fs::read(fixture.dir.path().join("policy.json"))?)?;
    document.as_object_mut().unwrap().remove("migrations");
    let bytes = serde_json::to_vec(&document)?;
    let legacy = Policy::decode(&bytes)?;
    let plan = serde_json::to_string(&legacy.plan())?;
    assert!(!plan.contains("migration"));
    assert!(serde_json::to_string(&fixture.policy.plan())?.contains("migration_gate"));
    let mut expected = String::new();
    for byte in Sha256::digest(&bytes) {
        write!(expected, "{byte:02x}")?;
    }
    assert_eq!(legacy.digest, expected);
    Ok(())
}

#[test]
fn sql_cannot_redirect_the_client() -> Result<()> {
    for sql in [
        r"\connect another_database",
        "ATTACH DATABASE '/tmp/other' AS other;",
    ] {
        let fixture = Fixture::new(
            &sqlite(),
            &[("db/003.up.sql", sql), ("db/003.down.sql", DOWN)],
        )?;
        let plan = fixture.context(&AtomicBool::new(false)).assess()?.unwrap();
        assert!(plan.held);
    }
    let fixture = Fixture::new(
        &sqlite(),
        &[
            ("db/003.up.sql", r"SELECT '\connect'; -- ATTACH"),
            ("db/003.down.sql", DOWN),
        ],
    )?;
    assert!(
        !fixture
            .context(&AtomicBool::new(false))
            .assess()?
            .unwrap()
            .held
    );
    Ok(())
}

#[test]
fn unavailable_base_is_a_comparison_error() -> Result<()> {
    let fixture = Fixture::new(&sqlite(), &[("readme", "edit")])?;
    let missing = Revision::try_from("0".repeat(40))?;
    assert!(
        comparison(
            &fixture.root,
            &fixture.policy,
            &missing,
            &fixture.changes.tested
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn deployment_fact_compares_the_two_committed_trees() -> Result<()> {
    for (file, expected) in [("db/003.up.sql", "changed"), ("readme", "unchanged")] {
        let fixture = Fixture::new(&sqlite(), &[(file, UP)])?;
        assert_eq!(
            comparison(
                &fixture.root,
                &fixture.policy,
                &fixture.changes.base,
                &fixture.changes.tested
            )?,
            Some(expected)
        );
    }
    Ok(())
}

#[test]
fn deployment_fact_needs_files_in_every_released_migration_folder() -> Result<()> {
    for paths in [json!(["missing"]), json!(["db", "missing"])] {
        let mut settings = sqlite();
        settings["paths"] = paths;
        let fixture = Fixture::new(&settings, &[("readme", "edit")])?;
        assert_eq!(
            comparison(
                &fixture.root,
                &fixture.policy,
                &fixture.changes.base,
                &fixture.changes.tested
            )?,
            None
        );
    }
    Ok(())
}
