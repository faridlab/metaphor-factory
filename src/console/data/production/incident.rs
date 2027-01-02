use super::{Clock, List, Path, Value, Words, command, json, label, name, time};
use serde::Deserialize;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Proposed,
    Approved,
    Running,
    Confirming,
    Recovered,
    Stopped,
}
fn state(value: State) -> Words {
    match value {
        State::Proposed => Words::new("proposed", "Waiting for the owner to approve the step."),
        State::Approved => Words::new("approved", "The step is approved."),
        State::Running => Words::new("running", "The watcher started the step."),
        State::Confirming => Words::new("confirming", "Waiting for healthy readings."),
        State::Recovered => Words::new("recovered", "The watcher confirmed recovery."),
        State::Stopped => Words::new("stopped", "Automatic recovery stopped."),
    }
}
fn step(row: &Value, clock: &Clock) -> Option<Value> {
    let mut status = state(serde_json::from_value(row["state"].clone()).ok()?);
    let plan = &row["plan"];
    let (code, sentence) = match plan["step"].as_str() {
        Some("rollback") => ("rollback", "Return to the previous version."),
        Some("restart") => ("restart", "Restart the service."),
        _ => ("unknown", "No recovery action can be identified."),
    };
    if row["damaged"] == true {
        status.sentence = "The recovery plan cannot be read.";
    }
    Some(json!({"code":code,"state":status,"sentence":sentence,
 "reason":{"code":row["reason"],"sentence":row["message"]},"from":label(&plan["from"]),"to":label(&plan["to"]),
 "database":(code=="rollback").then_some(Words::new("unchanged","The migration files were unchanged.")),
 "goes_with_it":null,"prepared_at":time(clock,&row["prepared"]),"authority":row["authority"],
 "approved_by":(row["authority"]=="approval").then(||json!({"role":"owner","name":null})),
 "approved_at":time(clock,&row["approved"]),"started_at":time(clock,&row["started"]),"finished_at":time(clock,&row["finished"]),"by_hand":null}))
}

fn stage(value: &Value) -> Words {
    match value.as_str() {
        Some("queued") => Words::new("queued", "The fix is queued."),
        Some("working") => Words::new("working", "Work on the fix started."),
        Some("approval") => Words::new("approval", "The change needs approval."),
        Some("delivery") => Words::new("delivery", "The change awaits delivery."),
        Some("release") => Words::new("release", "The release needs a check."),
        Some("production-approval") => {
            Words::new("production-approval", "Production needs owner approval.")
        }
        Some("deploying") => Words::new("deploying", "The deployment needs a start or a check."),
        Some("measuring") => Words::new("measuring", "The watcher is checking the result."),
        Some("restored") => Words::new("restored", "The service answers again."),
        Some("ineffective") => Words::new("ineffective", "The fix did not restore service."),
        Some("done") => Words::new("done", "The fix is complete."),
        Some("cancelled") => Words::new("cancelled", "The owner cancelled the fix."),
        Some("needs-owner") => Words::new("needs-owner", "The fix needs the owner."),
        _ => Words::new("unknown", "The fix stage cannot be read."),
    }
}
fn fix(row: &Value, clock: &Clock) -> Option<Value> {
    let events = row["events"].as_array()?;
    let steps = events
        .iter()
        .map(|event| {
            let words = stage(&event["stage"]);
            let owner = words.code == "cancelled" || event["method"].is_string();
            json!({"sentence":words.sentence,"by":owner.then(||json!({"role":"owner","name":null})),
        "at":time(clock,&event["at"]),"method":event["method"]})
        })
        .collect();
    Some(
        json!({"run_id":row["run"],"tracker":label(&row["tracker"]),"issue":row["issue"],
 "stage":stage(&row["events"][0]["stage"]),"steps":List::bounded(steps)}),
    )
}
fn cause(work: &Value) -> Option<Value> {
    let estimate = &work["explanation"];
    let sentence = super::detail(&estimate["likely_cause"])?;
    let unknowns: Vec<_> = estimate["unknowns"]
        .as_array()
        .into_iter()
        .flatten()
        .take(100)
        .filter_map(super::detail)
        .collect();
    Some(
        json!({"code":"estimate","sentence":sentence,"written_by":"model","confidence":label(&estimate["confidence"]),"unknowns":unknowns}),
    )
}
fn causes(saved: &Value, clock: &Clock) -> Value {
    let mut result = saved.clone();
    result["acting_on"] = json!(super::detail(&saved["acting_on"]));
    for item in result["items"].as_array_mut().into_iter().flatten() {
        item["key"] = json!(super::detail(&item["key"]));
        item["sentence"] = json!(super::detail(&item["sentence"]));
        for side in ["for", "against", "unknown"] {
            for entry in item[side].as_array_mut().into_iter().flatten() {
                entry["sentence"] = json!(super::detail(&entry["sentence"]));
                entry["at"] = json!(time(clock, &entry["at"]));
            }
        }
    }
    result
}

fn notices(rows: &Value, clock: &Clock) -> List<Value> {
    let items = rows
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let status = match row["state"].as_str() {
                Some("sent") => Words::new("sent", "Sent."),
                Some("reminded") => Words::new("reminded", "A reminder was sent."),
                Some("retry") => Words::new("retry", "Waiting for another delivery attempt."),
                Some("waiting") => Words::new("waiting", "Waiting for delivery."),
                Some("dropped") => Words::new("dropped", "Delivery stopped."),
                Some("failed") => Words::new("failed", "Delivery failed."),
                _ => Words::new("unknown", "Delivery is not confirmed."),
            };
            json!({
                "kind":row["kind"], "sentence":row["sentence"], "state":status,
                "attempts":row["attempts"], "created_at":time(clock,&row["created"]),
                "sent_at":time(clock,&row["sent"])
            })
        })
        .collect();
    List::bounded(items)
}

fn followups(path: &Path, item: &Value, hotfix: &Value) -> List<Value> {
    let mut items = Vec::new();
    let work = &item["work"];
    let incident = item["id"].as_i64();
    for (title, ticket, run) in [
        (
            "Incident ticket",
            super::detail(&work["ticket"]),
            hotfix["run"].as_i64(),
        ),
        ("Incident estimate", None, work["run"].as_i64()),
        ("Hotfix follow-up", super::detail(&hotfix["followup"]), None),
    ] {
        if ticket.is_some() || run.is_some() {
            let command = run
                .map(|n| command(path, &format!("console show {n}")))
                .or_else(|| incident.map(|id| command(path, &format!("watch show {id}"))));
            items.push(json!({"label":title,"state":null,"ticket":ticket,"url":null,"run_id":run,"command":command}));
        }
    }
    List::bounded(items)
}

pub(super) fn view(path: &Path, item: &Value, data: &Value, clock: &Clock) -> Value {
    let details = &item["details"];
    let work = &item["work"];
    let key = item["id"].to_string();
    let closed = !item["closed"].is_null();
    let mut status = if closed {
        Words::new("closed", "This incident is closed.")
    } else if details["recovered_at"].is_number() {
        Words::new(
            "settling",
            "The service answers again. The watcher is checking for a return.",
        )
    } else {
        Words::new("open", "The incident remains open.")
    };
    if !details.is_object() || !work.is_object() {
        status.sentence = "The saved incident cannot be read.";
    }
    let signals = details["signals"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, signal)| {
            let sentence = if key == "error_rate" {
                "The error rate exceeded its limit."
            } else if key.starts_with("alert:") {
                "The service reported an alert."
            } else {
                "The service check failed."
            };
            json!({"name":name(key),"sentence":sentence,"first_at":time(clock,&signal["first"]),
        "last_at":time(clock,&signal["last"]),"readings":signal["count"].as_u64()})
        })
        .collect();
    let hotfix = &data["fixes"][&key];
    json!({"id":item["id"],"target":label(&item["target"]),"production":item["production"],"state":status,
 "started_at":time(clock,&details["started_at"]),"opened_at":time(clock,&details["opened_at"]),
 "answers_again_at":time(clock,&details["recovered_at"]),"watching_until":null,"closed_at":time(clock,&item["closed"]),
 "close_reason":item["reason"].as_str().map(|_|"Monitoring ended for this incident."),"returns":details["returns"].as_u64(),
 "signals":List::bounded(signals),"cause":cause(work),"causes":causes(&item["causes"],clock),"step":step(&data["steps"][&key],clock),"fix":fix(hotfix,clock),
 "still_wrong":null,"notices":notices(&data["notices"][&key],clock),"followups":followups(path,item,hotfix)})
}
