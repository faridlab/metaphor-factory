use super::{Config, Resources, Store, next_request, pending_requests, refresh_hotfixes};
use std::collections::BTreeSet;

#[test]
fn opening_a_second_slot_sees_a_new_hotfix_before_ordinary_work() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.json");
    std::fs::write(&path, r#"{"version":1,"state_dir":"state"}"#)?;
    let config = Config::load(&path)?;
    let store = Store::open_for_write(&config.database_path())?;
    let db = rusqlite::Connection::open(config.database_path())?;
    db.execute_batch("INSERT INTO runs(tracker,issue,status) VALUES('demo',1,'registered'),('demo',2,'registered');
        INSERT INTO queue_entries(run_id,issue_id,request) VALUES(1,'first','{}'),(2,'second','{}');")?;
    let mut pending = pending_requests(&config, &store, None)?;
    let (first, _) = pending.pop_front().unwrap();
    let seen = BTreeSet::from([first.run.get()]);
    let active = [(
        first.run,
        Resources {
            repository: Some("repo".into()),
            ..Resources::default()
        },
    )];
    db.execute_batch("INSERT INTO incidents(target,production,tracker,marker,details,deployment)
        VALUES('sample',0,'demo','marker','{}','{}');
        INSERT INTO runs(tracker,issue,status) VALUES('demo',3,'registered');
        INSERT INTO queue_entries(run_id,issue_id,request) VALUES(3,'urgent','{}');
        INSERT INTO hotfixes(run,incident,target,repository,source,base,running,patch,policy,task,settings)
        VALUES(3,1,'sample','demo','repo','a','1','2','p','task','{}');")?;
    refresh_hotfixes(&config, &store, &mut pending)?;
    assert_eq!(pending[0].0.run.get(), 3);
    assert_eq!(next_request(&pending, &active, &seen, |_| true), Some(0));
    pending[0].1.repository = Some("repo".into());
    pending[0].1.orcargo = true;
    pending[1].1.orcargo = true;
    assert_eq!(next_request(&pending, &active, &seen, |_| false), None);
    assert_eq!(next_request(&pending, &[], &seen, |_| true), Some(0));
    assert_eq!(
        next_request(&pending, &active, &BTreeSet::from([1, 3]), |_| false),
        Some(1)
    );
    let _monitor = config.monitor();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    assert!(super::dispatch_allowed(&store, &cancel)?);
    store.stop_queue("owner", false)?;
    assert!(!super::dispatch_allowed(&store, &cancel)?);
    store.start_queue()?;
    assert!(super::dispatch_allowed(&store, &cancel)?);
    metaphor_factory::safety::stop(config.state_dir(), "stop worker")?;
    assert!(!super::dispatch_allowed(&store, &cancel)?);
    Ok(())
}
