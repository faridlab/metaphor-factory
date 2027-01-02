use super::{Case, PROGRAM, Result, Value, fs, install, json, profile, resume};

fn counting_case(exit: i32) -> Result<Case> {
    let mut case = Case::new("writer", "c-reader")?;
    let root = case.fixture.root.path();
    let script = r#"if test "$(git rev-parse HEAD)" = "$1"; then
        echo run >> "$2"
        echo baseline-marker
        exit "$3"
    fi"#;
    case.policy["gates"] = json!([{"name":"count","baseline":"observe","environment_variables":["PATH"],
        "operation":{"kind":"native","program":"sh",
        "args":["-c",script,"count",case.fixture.base,root.join("count"),exit.to_string()]}}]);
    Ok(case)
}

#[test]
fn switches_keep_the_same_baseline_and_summary() -> Result<()> {
    for (exit, writer) in [(0, "next-writer"), (1, "last-writer")] {
        let mut case = counting_case(exit)?;
        let root = case.fixture.root.path();
        case.mode("writer", "lost-check")?;
        if writer == "last-writer" {
            install(root, writer, PROGRAM)?;
            case.mode(writer, "ok")?;
            case.mode("next-writer", "lost-check")?;
            case.config["providers"].as_array_mut().unwrap().push(json!({
                "id":writer,"adapter":"codex","roles":["implement"],"executable":root.join(writer)
            }));
            case.policy["providers"]["fallback"]["implement"] =
                json!([profile("next-writer"), profile(writer)]);
        }
        let audit = case.execute(None)?;
        assert_eq!(audit["run"]["status"], "awaiting_approval");
        assert_eq!(fs::read_to_string(root.join("count"))?, "run\n");
        let failed = exit != 0;
        let outcome = if failed { "failed" } else { "passed" };
        assert_eq!(audit["baseline"][0]["outcome"], outcome);
        assert_eq!(audit["baseline"][0]["fixed"], failed);
        let summary = json!([{"gate":"count","outcome":outcome,"exit_code":exit,
            "reason":failed.then_some("exit_nonzero")}]);
        let prompt = fs::read_to_string(root.join(format!("{writer}.prompt")))?;
        assert!(prompt.contains(&summary.to_string()));
        let state = root.join("state");
        let store = metaphor_factory::store::Store::open_for_read(&state.join("factory.sqlite3"))?;
        let events = store.events_after("1".parse()?, 0)?;
        let reused = events
            .iter()
            .filter(|e| e.name == "baseline_finished" && e.result.as_deref() == Some("reused"))
            .count();
        assert_eq!(reused, audit["provider_switches"].as_array().unwrap().len());
        let folder = state.join("artifacts/run-1/baseline");
        let record: Value = serde_json::from_slice(&fs::read(folder.join("gate-0.json"))?)?;
        assert_eq!(record["environment_variables"], json!(["PATH"]));
        let source = record["reused_from"].as_str().unwrap();
        assert!(source.starts_with("run-1-held-"));
        let prior: Value = serde_json::from_slice(&fs::read(state.join(source))?)?;
        assert_eq!(prior["reused_from"].is_string(), writer == "last-writer");
        let log = folder.join(record["output_artifact"].as_str().unwrap());
        assert!(fs::read_to_string(log)?.contains("baseline-marker"));
    }
    Ok(())
}

#[test]
fn a_changed_receipt_or_log_forces_a_fresh_baseline() -> Result<()> {
    for target in ["receipt", "log"] {
        let case = counting_case(0)?;
        let root = case.fixture.root.path();
        case.mode("writer", "lost-check")?;
        let hook = format!(
            "if check and mode == 'lost-check':
    receipt_file = root / 'state/artifacts/run-1/baseline/gate-0.json'
    log_file = receipt_file.with_name(json.loads(receipt_file.read_text())['output_artifact'])
    with {target}_file.open('a') as stream: stream.write(' ')
log('check' if check else 'role')"
        );
        install(
            root,
            "writer",
            &PROGRAM.replace("log('check' if check else 'role')", &hook),
        )?;
        case.execute(None)?;
        assert_eq!(
            fs::read_to_string(root.join("count"))?,
            "run\nrun\n",
            "{target}"
        );
    }
    Ok(())
}

#[test]
fn interruption_rechecks_bindings_and_repeats_the_baseline() -> Result<()> {
    let mut case = counting_case(0)?;
    let f = &case.fixture;
    let root = f.root.path();
    let pause = r#"if test -f "$1/stop-baseline"; then
        touch "$1/paused"
        while test -f "$1/stop-baseline"; do sleep 0.05; done
        touch "$1/exited"
    fi"#;
    case.policy["gates"].as_array_mut().unwrap().push(json!({
        "name":"pause","baseline":"must_pass",
        "operation":{"kind":"native","program":"sh","args":["-c",pause,"pause",root]}
    }));
    case.prepare()?;
    f.cli(&case.args(true), None)?;
    fs::write(root.join("stop-baseline"), "")?;
    resume::interrupt(f, "baseline")?;
    let args = ["run", "resume", "1", "--confirmed-stopped"];
    let changed = f
        .runner()?
        .args(args)
        .env("XDG_CACHE_HOME", root.join("changed"))
        .output()?;
    assert!(!changed.status.success());
    assert!(String::from_utf8_lossy(&changed.stderr).contains("environment changed"));
    let mut policy = case.policy.clone();
    policy["gates"][0]["name"] = json!("changed");
    fs::write(root.join("policy.json"), serde_json::to_vec(&policy)?)?;
    f.cli(&args, Some("policy digest"))?;
    fs::write(root.join("policy.json"), serde_json::to_vec(&case.policy)?)?;
    f.cli(&args, None)?;
    assert_eq!(fs::read_to_string(root.join("count"))?, "run\nrun\n");
    Ok(())
}
