use super::*;
use steps::{Change, Facts, choose};

fn release_facts() -> Facts<'static> {
    let change = Change {
        start_ms: 100_000,
        end_ms: 110_000,
        configuration: "current",
        version: "2",
        previous: "1",
        base: "1",
        migrations: Some("unchanged"),
        verified: true,
        last: true,
    };
    Facts {
        incident: 120,
        window: 60,
        version: "2",
        configuration: "current",
        recent: true,
        pending: false,
        restart: Some(&[]),
        check: true,
        change: Some(change),
    }
}

#[test]
fn fresh_release_requires_all_proofs_and_never_restarts() {
    let facts = release_facts();
    let change = facts.change.unwrap();
    assert_eq!(choose(&facts), Ok(Step::Rollback));
    for (altered, reason) in [
        (
            Change {
                last: false,
                ..change
            },
            "changed-outside",
        ),
        (
            Change {
                verified: false,
                ..change
            },
            "previous-unverified",
        ),
        (
            Change {
                configuration: "other",
                ..change
            },
            "configuration-changed",
        ),
        (
            Change {
                version: "3",
                ..change
            },
            "version-changed",
        ),
        (
            Change {
                base: "other",
                ..change
            },
            "migration-unknown",
        ),
        (
            Change {
                migrations: None,
                ..change
            },
            "migration-unknown",
        ),
        (
            Change {
                migrations: Some("changed"),
                ..change
            },
            "migration",
        ),
    ] {
        assert_eq!(
            choose(&Facts {
                change: Some(altered),
                ..facts
            }),
            Err(reason)
        );
    }
    assert_eq!(
        choose(&Facts {
            incident: 99,
            ..facts
        }),
        Err("changed-outside")
    );
    assert_eq!(
        choose(&Facts {
            incident: 170,
            ..facts
        }),
        Ok(Step::Rollback)
    );
}

#[test]
fn restart_needs_a_quiet_window_and_a_failed_named_check() {
    let facts = release_facts();
    let old = Facts {
        incident: 171,
        recent: false,
        ..facts
    };
    assert_eq!(choose(&old), Ok(Step::Restart));
    assert_eq!(
        choose(&Facts {
            pending: true,
            ..old
        }),
        Err("unclear-cause")
    );
    assert_eq!(
        choose(&Facts {
            recent: true,
            ..old
        }),
        Err("changed-outside")
    );
    assert_eq!(
        choose(&Facts {
            check: false,
            ..old
        }),
        Err("unclear-cause")
    );
    assert_eq!(
        choose(&Facts {
            restart: None,
            ..old
        }),
        Err("unclear-cause")
    );
}

#[test]
fn stale_unknown_and_recovered_readings_wait() {
    let mut observation = Observation {
        target: "sample".into(),
        production: false,
        started: 10,
        opened: 10,
        waiting: None,
        recovered: None,
        closed_at: None,
        returns: 0,
        at: Some(15),
        stale: 5,
        health: Some("failing".into()),
        check: true,
        ready: true,
    };
    assert!(observation.failing(20));
    assert!(!observation.failing(21));
    observation.ready = false;
    assert!(!observation.failing(20));
    observation.ready = true;
    observation.health = Some("unknown".into());
    assert!(!observation.failing(20));
    observation.health = Some("failing".into());
    observation.recovered = Some(19);
    assert!(!observation.failing(20));
}

#[test]
fn rule_dates_cover_tomorrow_through_ninety_days() -> Result<()> {
    let db = Connection::open_in_memory()?;
    for days in [0, 1, 90, 91] {
        let day: String =
            db.query_row("SELECT date('now',?1)", [format!("+{days} days")], |r| {
                r.get(0)
            })?;
        assert_eq!(rules::end(&db, &day).is_ok(), matches!(days, 1 | 90));
    }
    for invalid in ["tomorrow", "2027-02-30", "2027-1-02"] {
        assert!(rules::end(&db, invalid).is_err());
    }
    Ok(())
}

#[test]
fn reason_table_matches_the_operator_guide() {
    let guide = include_str!("../../docs/service-recovery.md");
    let documented: Vec<_> = guide
        .lines()
        .filter_map(|line| {
            let (code, rest) = line.strip_prefix("| `")?.split_once("` | ")?;
            Some((code, rest.split_once(" | ")?.0))
        })
        .collect();
    assert_eq!(documented.as_slice(), reasons::TABLE);
}
