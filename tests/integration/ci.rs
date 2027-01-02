use super::{Fixture, git, install, resume};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};

const GH: &str = r"#!/usr/bin/env python3
import json, os, pathlib, sys
root = pathlib.Path(__file__).parent
mode = (root / 'mode').read_text()
args = sys.argv[1:]
assert args[0] == 'api' and '--include' in args
assert args[args.index('--hostname')+1] == 'github.com'
assert args[args.index('--method')+1] == 'GET'
assert os.environ['GH_PROMPT_DISABLED'] == '1'
assert not any(key in os.environ for key in ['GH_TOKEN','GITHUB_TOKEN','FIXTURE'])
path = args[-1].lstrip('/')
with (root / 'requests').open('a') as out:
    print(path, file=out)
assert path.startswith('repos/example/fixture/')
sha = (root / 'sha').read_text() if (root / 'sha').exists() else ''
def respond(data, status=200, headers=''):
    print(f'HTTP/2.0 {status}\r\n{headers}\r')
    print(json.dumps(data))
    sys.exit(int(status != 200))
if mode == 'offline':
    sys.exit('untrusted message')
if mode == 'rate':
    respond({}, 429, 'Retry-After: 60\r\n')
if mode == 'malformed':
    print('HTTP/2.0 200 OK\r\n\r\nuntrusted message')
    sys.exit()
if '/git/commits/' in path:
    if mode == 'signed-out':
        respond({}, 401)
    if mode == 'unknown':
        respond({}, 404)
    sha = path.split('/')[-1]
    (root / 'sha').write_text(sha)
    respond({'sha':sha})
attempt = 2 if mode == 'rerun' else 1
if '/actions/runs?' in path:
    assert f'head_sha={sha}' in path
    repo = {'full_name':'example/fixture'}
    run = dict(id=17,run_number=4,run_attempt=attempt,repository=repo,head_repository=repo,event='push',
               head_sha=sha,path='.github/workflows/build.yml',status='completed')
    if mode in ('schedule', 'pull_request'): run['event'] = mode
    if mode == 'repo': run['repository'] = {'full_name':'example/other'}
    if mode == 'fork': run['head_repository'] = {'full_name':'example/other'}
    if mode == 'commit': run['head_sha'] = 'a'*40
    if mode == 'file': run['path'] = '.github/workflows/other.yml'
    if mode == 'waiting': run['status'] = 'in_progress'
    runs = [run,dict(run,run_attempt=1)] if mode == 'rerun' else [run]
    if mode == 'mixed':
        runs = [dict(run,id=18,run_number=5),dict(run,event='workflow_dispatch')]
    respond(dict(total_count=len(runs),workflow_runs=runs))
assert f'/actions/runs/17/attempts/{attempt}/jobs?' in path
job = dict(id=91,run_id=17,run_attempt=attempt,head_sha=sha,name='Linux',
           html_url='https://github.com/example/fixture/actions/runs/17/job/91',
           status='completed',conclusion='success',started_at='2026-01-01T00:00:01Z',
           completed_at='2026-01-01T00:00:02Z',steps=[{'name':'untrusted message'}])
if mode == 'time': job['started_at'] = '2026-99-99T99:00:01Z'
if mode == 'job': job['name'] = 'Other'
if mode == 'job-commit': job['head_sha'] = 'b'*40
if mode == 'wrong-id': job['html_url'] = 'https://github.com/example/fixture/actions/runs/17/job/90'
if mode == 'link': job['html_url'] = 'https://github.com.invalid/example/fixture/actions/runs/17/job/91'
if mode == 'rerun': job['conclusion'] = 'failure'
if mode == 'cancelled': job['conclusion'] = 'cancelled'
if mode == 'waiting': job.update(status='in_progress',conclusion=None,completed_at=None)
if mode == 'unexpected': job['conclusion'] = 'untrusted message'
jobs = [] if mode == 'missing' else [job]
respond(dict(total_count=len(jobs),jobs=jobs))
";

const HASH: &str = "58234c4f69a6b13c0b28c90c6f3a4a79b6a055b1ddddc6c95c799fd96713e5cd";
const WORKFLOW: &str = "name: Build\n";

fn prepare(mode: &str, stop: &str) -> Result<Fixture> {
    prepare_event(mode, stop, None)
}

fn prepare_event(mode: &str, stop: &str, event: Option<&str>) -> Result<Fixture> {
    let mut f = resume::fixture(stop, true)?;
    let root = f.root.path();
    let source = root.join("source");
    fs::create_dir_all(source.join(".github/workflows"))?;
    let contents = if mode == "changed" {
        "name: Changed\n"
    } else {
        WORKFLOW
    };
    fs::write(source.join(".github/workflows/build.yml"), contents)?;
    git(&source, &["add", ".github"])?;
    git(&source, &["commit", "-qm", "Add workflow"])?;
    f.base = git(&source, &["rev-parse", "HEAD"])?;
    let timeout = if matches!(mode, "waiting" | "rate" | "schedule")
        || (mode == "pull_request" && event.is_none())
    {
        4
    } else {
        120
    };
    let mut policy = json!({
        "version":1,"write_paths":["tests/"],"timeout_seconds":timeout,"attempts":1,
        "remediation":{"gate_attempts":1},
        "gates":[{"name":"Build","reuse_on_resume":true,"operation":{
            "kind":"ci","provider":"github","repository":"example/fixture",
            "workflow":".github/workflows/build.yml","job":"Linux",
            "required_conclusion":"success","workflow_sha256":HASH
        }}]
    });
    if let Some(event) = event {
        policy["gates"][0]["operation"]["event"] = json!(event);
    }
    if mode == "baseline" {
        policy["gates"][0]["baseline"] = json!("must_pass");
    }
    fs::write(root.join("policy.json"), serde_json::to_vec(&policy)?)?;
    fs::write(root.join("mode"), mode)?;
    install(root, "gh", GH)?;
    f.enqueue(None)?;
    Ok(f)
}

fn receipt(f: &Fixture) -> Result<Value> {
    let dir = f.root.path().join("state/artifacts/run-1/round-1");
    let text = fs::read_to_string(dir.join("gate-0.json"))?;
    let record: Value = serde_json::from_str(&text)?;
    let log = fs::read_to_string(dir.join(record["output_artifact"].as_str().unwrap()))?;
    for data in [&text, &log] {
        assert!(!data.contains("untrusted message"));
        assert!(!data.contains("github.com.invalid"));
    }
    Ok(record)
}

#[test]
fn approved_ci_job_is_evidence_only() -> Result<()> {
    let f = prepare("passed", "")?;
    let result = f
        .runner()?
        .env("GH_TOKEN", "unused")
        .env("GITHUB_TOKEN", "unused")
        .args(["queue", "work"])
        .output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let run: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(run["status"], "awaiting_approval");
    let record = receipt(&f)?;
    let ci = &record["ci"];
    assert_eq!(record["outcome"], "passed");
    assert_eq!(ci["state"], "passed");
    assert_eq!(ci["event"], "push");
    assert_eq!(ci["commit"], run["tested_revision"]);
    assert_eq!(ci["workflow_sha256"], HASH);
    assert_eq!(ci["attempt"], 1);
    assert_eq!(
        ci["url"],
        "https://github.com/example/fixture/actions/runs/17/job/91"
    );
    assert_eq!(ci["completed_at"], "2026-01-01T00:00:02Z");
    let mut edited = record;
    edited["ci"]["url"] = json!("https://github.com/other/fixture/actions/runs/17/job/91");
    let saved: metaphor_factory::gates::GateRecord = serde_json::from_value(edited)?;
    assert!(saved.ci.unwrap().job_url().is_none());
    f.assert_no_delivery()
}

#[test]
fn other_events_wait_for_the_expected_event() -> Result<()> {
    for (mode, event) in [
        ("schedule", Some("workflow_dispatch")),
        ("pull_request", None),
    ] {
        let f = prepare_event(mode, "", event)?;
        let expected = event.unwrap_or("push");
        let out = f.runner()?.args(["queue", "work"]).output()?;
        let record = receipt(&f)?;
        assert_eq!(record["ci"]["event"], expected);
        assert_eq!(record["ci"]["waited"].as_bool(), Some(true));
        assert_eq!(record["ci"]["state"], "unavailable");
        assert_eq!(record["failure_reason"], "timed_out");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(&format!("Expected event {expected}."))
        );
        let requests = fs::read_to_string(f.root.path().join("requests"))?;
        assert!(!requests.contains("/jobs?"));
    }
    Ok(())
}

#[test]
fn pull_request_requires_explicit_merge_evidence() -> Result<()> {
    let f = prepare_event("pull_request", "", Some("pull_request"))?;
    f.cli(&["queue", "work"], None)?;
    let record = receipt(&f)?;
    let ci = &record["ci"];
    assert_eq!(ci["state"], "passed");
    assert_eq!(ci["event"], "pull_request");
    let scope = ci["scope"].as_str().unwrap();
    assert!(scope.contains("merge with the base branch"));
    assert!(scope.contains("workflow hash covers only the file at the tested commit"));
    Ok(())
}

#[test]
fn newer_push_does_not_hide_a_manual_run() -> Result<()> {
    let f = prepare_event("mixed", "", Some("workflow_dispatch"))?;
    f.cli(&["queue", "work"], None)?;
    let record = receipt(&f)?;
    assert_eq!(record["ci"]["state"], "passed");
    assert_eq!(record["ci"]["event"], "workflow_dispatch");
    assert_eq!(record["ci"]["run_id"], 17);
    Ok(())
}

#[test]
fn stale_or_unavailable_ci_never_starts_repairs() -> Result<()> {
    for (mode, state) in [
        ("commit", "outdated"),
        ("repo", "outdated"),
        ("fork", "outdated"),
        ("job-commit", "outdated"),
        ("file", "outdated"),
        ("job", "outdated"),
        ("changed", "outdated"),
        ("rerun", "failed"),
        ("cancelled", "failed"),
        ("unknown", "unavailable"),
        ("offline", "unavailable"),
        ("signed-out", "unavailable"),
        ("time", "unavailable"),
        ("unexpected", "unavailable"),
        ("malformed", "unavailable"),
        ("link", "unavailable"),
        ("wrong-id", "unavailable"),
        ("missing", "unavailable"),
    ] {
        let f = prepare(mode, "")?;
        let result = f.runner()?.args(["queue", "work"]).output()?;
        let record = receipt(&f)?;
        assert_eq!(record["ci"]["state"], state, "{mode}");
        assert_ne!(record["outcome"], "passed");
        if mode == "changed" {
            assert_ne!(record["ci"]["workflow_sha256"], HASH);
            assert!(!f.root.path().join("requests").exists());
        }
        if mode == "rerun" {
            assert_eq!(record["ci"]["attempt"], 2);
            assert_eq!(record["ci"]["selection"], "newest_attempt");
        }
        if mode == "unknown" {
            assert!(String::from_utf8_lossy(&result.stderr).contains("publish"));
        }
        let audit = f.cli(&["run", "audit", "1"], None)?;
        assert_eq!(audit["run"]["status"], "gate_held");
        assert_eq!(audit["attempts"].as_array().unwrap().len(), 1);
        f.assert_no_delivery()?;
    }
    Ok(())
}

#[test]
fn rate_limit_and_waiting_end_at_the_deadline() -> Result<()> {
    for mode in ["rate", "waiting"] {
        let f = prepare(mode, "")?;
        f.runner()?.args(["queue", "work"]).output()?;
        let record = receipt(&f)?;
        assert_eq!(record["ci"]["state"], "unavailable");
        assert_eq!(record["failure_reason"], "timed_out");
        assert!(record["duration_ms"].as_u64().unwrap() >= 3900);
        let requests = fs::read_to_string(f.root.path().join("requests"))?;
        if mode == "rate" {
            assert_eq!(requests.lines().count(), 1);
        } else {
            assert!(requests.matches("/actions/runs?").count() >= 2);
        }
    }
    Ok(())
}

#[test]
fn cancellation_interrupts_backoff() -> Result<()> {
    let f = prepare("passed", "")?;
    fs::write(f.root.path().join("mode"), "rate")?;
    let mut runner = f.runner()?.args(["queue", "work"]).spawn()?;
    let start = Instant::now();
    while !f.root.path().join("requests").exists() {
        ensure!(runner.try_wait()?.is_none() && start.elapsed() < Duration::from_secs(120));
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::sleep(Duration::from_millis(200));
    let cancel = Instant::now();
    f.cli(&["run", "cancel", "1", "--operator", "owner"], None)?;
    runner.wait()?;
    assert!(cancel.elapsed() < Duration::from_secs(10));
    assert_eq!(receipt(&f)?["failure_reason"], "cancelled");
    Ok(())
}

#[test]
fn resume_checks_the_same_job_again() -> Result<()> {
    let f = prepare("passed", "review")?;
    resume::interrupt(&f, "review")?;
    assert_eq!(receipt(&f)?["ci"]["attempt"], 1);
    fs::write(f.root.path().join("mode"), "rerun")?;
    f.cli(
        &["run", "resume", "1", "--confirmed-stopped"],
        Some("mandatory quality gate"),
    )?;
    assert_eq!(receipt(&f)?["ci"]["state"], "failed");
    Ok(())
}

#[test]
fn policy_without_ci_keeps_native_receipts_and_skips_github() -> Result<()> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    install(
        root,
        "gh",
        &format!("#!/bin/sh\ntouch '{}/gh-called'\nexit 1\n", root.display()),
    )?;
    for (name, code) in [("codex", super::CODEX), ("claude", super::CLAUDE)] {
        install(
            root,
            name,
            &code.replace(
                "cat >/dev/null",
                &format!("cat >'{}/{name}.prompt'", root.display()),
            ),
        )?;
    }
    let f = f.review(None)?;
    f.assert_no_delivery()?;
    for name in ["codex", "claude"] {
        let prompt = fs::read_to_string(f.root.path().join(format!("{name}.prompt")))?;
        assert!(!prompt.contains("GitHub Actions"));
        assert!(!prompt.contains("workflow_sha256"));
    }
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert!(audit.get("ci").is_none());
    assert_eq!(audit["attempts"].as_array().unwrap().len(), 2);
    let path = f.root.path().join("state/artifacts/run-1/gate-0.json");
    let record: Value = serde_json::from_slice(&fs::read(path)?)?;
    assert!(record.get("ci").is_none());
    assert_eq!(record["outcome"], "passed");
    assert_eq!(record["command"], json!(["true"]));
    Ok(())
}

#[test]
fn finalizing_a_published_review_rechecks_ci() -> Result<()> {
    let mut f = prepare("passed", "")?;
    let root = f.root.path();
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch("CREATE TRIGGER interrupt BEFORE UPDATE OF status ON runs
        WHEN NEW.status='awaiting_approval' BEGIN SELECT RAISE(ABORT,'stop before final status'); END;")?;
    f.cli(&["queue", "work"], Some("stop before final status"))?;
    db.execute_batch("DROP TRIGGER interrupt;")?;
    f.revision = fs::read_to_string(root.join("sha"))?;
    f.approve(false, Some("lacks a recorded review"))?;
    fs::write(root.join("mode"), "rerun")?;
    f.cli(&["run", "resume", "1"], Some("mandatory quality gate"))?;
    assert_eq!(
        f.cli(&["run", "audit", "1"], None)?["run"]["status"],
        "gate_held"
    );
    f.approve(false, Some("lacks a recorded review"))?;
    let out = f.runner()?.args(["console", "show", "1"]).output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Gate  Build  failed"));
    Ok(())
}

#[test]
fn rejects_unsafe_or_incomplete_ci_policies() {
    use metaphor_factory::workflow::Policy;
    let mut policy = json!({
        "version":1,"write_paths":["src"],"timeout_seconds":30,"attempts":1,
        "gates":[{"name":"Build","operation":{
            "kind":"ci","provider":"github","repository":"example/fixture",
            "workflow":".github/workflows/build.yml","job":"Linux",
            "required_conclusion":"success","workflow_sha256":HASH
        }}]
    });
    let valid = |value: &Value| Policy::decode(value.to_string().as_bytes()).is_ok();
    assert!(valid(&policy));
    for (key, value) in [
        ("provider", "unknown"),
        ("event", "unknown"),
        ("event", "schedule"),
        ("event", "pull_request_target"),
        ("repository", "example/fixture?target=other"),
        ("workflow", ".github/workflows/../other.yml"),
        ("job", ""),
        ("required_conclusion", "cancelled"),
        ("workflow_sha256", "1234"),
        ("token", "unused"),
    ] {
        let mut bad = policy.clone();
        bad["gates"][0]["operation"][key] = json!(value);
        assert!(!valid(&bad), "{key}");
    }
    policy["gates"][0]["environment_variables"] = json!(["GH_TOKEN"]);
    assert!(!valid(&policy));
}

#[test]
fn resume_rechecks_a_required_ci_baseline() -> Result<()> {
    let f = prepare("baseline", "review")?;
    resume::interrupt(&f, "review")?;
    let root = f.root.path();
    fs::write(root.join("mode"), "rerun")?;
    f.cli(
        &["run", "resume", "1", "--confirmed-stopped"],
        Some("mandatory quality gate"),
    )?;
    assert_eq!(fs::read_to_string(root.join("sha"))?, f.base);
    Ok(())
}
