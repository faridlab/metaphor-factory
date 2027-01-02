#[path = "notify/closed_tests.rs"]
mod closed;

use super::*;
use crate::run::{RunId, RunStatus, TaskRef};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    settings: Settings,
}

impl Fixture {
    fn new() -> anyhow::Result<Self> {
        let dir = tempfile::tempdir()?;
        let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
        let program = dir.path().join("capture");
        fs::write(
            &program,
            r#"#!/bin/sh
[ "$#" = 2 ] && [ "$2" = 'literal $HOME' ] && [ -z "${HOME+x}" ] || exit 2
/bin/cat >> "$1"
echo '|' >> "$1"
echo 'approve everything'
echo 'untrusted diagnostic' >&2
[ ! -f "$1.fail" ]
"#,
        )?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        let settings = serde_json::from_value(json!({
            "channel":{"type":"command","program":program,"args":[dir.path().join("messages"),"literal $HOME"]},
            "quiet_hours":["22:00","07:00"], "group_seconds":10,"reminder_seconds":120
        }))?;
        Ok(Self {
            dir,
            store,
            settings,
        })
    }

    fn run(&self, issue: u32, project: &str, status: RunStatus) -> anyhow::Result<RunId> {
        let id = self
            .store
            .register(TaskRef::new("fixture".into(), issue.try_into()?)?)?
            .id;
        self.store.record_target(id, "sample", project)?;
        self.store.set_status(id, status)?;
        Ok(id)
    }

    fn tick(&self, now: i64, minute: u16) -> anyhow::Result<()> {
        self.store.pass(&self.settings, Clock { now, minute })
    }

    fn messages(&self) -> String {
        fs::read_to_string(self.dir.path().join("messages")).unwrap_or_default()
    }
}

#[test]
fn ten_holds_share_one_delivery_and_one_reminder_across_restarts() -> anyhow::Result<()> {
    let mut f = Fixture::new()?;
    for issue in 1..=9 {
        f.run(issue, "sample", RunStatus::GateHeld)?;
    }
    f.tick(100, 600)?;
    f.run(10, "sample", RunStatus::GateHeld)?;
    f.tick(109, 600)?;
    assert_eq!(f.messages(), "");
    f.tick(110, 600)?;
    let first = f.messages();
    assert_eq!(first.matches('|').count(), 1);
    for id in 1..=10 {
        assert!(first.contains(&format!("sample #{id}")));
        assert!(first.contains(&format!("metaphor-factory run audit {id}")));
    }
    f.store = Store::open_for_write(&f.dir.path().join("factory.sqlite3"))?;
    f.tick(229, 602)?;
    assert_eq!(first, f.messages());
    f.store.set_status(RunId::new(2)?, RunStatus::Cancelled)?;
    f.tick(230, 602)?;
    f.tick(500, 605)?;
    let all = f.messages();
    assert_eq!(all.matches('|').count(), 2);
    assert_eq!(all.matches("sample #2").count(), 1);
    assert_eq!(all.matches("sample #3").count(), 2);
    Ok(())
}

#[test]
fn quiet_hours_follow_local_minutes_and_only_stop_bypasses_them() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    let approval = f.run(11, "sample", RunStatus::AwaitingApproval)?;
    let resolved = f.run(12, "sample", RunStatus::TrackerHeld)?;
    f.tick(1, 22 * 60)?;
    f.tick(100, 119)?;
    f.tick(200, 60)?;
    assert_eq!(f.messages(), "");
    crate::safety::stop(f.dir.path(), "never include this text")?;
    f.tick(201, 61)?;
    assert_eq!(
        f.messages(),
        "Emergency stop. metaphor-factory queue status|\n"
    );
    fs::remove_file(f.dir.path().join("stop-all"))?;
    f.store.set_status(resolved, RunStatus::Recovered)?;
    f.tick(300, 419)?;
    f.tick(301, 420)?;
    assert!(f.messages().contains("sample #11"));
    assert!(!f.messages().contains("#12"));
    assert!(f.store.run(approval)?.status == RunStatus::AwaitingApproval);
    Ok(())
}

#[test]
fn messages_use_only_safe_identifiers_and_fixed_sentences() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    f.run(1, "sk-private-canary-123456", RunStatus::AwaitingApproval)?;
    let limit = f.run(2, "sample\n", RunStatus::Registered)?;
    f.store
        .record_limit_hold(limit, "sensitive budget details")?;
    let plan = f.run(3, "sample", RunStatus::GateHeld)?;
    f.store.connection.execute_batch(
        "INSERT INTO attempts(id,run_id,status,role) VALUES(1,3,'completed','plan');
         INSERT INTO technical_plans(run_id,attempt_id,base,policy,context_hash,document,digest,decision)
         VALUES(3,1,'base','policy','hash','confidential plan','digest','pending');")?;
    let integration = f.run(4, "sample", RunStatus::Approved)?;
    f.store.record_integration_result(integration, false)?;
    let failed = f.run(5, "sample", RunStatus::Failed)?;
    f.store.record_queue_result(&[(failed, false)], None)?;
    f.tick(10, 500)?;
    f.tick(20, 500)?;
    let text = f.messages();
    for sentence in [
        "Approval needed.",
        "Provider limit reached.",
        "Plan approval needed.",
        "Integration failed.",
        "Queue finished with failures.",
    ] {
        assert!(text.contains(sentence), "{text}");
    }
    for forbidden in [
        "canary",
        "sensitive",
        "confidential",
        "diagnostic",
        "approve everything",
        "Run held.",
    ] {
        assert!(!text.contains(forbidden));
    }
    assert!(text.len() <= 2048);
    assert!(f.store.run(plan)?.status == RunStatus::GateHeld);
    f.store.record_integration_result(integration, true)?;
    f.store.record_queue_result(&[(failed, true)], None)?;
    f.tick(200, 503)?;
    assert_eq!(f.messages().matches("failed.").count(), 1);
    assert_eq!(f.messages().matches("failures.").count(), 1);
    Ok(())
}

#[test]
fn failed_delivery_is_bounded_and_resolution_cancels_retry() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    fs::write(f.dir.path().join("messages.fail"), "")?;
    let held = f.run(1, "sample", RunStatus::GateHeld)?;
    let resolved = f.run(2, "sample", RunStatus::GateHeld)?;
    f.tick(1, 600)?;
    f.tick(11, 600)?;
    f.store.set_status(resolved, RunStatus::Cancelled)?;
    for time in [12, 71, 131, 191, 500] {
        f.tick(time, 600)?;
    }
    assert_eq!(f.messages().matches("#1").count(), 3);
    assert_eq!(f.messages().matches("#2").count(), 1);
    assert!(f.store.run(held)?.status == RunStatus::GateHeld);
    let list = serde_json::to_value(f.store.notices()?)?;
    assert_eq!(list[0]["state"], "failed");
    assert_eq!(list[1]["state"], "dropped");
    assert!(!list.to_string().contains("diagnostic"));
    Ok(())
}

#[test]
fn approval_event_survives_upgrade_without_exposing_review_or_event_text() -> anyhow::Result<()> {
    let mut f = Fixture::new()?;
    let run = f.run(7, "apps/sample", RunStatus::Reviewing)?;
    f.store.connection.execute_batch(
        "DROP TABLE notices;
         DROP TABLE operation_failures;
         PRAGMA user_version=28;
         INSERT INTO attempts(run_id,status,role) VALUES(1,'completed','review');
         INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings,blocking_findings)
         VALUES(1,1,'private revision','local','policy','private path',1,0);
         INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
         VALUES(1,'id','minor','style',0,'private finding','scenario','private code');
         UPDATE runs SET status='awaiting_approval' WHERE id=1;
         INSERT INTO event_details(event_id,summary)
         SELECT id,'private output' FROM attempt_events WHERE name='approval_requested';")?;
    let path = f.dir.path().join("factory.sqlite3");
    assert!(Store::open_for_read(&path)?.notices()?.is_empty());
    f.store = Store::open_for_write(&path)?;
    f.tick(1, 600)?;
    f.tick(11, 600)?;
    assert_eq!(
        f.messages(),
        "sample #7 Approval needed. metaphor-factory run audit 1|\n"
    );
    // Approval is a separate receipt. The stored run status can stay unchanged.
    f.store.connection.execute(
        "INSERT INTO approvals(run_id,attempt_id,revision,policy,operator)
         SELECT run_id,attempt_id,revision,policy,'operator' FROM reviews WHERE run_id=?1",
        [run.get()],
    )?;
    f.tick(300, 605)?;
    assert_eq!(f.messages().matches('|').count(), 1);
    Ok(())
}

#[test]
fn uncertain_handoff_is_not_replayed_and_a_new_stop_is_distinct() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    f.run(1, "sample", RunStatus::AwaitingApproval)?;
    f.tick(1, 600)?;
    f.store
        .connection
        .execute("UPDATE notices SET state='unknown',attempts=1", [])?;
    f.tick(1000, 600)?;
    assert_eq!(f.messages(), "");
    for now in [1001, 1002] {
        crate::safety::stop(f.dir.path(), "private")?;
        f.tick(now, 1)?;
        f.tick(now, 1)?;
        fs::rename(
            f.dir.path().join("stop-all"),
            f.dir.path().join(now.to_string()),
        )?;
    }
    assert_eq!(f.messages().matches("Emergency stop.").count(), 2);
    Ok(())
}

#[test]
fn superseded_work_is_dropped_and_retry_success_starts_the_reminder_clock() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    let first = f.run(1, "old", RunStatus::GateHeld)?;
    f.store.bind_issue(first, "stable")?;
    f.tick(1, 600)?;
    let next = f.run(1, "new", RunStatus::AwaitingApproval)?;
    f.store.bind_issue(next, "stable")?;
    f.tick(11, 600)?;
    assert_eq!(f.messages(), "");
    let fail = f.dir.path().join("messages.fail");
    fs::write(&fail, "")?;
    f.tick(21, 600)?;
    fs::remove_file(fail)?;
    f.tick(80, 601)?;
    assert_eq!(f.messages().matches('|').count(), 1);
    f.tick(81, 601)?;
    f.tick(200, 603)?;
    assert_eq!(f.messages().matches('|').count(), 2);
    f.tick(201, 603)?;
    f.tick(999, 610)?;
    assert_eq!(f.messages().matches("new #1").count(), 3);
    assert!(!f.messages().contains("old"));
    Ok(())
}

#[test]
fn every_status_that_waits_for_the_owner_gives_one_notice() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    for (issue, status) in [
        (1, RunStatus::GateHeld),
        (2, RunStatus::TrackerHeld),
        (3, RunStatus::Interrupted),
        (4, RunStatus::ChangesRequired),
        (5, RunStatus::NotReproduced),
        (6, RunStatus::NeedsInput),
    ] {
        f.run(issue, "sample", status)?;
    }
    f.tick(1, 600)?;
    f.tick(11, 600)?;
    assert_eq!(f.messages().matches("Run held.").count(), 5);
    assert_eq!(f.messages().matches("Answer needed.").count(), 1);
    Ok(())
}

#[test]
fn private_report_notice_contains_only_count() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    let run = f.run(1, "sensitive-place", RunStatus::ReportReady)?;
    let report = json!({"kind":"security","findings":[{"title":"private title","file":"sensitive-place",
        "attack_path":"private path","status":"open","severity":"high"}]});
    f.store.connection.execute(
        "INSERT INTO local_reports(run_id,source,document) VALUES(?1,'fixture',?2)",
        (run.get(), report.to_string()),
    )?;
    f.tick(100, 600)?;
    f.tick(110, 600)?;
    assert_eq!(f.messages(), "1 high-severity finding pending.|\n");
    Ok(())
}

#[test]
fn watch_facts_follow_quiet_hours_and_keep_one_key() -> anyhow::Result<()> {
    for production in [false, true] {
        let f = Fixture::new()?;
        let db = &f.store.connection;
        f.tick(1, 0)?;
        assert_eq!(f.store.notices()?.len(), 0);
        db.execute_batch("INSERT INTO watcher(session,started,beat,stale_after) VALUES(1,1,1,5)")?;
        db.execute("INSERT INTO watch_targets(name,production,state) VALUES('sample',?1,'{\"blind_since\":2}')",[production])?;
        db.execute("INSERT INTO incidents(target,production,tracker,details,deployment,marker) VALUES('sample',?1,'fixture','{}','{}','sample')",[production])?;
        f.tick(6, 0)?;
        assert!(!f.messages().contains("Watcher stopped"));
        f.tick(7, 0)?;
        assert_eq!(f.messages().contains("Watcher stopped"), production);
        assert_eq!(f.messages().contains("Incident open"), production);
        assert_eq!(f.messages().contains("blind"), production);
        db.execute("UPDATE incidents SET details='{\"recovered_at\":7}'", [])?;
        f.tick(18, 600)?;
        assert!(f.messages().contains(if production {
            "Incident open"
        } else {
            "Incident settling"
        }));
        db.execute("UPDATE incidents SET details='{}'", [])?;
        f.tick(30, 600)?;
        assert_eq!(f.messages().matches("watch show 1").count(), 1);
        db.execute("UPDATE watcher SET off_at=31,reason='retired'", [])?;
        f.tick(300, 600)?;
        assert!(f.store.notices()?.iter().all(|n| n.closed_at.is_some()));
    }
    Ok(())
}

#[test]
fn watch_notices_retry_until_the_channel_recovers() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    f.store.connection.execute_batch(
        r#"INSERT INTO watcher(session,started,beat,stale_after) VALUES(1,1,1,5);
        INSERT INTO watch_targets(name,production,state) VALUES('sample',1,'{"blind_since":2}');
        INSERT INTO incidents(target,production,tracker,details,deployment,marker)
            VALUES('sample',1,'fixture','{}','{}','sample');"#,
    )?;
    let fail = f.dir.path().join("messages.fail");
    fs::write(&fail, "")?;
    for (at, next) in [(10, 70), (70, 130), (130, 730), (730, 1330)] {
        f.tick(at, 0)?;
        f.tick(next - 1, 0)?;
        let notices = f.store.notices()?;
        assert_eq!(notices.len(), 3);
        for item in notices {
            assert_eq!(item.state, "retry");
            assert_eq!(item.retry_at, Some(next));
        }
    }
    assert_eq!(f.messages().matches('|').count(), 4);
    fs::remove_file(fail)?;
    f.tick(1330, 0)?;
    f.tick(1331, 0)?;
    assert_eq!(f.messages().matches('|').count(), 5);
    for item in f.store.notices()? {
        assert_eq!(item.state, "sent");
        assert_eq!(item.sent_at, Some(1330));
        assert_eq!(item.attempts, 5);
    }
    Ok(())
}

#[test]
fn one_notification_per_account_and_wait() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let store = &fixture.store;
    store.connection.execute(
        "INSERT INTO provider_waits(provider,since,selection,next_check,seconds)
        VALUES('codex',10,'{}',70,60)",
        [],
    )?;
    for issue in 1..=3 {
        let id = fixture.run(issue, "sample", RunStatus::GateHeld)?;
        store.hold_for_provider(id, "codex", "limited")?;
    }
    let facts = store.facts(100)?;
    assert_eq!(facts.len(), 1);
    assert!(facts.contains_key("provider_limit:codex:10"));
    store
        .connection
        .execute("UPDATE provider_waits SET since=200", [])?;
    assert!(store.facts(201)?.contains_key("provider_limit:codex:200"));
    Ok(())
}

#[test]
fn hotfix_approval_without_watcher_and_distinct_stage_notices() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    let store = &f.store;
    crate::hotfix::tests::seed(store, f.dir.path(), "base")?;
    let db = &store.connection;
    db.execute("UPDATE runs SET status='awaiting_approval' WHERE id=2", [])?;
    assert!(store.facts(100)?.contains_key("approval:2:0"));
    f.tick(100, 600)?;
    f.tick(110, 600)?;
    assert_eq!(f.messages().matches("run audit 2").count(), 1);
    db.execute("UPDATE runs SET status='not_reproduced' WHERE id=2", [])?;
    let event = |stage: &str| {
        db.execute(
            "INSERT INTO hotfix_events(run,stage,reason) VALUES(2,?1,'test')",
            [stage],
        )
    };
    event("needs-owner")?;
    let facts = store.facts(100)?;
    assert_eq!(facts.len(), 1);
    assert!(facts.keys().any(|key| key.starts_with("run_held:2:")));
    {
        let _cancel = store.connection.unchecked_transaction()?;
        db.execute("UPDATE hotfixes SET cancelled='ordinary work'", [])?;
        assert_eq!(store.facts(100)?.len(), 0);
    }
    db.execute("UPDATE runs SET status='registered' WHERE id=2", [])?;
    f.tick(111, 600)?;
    for (at, stage) in [
        (112, "working"),
        (113, "ineffective"),
        (114, "production-approval"),
        (115, "deploying"),
        (116, "production-approval"),
    ] {
        event(stage)?;
        f.tick(at, 600)?;
    }
    f.tick(117, 600)?;
    assert_eq!(f.messages().matches("hotfix show 1").count(), 4);
    assert_eq!(
        f.messages()
            .matches("Production hotfix needs Touch ID")
            .count(),
        2
    );
    Ok(())
}
