use super::{Clock, Config, Store, Value, controls, json, label, local, time};
fn option(title: &str, sentence: &str, args: Option<&str>, reason: Option<&str>) -> Value {
    json!({"label":title,"sentence":sentence,"command":args.map(local),"recommended":reason.is_some(),"reason":reason})
}

fn decision(row: &Value, config: &Config, clock: &Clock) -> Value {
    let mut options = Vec::new();
    let mut item = json!({"kind":row["kind"],"source":{"code":"production","label":"Production"},"workspace":null,
    "project":null,"who":{"role":"owner","name":null},"deadline":null,"waiting_since":time(clock,&row["at"]),"options_note":null});
    if let Some(id) = row["incident"].as_i64() {
        let target = label(&row["name"]).unwrap_or_default();
        item["title"] = json!(format!("Incident {id} on {target}"));
        item["question"] = json!(format!("Approve the proposed recovery for {target}?"));
        item["blocks"] = json!("The watcher cannot take this step without approval.");
        options.push(option(
            "Read the proposal first",
            "Inspect the plan and recorded evidence.",
            Some(&format!("recovery show {id}")),
            Some("Check the proposed step before you approve it."),
        ));
        if let Some(digest) = row["digest"].as_str() {
            let sentence = if row["production"] == true {
                "The owner must confirm with Touch ID at the terminal. The watcher then runs this one step."
            } else {
                "The owner confirms at the terminal. The watcher then runs this one step."
            };
            options.push(option(
                "Approve the recovery",
                sentence,
                Some(&format!(
                    r#"recovery approve {id} --plan {digest} --operator "$OPERATOR""#
                )),
                None,
            ));
        } else {
            item["options_note"] = json!(if row["offline"] == true {
                "Approval is unavailable because the watcher is not running."
            } else {
                "Approval is unavailable. Check that the watcher is ready and that the plan, target and approval settings still match."
            });
        }
        if let Some(settings) = row["name"]
            .as_str()
            .and_then(|key| config.watch.as_ref()?.hotfix(key))
        {
            item["workspace"] = json!(super::name(&settings.workspace));
            item["project"] = json!(super::name(&settings.project));
        }
        if row["fix"] == true
            && row["name"]
                .as_str()
                .and_then(|key| config.deployments.get(key))
                .is_some_and(|t| config.releases.contains_key(t.repository()))
        {
            options.push(option(
                "Start a fix instead",
                "Queue a fix. This grants no permission to deploy.",
                Some(&format!("hotfix start {id}")),
                None,
            ));
        }
    } else {
        item["title"] = json!("The watcher stopped");
        item["question"] = json!("Start the watcher again?");
        item["blocks"] =
            json!("Service health and recovery are not measured while the watcher is stopped.");
        if row["busy"] == true {
            item["options_note"] =
                json!("The watcher still holds its lock. Check the process before restarting.");
        } else if config.watch.is_some() && config.notifications.is_some() {
            options.push(option(
                "Start the watcher",
                "Run the watcher in the foreground.",
                Some("watch run"),
                Some("Resume service measurements."),
            ));
        } else {
            item["options_note"] =
                json!("Configure the watcher and notifications before restarting.");
        }
    }
    options.push(option("Leave it", "Take no action now.", None, None));
    item["options"] = json!(options);
    item
}

pub(in crate::console::data) fn waiting(
    config: &Config,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Vec<(bool, Value)>> {
    let Some(db) = store else {
        return Ok(Vec::new());
    };
    Ok(db
        .service_decisions(&controls(config))?
        .iter()
        .map(|row| (row["production"] == true, decision(row, config, clock)))
        .collect())
}
