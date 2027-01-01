use super::*;

fn review(path: &str, diff: &str) -> Area {
    Area::reviewed(&[path.into()], Some(diff))
}

#[test]
fn scope_is_component_aware_and_the_diff_replaces_the_plan() {
    let edit = review("src/api.rs", "@@ -1 +1 @@\n-old\n+new");
    for (scope, task, expected) in [
        ("src", "", Kind::SameArea),
        ("src/api.rs", "", Kind::SameArea),
        ("src/api", "", Kind::Independent),
        ("docs", "", Kind::Independent),
        ("docs", "See src/api.rs", Kind::SameArea),
    ] {
        let plan = Area::planned(&[scope.into()], task);
        assert_eq!(plan.compare(&edit).kind, expected);
    }
}

#[test]
fn changed_definition_matches_only_new_calls_and_named_symbols() {
    let api = review(
        "api.rs",
        "@@ -1 +1 @@\n-pub fn reserve() {}\n+pub async fn reserve(n: u32) {}",
    );
    let caller = review(
        "client.rs",
        "@@ -1 +1 @@\n+fn main() { stock::reserve(2); }",
    );
    let old = review("old.rs", "@@ -1 +1 @@\n-reserve();\n+// reserve();");
    for consumer in [caller, Area::planned(&["client".into()], "Use `reserve`")] {
        let estimate = consumer.compare(&api);
        assert_eq!(estimate.kind, Kind::SameContract);
        assert_eq!(estimate.symbol.as_deref(), Some("reserve"));
        assert_eq!(api.compare(&consumer).kind, Kind::SameContract);
    }
    assert_eq!(old.compare(&api).kind, Kind::Independent);
    let a = Area::planned(&["one".into()], "Edit compute_total()");
    let b = Area::planned(&["two".into()], "Change `compute_total`");
    assert_eq!(a.compare(&b).kind, Kind::SameArea);
}

#[test]
fn different_repositories_require_both_configured_files() -> anyhow::Result<()> {
    let service = ("sample".into(), "service".into());
    let client = ("sample".into(), "client".into());
    let api = review("schema/api.json", "");
    let consumer = Area::planned(&["bindings".into()], "");
    let compare = |settings: &Settings, area: &Area| {
        settings
            .compare((&service, &api), (&client, area), false)
            .kind
    };
    assert_eq!(compare(&Settings::default(), &api), Kind::Independent);
    let settings: Settings = serde_json::from_str(
        r#"{"mode":"hold","contracts":[{
        "name":"inventory",
        "files":[{"workspace":"sample","project":"service","file":"schema/api.json"},
                 {"workspace":"sample","project":"client","file":"bindings/api.ts"}]
    }]}"#,
    )?;
    assert_eq!(compare(&settings, &consumer), Kind::SameContract);
    assert_eq!(compare(&settings, &api), Kind::Independent);
    Ok(())
}

#[test]
fn oversized_or_missing_patches_still_use_changed_files() {
    let api = Area::reviewed(&["api.rs".into()], None);
    let plan = Area::planned(&["api.rs".into()], "");
    let estimate = plan.compare(&api);
    assert!(estimate.partial);
    assert_eq!(estimate.kind, Kind::SameArea);
}

#[test]
fn named_files_do_not_turn_directory_names_into_symbols() {
    let left = Area::planned(&["src/one".into()], "Edit `src/one/main.rs`");
    let right = Area::planned(&["src/two".into()], "Edit `src/two/main.rs`");
    assert_eq!(left.compare(&right).kind, Kind::Independent);
}

#[test]
fn active_work_and_unavailable_remote_are_estimates_in_warn_mode() -> anyhow::Result<()> {
    use crate::{run::TaskRef, store::Store};
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    let run = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    let other = store
        .register(TaskRef::new("sample".into(), 2.try_into()?)?)?
        .id;
    store.enqueue_run(run, "one", "{}")?;
    let policy = dir.path().join("policy.json");
    let task = dir.path().join("task.md");
    std::fs::write(&policy, r#"{"write_paths":["src"]}"#)?;
    std::fs::write(&task, "Edit calculate_price()")?;
    let plan = |id| {
        Work::planned(
            id,
            ("sample".into(), ".".into()),
            Some(dir.path().to_owned()),
            &policy,
            &task,
            &"a".repeat(40),
        )
    };
    let settings: Settings = serde_json::from_str(
        r#"{"mode":"warn","pull_requests":[
        {"workspace":"sample","project":".","repository":"-invalid"}
    ]}"#,
    )?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut inspector = Inspector::new(&settings, &cancel);
    let (held, report) = inspector.check(&store, &plan(run), std::iter::once(&plan(other)))?;
    assert!(!held);
    assert_eq!(report["pull_requests"], "not checked");
    assert_eq!(report["estimate"], "same_area");
    assert_eq!(report["comparisons"][0]["other_run"], other.get());
    assert!(store.queue_items()?[0].hold_reason.is_none());
    assert!(
        store
            .override_overlap(run, other, "stale", "owner", "unrelated")
            .is_err()
    );
    assert!(matches!(Settings::default().mode, Mode::Off));
    Ok(())
}

#[test]
fn contract_evidence_identifies_the_file_outside_the_sample() {
    let api = Area::reviewed(
        &["a".into(), "b".into(), "c".into(), "src/lib.rs".into()],
        Some("diff --git a/src/lib.rs b/src/lib.rs\n@@ -1 +1 @@\n+pub fn calculate() {}"),
    );
    let task = Area::planned(&["ui".into()], "Call calculate from the new form");
    let estimate = task.compare(&api);
    assert_eq!(estimate.kind, Kind::SameContract);
    assert_eq!(estimate.other_files, ["src/lib.rs"]);
}

#[test]
fn file_limit_preserves_matches_and_marks_the_estimate_partial() {
    let files: Vec<_> = (0..=MAX_FILES)
        .map(|n| PathBuf::from(format!("src/{n}.rs")))
        .collect();
    let diff = Area::reviewed(&files, Some(""));
    let estimate = Area::planned(&["src/0.rs".into()], "").compare(&diff);
    assert_eq!(estimate.kind, Kind::SameArea);
    assert!(estimate.partial);
}

#[test]
fn cancelled_direct_run_releases_the_queued_writer() -> anyhow::Result<()> {
    use crate::{
        run::{RunStatus, TaskRef},
        store::Store,
    };
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    let active = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    store.record_target(active, "sample", ".")?;
    store.set_status(active, RunStatus::Implementing)?;
    let queued = store
        .register(TaskRef::new("sample".into(), 2.try_into()?)?)?
        .id;
    store.enqueue_run(queued, "two", "{}")?;
    let artifacts = dir.path().join("artifacts/run-1");
    std::fs::create_dir_all(&artifacts)?;
    let policy = artifacts.join("plan.json");
    std::fs::write(&policy, r#"{"write_paths":["src"]}"#)?;
    let task = dir.path().join("task.md");
    std::fs::write(&task, "Change src/main.rs")?;
    let plan = Work::planned(
        queued,
        ("sample".into(), ".".into()),
        None,
        &policy,
        &task,
        &"a".repeat(40),
    );
    let settings: Settings = serde_json::from_str(r#"{"mode":"hold"}"#)?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut inspector = Inspector::new(&settings, &cancel);
    inspector.begin();
    inspector.refresh(&store)?;
    assert!(inspector.check(&store, &plan, std::iter::empty())?.0);
    assert_eq!(store.queued_requests()?.len(), 1);
    store.set_status(active, RunStatus::Cancelled)?;
    inspector.refresh(&store)?;
    assert!(!inspector.check(&store, &plan, std::iter::empty())?.0);
    assert!(store.queue_items()?[0].hold_reason.is_none());
    Ok(())
}
