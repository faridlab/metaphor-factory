use std::fs;

use anyhow::{Result, ensure};
use metaphor_factory::store::Store;
use rusqlite::Connection;
use serde_json::json;

use super::Server;

// One run for each part of the page.
const SEED: &str = "
INSERT INTO runs(id,tracker,issue,status) VALUES
    (1,'demo',11,'implementing'), (2,'demo',12,'checking'), (3,'demo',13,'registered'),
    (4,'demo',14,'registered'), (5,'demo',15,'gate_held'), (6,'demo',16,'awaiting_approval'),
    (7,'demo',17,'cancelled');
INSERT INTO attempts(id,run_id,status,role,started_at,finished_at) VALUES
    (1,1,'running','implement',datetime('now','-150 minutes'),NULL),
    (2,2,'completed','implement',datetime('now','-1 hour'),datetime('now','-1 hour')),
    (3,6,'completed','review',datetime('now','-1 hour'),datetime('now','-40 minutes'));
INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings)
    VALUES(6,3,'r','e','p','w',0);
INSERT INTO attempt_models(attempt_id,provider,tool_version,requested_model,effort,prompt_version)
    VALUES(1,'sample-provider','1','model','low','1');
INSERT INTO attempt_events(id,attempt_id,name,observed_at)
    VALUES(1,2,'gate_started',datetime('now','-5 minutes'));
INSERT INTO event_details(event_id,summary) VALUES(1,'unit');
INSERT INTO queue_entries(run_id,issue_id,request,hold_reason) VALUES
    (3,'c','{}',NULL), (4,'d','{}','overlap');
INSERT INTO run_stops(run_id,code,reason) VALUES(5,'gate','A mandatory quality gate did not pass.');
";

#[test]
fn factory_now_groups_open_runs_and_needs_the_session() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    let db = Connection::open(&path)?;
    db.execute_batch(SEED)?;
    db.execute(
        "INSERT INTO overlap_estimates VALUES(4,?1)",
        [
            json!({"run_id":4,"estimate":"same_area","held":true,"partial":false,
            "comparisons":[{"estimate":"same_area","other_run":1,"files":["src/private.rs"],
                "order":"Integrate the other change first, then run this task."}]})
            .to_string(),
        ],
    )?;
    let config = dir.path().join("factory.json");
    fs::write(
        &config,
        json!({"version":1,"state_dir":"state","overlap":{"mode":"hold"}}).to_string(),
    )?;
    let server = Server::configured(&config, &[])?;
    let refused = server.request("GET", "/now", "")?;
    ensure!(refused.starts_with("HTTP/1.1 403 "));
    assert!(!refused.contains("Moving now"));

    let page = server.request("GET", "/now", &server.cookie()?)?;
    ensure!(page.starts_with("HTTP/1.1 200 "));
    assert!(page.contains("Moving now: 2 · Waiting on you: 1 · Queued: 1 · Held: 2"));
    let mut rest = page.split_once("<h1>Factory now</h1>").unwrap().1;
    for text in [
        "Moving now</h2>",
        "Running checks",
        "Current check: unit",
        "Time in this step: 5 min",
        "run cancel 2",
        "Building",
        "Builder · sample-provider",
        "Time in this step: 2 h 30 min",
        "Waiting on you</h2>",
        "/runs/6\"",
        "Your approval of the result",
        "40 min",
        "Queued</h2>",
        "/runs/3\"",
        "No worker is running.",
        "Held</h2>",
        "/runs/5\"",
        "A mandatory quality gate did not pass.",
        "/runs/4\"",
        "It would change the same area as other open work.",
        "Shared work</h2>",
        "change the same area.",
        "Run 4 is held for this.",
    ] {
        rest = rest
            .split_once(text)
            .ok_or_else(|| anyhow::anyhow!("missing {text}"))?
            .1;
    }
    for hidden in ["/runs/7\"", "src/private.rs", "<form", "<button", "<script"] {
        assert!(!page.contains(hidden), "{hidden}");
    }
    Ok(())
}
