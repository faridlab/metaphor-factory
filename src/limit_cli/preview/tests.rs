use super::*;
use metaphor_factory::workflow::LimitStep;

#[test]
fn describes_only_the_work_that_will_run() -> anyhow::Result<()> {
    let review = LimitPlan::Continue {
        revision: "0123456789abcdef0123456789abcdef01234567"
            .to_owned()
            .try_into()?,
        round: 2,
        step: LimitStep::Review,
        archive: false,
    };
    let message = describe(&review);
    assert!(
        message.contains("0123456789ab (round 2)") && message.contains("implementation is kept")
    );
    let changed = LimitPlan::StartAgain("policy digest changed".into());
    let message = describe(&changed);
    assert!(message.contains("approved base") && message.contains("policy digest changed"));
    let refused = LimitPlan::Refused("source revision changed".into());
    let message = describe(&refused);
    assert!(message.contains("refused") && message.contains("saved work is kept"));
    assert!(
        unchanged(&review, &changed)
            .unwrap_err()
            .to_string()
            .contains("Repeat the command")
    );
    Ok(())
}

#[test]
fn changed_hold_cannot_be_released_by_an_old_confirmation() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    let id = store
        .register(metaphor_factory::run::TaskRef::new(
            "fixture".into(),
            1.try_into()?,
        )?)?
        .id;
    let db = rusqlite::Connection::open(&path)?;
    let facts = Facts {
        state: store.limit_state(id)?,
        outcome: Outcome::Unstarted,
    };
    let text = message(&Remaining::load(&store), id, &facts, None);
    assert!(text.contains("has not started yet"));
    assert!(!text.contains("repeat the same"));
    db.execute("UPDATE runs SET status='gate_held'", [])?;
    db.execute(
        "INSERT INTO limit_holds(run_id,reason) VALUES(1,'first')",
        [],
    )?;
    let before = store.limit_state(id)?;
    db.execute("UPDATE limit_holds SET reason='second'", [])?;
    let current = Store::open_for_write(&path)?;
    let error = current
        .change_limit(id, Change::Release, || {
            let state = current.limit_state(id)?;
            unchanged(&before, &state)?;
            Ok(state)
        })
        .unwrap_err();
    assert!(error.to_string().contains("Repeat the command"));
    // A second writer can commit during verification. Its change must survive.
    db.busy_timeout(std::time::Duration::ZERO)?;
    let error = current
        .change_limit(id, Change::Release, || {
            let state = current.limit_state(id)?;
            db.execute("UPDATE limit_holds SET reason='third'", [])?;
            Ok(state)
        })
        .unwrap_err();
    assert!(error.to_string().contains("Repeat the command"));
    assert_eq!(current.run(id)?.status.as_str(), "gate_held");
    assert!(!db.query_row("SELECT released FROM limit_holds", [], |r| {
        r.get::<_, bool>(0)
    })?);
    Ok(())
}
