use super::{Agent, Config, List, Store, Value, Words, json, name};
use metaphor_factory::spend;
fn label(value: &Value) -> Option<String> {
    value.as_str().map(name)
}
fn sum(row: &Value) -> Value {
    let missing = row["without_cost"].as_u64().unwrap_or_default();
    let calls = row["attempts"].as_u64().unwrap_or_default();
    json!({"cost":{"usd":row["cost_usd"],"calls_with_cost":calls-missing,"calls_without_cost":missing},
        "running":row["running"],"tokens":row["tokens"],"calls_without_tokens":row["without_tokens"]})
}

fn period(report: &Value) -> Value {
    let mut result = report["period"].clone();
    result.as_object_mut().unwrap().remove("timezone");
    result["total"] = sum(&report["total"]);
    result["account_checks"] = sum(&report["limit_checks"]);
    for key in ["by_role", "by_model", "by_project", "by_feature"] {
        let rows = report[key].as_array().unwrap();
        let mut items = Vec::new();
        for row in rows.iter().take(100) {
            let mut item = sum(row);
            match key {
                "by_role" => {
                    item["role"] = json!(Agent::label(row["role"].as_str()));
                    item["agent"] = json!(label(&row["agent"]));
                }
                "by_model" => {
                    item["provider"] = json!(label(&row["provider"]));
                    item["model"] = json!(label(&row["model"]));
                    item["model_source"] = row["model_source"].clone();
                }
                "by_project" => {
                    item["workspace"] = json!(label(&row["workspace"]));
                    item["project"] = json!(label(&row["project"]));
                }
                _ => {
                    item["tracker"] = json!(label(&row["tracker"]));
                    item["issue"] = row["issue"].clone();
                    item["runs"] = row["runs"].clone();
                    item["title"] = Value::Null;
                }
            }
            items.push(item);
        }
        let field = if key == "by_feature" { "by_issue" } else { key };
        result[field] = json!(List {
            items,
            total: rows.len()
        });
    }
    result
}

pub(super) fn read(config: &Config, store: Option<&Store>) -> anyhow::Result<Value> {
    let report = spend::console(store, &config.provider_limits, &config.providers)?;
    let day = &report["budget"];
    let mut rows = Vec::new();
    let damaged = report["unreadable"].as_array().unwrap();
    for source in std::iter::once(day).chain(day["providers"].as_array().into_iter().flatten()) {
        let valid = !damaged.contains(&source["provider"]);
        for metric in ["cost_usd", "attempts", "tokens", "sessions", "wall_seconds"] {
            let item = &source[metric];
            if !item.is_null() {
                rows.push(
                    json!({"scope":"day","provider":label(&source["provider"]),"metric":metric,
                    "limit":item["limit"],"used":valid.then_some(&item["used"]),"complete":valid && item["complete"]==true,
                    "reached":valid.then_some(&item["reached"]),"run":null}),
                );
            }
        }
    }
    let when = if rows.is_empty() {
        None
    } else if damaged.is_empty() {
        Some(Words::new(
            "gate_held",
            "Factory refuses the next call. Running calls can finish. Check the limit before you release the run.",
        ))
    } else {
        Some(Words::new(
            "unreadable",
            "A reservation cannot be read. Daily limits with unknown usage need a check.",
        ))
    };
    for item in report["live"].as_array().into_iter().flatten() {
        let mut row = item.clone();
        row["provider"] = json!(label(&item["provider"]));
        if !row["run"].is_null() {
            row["run"]["tracker"] = json!(label(&item["run"]["tracker"]));
        }
        rows.push(row);
    }
    Ok(
        json!({"periods":{"today":period(&report["today"]),"month":period(&report["month"])},
        "limits":List::bounded(rows),"when_reached":when}),
    )
}
