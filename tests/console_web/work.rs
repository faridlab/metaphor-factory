use std::fmt::Write as _;

use super::*;

fn column<'a>(page: &'a str, stage: &str) -> &'a str {
    let (_, rest) = page
        .split_once(&format!("<section><h2>{stage} · "))
        .unwrap_or_else(|| panic!("no column {stage}"));
    rest.split_once("</section>").unwrap().0
}

fn card(column: &str, run: i64) -> &str {
    let (_, rest) = column
        .split_once(&format!("/runs/{run}\">"))
        .unwrap_or_else(|| panic!("no card for run {run} in {column}"));
    rest.split_once("</article>").unwrap().0
}

fn seed_board(path: &Path) -> Result<()> {
    drop(Store::open_for_write(path)?);
    let db = Connection::open(path)?;
    let mut sql = String::new();
    for id in 1..=12 {
        write!(
            sql,
            "INSERT INTO runs VALUES({id},'demo',{id},'registered');"
        )?;
    }
    for (id, project) in [(2, "api"), (3, "api"), (4, "shop"), (9, "shop")] {
        write!(
            sql,
            "INSERT INTO run_controls(run_id,workspace,project) VALUES({id},'acme','{project}');"
        )?;
    }
    for (id, status) in [
        (3, "implementing"),
        (4, "checking"),
        (5, "reviewing"),
        (6, "awaiting_approval"),
        (7, "gate_held"),
        (8, "failed"),
        (9, "awaiting_approval"),
        (10, "cancelled"),
        (11, "failed"),
    ] {
        write!(sql, "UPDATE runs SET status='{status}' WHERE id={id};")?;
    }
    sql.push_str(
        "UPDATE run_retention SET changed_at=unixepoch()-7260 WHERE run_id=3;
         INSERT INTO queue_entries(run_id,issue_id,request,hold_reason) VALUES(2,'two',
             '{\"spec\":{\"target\":{\"workspace\":\"acme\",\"project\":\"api\"}}}','overlap');
         INSERT INTO run_stops(run_id,code,reason) VALUES(7,'gate','private gate text');
         INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(1,8,'failed','review',CURRENT_TIMESTAMP);
         INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(2,9,'completed','review',CURRENT_TIMESTAMP);
         INSERT INTO approvals(run_id,attempt_id,revision,policy,operator,recorded_at)
             VALUES(9,2,'r','p','owner',datetime('now','-3 days'));
         INSERT INTO run_coordination(run_id,predecessor) VALUES(12,11);",
    );
    db.execute_batch(&sql)?;
    Ok(())
}

#[test]
fn work_places_runs_by_stage_and_filters_by_project() -> Result<()> {
    let dir = tempfile::tempdir()?;
    seed_board(&dir.path().join("state/factory.sqlite3"))?;
    let server = Server::start(dir.path())?;
    assert!(
        server
            .request("GET", "/work", "")?
            .starts_with("HTTP/1.1 403 ")
    );
    let cookie = server.cookie()?;
    let page = server.request("GET", "/work", &cookie)?;
    assert!(page.starts_with("HTTP/1.1 200 "));
    for (stage, runs) in [
        ("Waiting to start", &[1, 2, 12][..]),
        ("In progress", &[3]),
        ("Checks", &[4, 7]),
        ("Review", &[5, 8]),
        ("Your approval", &[6]),
        ("Done", &[9]),
    ] {
        let column = column(&page, stage);
        assert!(
            column.starts_with(&format!("{}</h2>", runs.len())),
            "{stage}"
        );
        for run in runs {
            card(column, *run);
        }
    }
    let held = card(column(&page, "Waiting to start"), 2);
    assert!(held.contains("<b>Held</b> It would change the same files as other work."));
    assert!(held.contains("In this stage: not known") && held.contains("acme / api"));
    assert!(card(column(&page, "In progress"), 3).contains("In this stage: 2 hours"));
    let gate = card(column(&page, "Checks"), 7);
    assert!(gate.contains("<b>Held</b> A required check did not pass."));
    assert!(card(column(&page, "Review"), 8).contains("<b>Held</b>"));
    assert!(card(column(&page, "Done"), 9).contains("In this stage: 3 days"));
    assert!(page.contains("9 open, 1 done. 3 held."));
    assert!(page.contains("Cancelled or replaced runs not shown: 2."));
    assert!(!page.contains("private gate text") && !page.contains("<form"));

    let (_, rest) = page.split_once("aria-label=\"Project\">").unwrap();
    let (links, _) = rest.split_once("</nav>").unwrap();
    let (before, _) = links.split_once("\">acme / api</a>").unwrap();
    let (_, href) = before.rsplit_once("href=\"").unwrap();
    let path = href.strip_prefix(&server.scope).unwrap();
    let filtered = server.request("GET", path, &cookie)?;
    assert!(filtered.contains("aria-current=\"true\">acme / api</a>"));
    assert!(filtered.contains("2 open, 0 done. 1 held."));
    card(column(&filtered, "Waiting to start"), 2);
    card(column(&filtered, "In progress"), 3);
    assert!(!filtered.contains("/runs/4\"") && !filtered.contains("/runs/1\""));
    Ok(())
}
