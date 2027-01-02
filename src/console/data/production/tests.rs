use super::{Clock, Config, Store, json, read};
use rusqlite::Connection;

#[test]
fn scope_precedes_service_and_incident_limits() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.json");
    let database = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&database)?;
    let target = |project: &str| {
        json!({"tracker":"fixture","for_seconds":1,"recover_seconds":1,
        "settle_seconds":1,"hotfix":{"workspace":"demo","project":project,"environment":"test",
        "policy":"checks.json","approval_seconds":60,"confirm_seconds":60}})
    };
    let mut cfg: Config = serde_json::from_value(json!({"version":1,"state_dir":dir.path(),
        "watch":{"interval_seconds":1,"probe_seconds":1,
        "targets":{"visible":target("one"),"hidden":target("two")}}}))?;
    Connection::open(database)?.execute_batch(r#"
        INSERT INTO watch_targets VALUES('unassigned',0,'{}');
        INSERT INTO incidents(target,production,tracker,details,deployment,marker,closed_at)
        VALUES('visible',0,'demo','{"started_at":1,"signals":{},"checks":{}}','{}','one',unixepoch()-200);
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<101)
        INSERT INTO incidents(target,production,tracker,details,deployment,marker,closed_at)
        SELECT 'hidden',0,'demo','{"started_at":1,"signals":{"alert:private":{"count":1,"last":1}},"checks":{}}',
            '{}','other'||n,unixepoch()-n FROM ids;"#)?;
    let clock = Clock::new()?;
    let all = read(&cfg, &path, Some(&store), &clock)?;
    assert_eq!(all["closed"]["total"], 102);
    assert_eq!(all["targets"]["total"], 3);
    assert!(all.to_string().contains("alert:private"));
    cfg.read_projects = Some(vec![("demo".into(), "one".into())]);
    let scoped = read(&cfg, &path, Some(&store), &clock)?;
    assert_eq!(scoped["closed"]["total"], 1);
    assert_eq!(scoped["closed"]["items"][0]["target"], "visible");
    assert_eq!(scoped["targets"]["total"], 1);
    assert_eq!(scoped["targets"]["items"][0]["name"], "visible");
    for hidden in ["hidden", "alert:private", "unassigned"] {
        assert!(!scoped.to_string().contains(hidden));
    }
    Ok(())
}
