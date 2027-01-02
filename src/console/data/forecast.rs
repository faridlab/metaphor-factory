use super::{Run, Serialize};
use metaphor_factory::estimate::rest::Remaining;
use serde_json::Value;

#[derive(Serialize)]
pub(super) struct Forecast {
    estimate: Option<TimeRange>,
    active_seconds: Option<u64>,
    remaining: Option<TimeRange>,
    cost_estimate: Option<CostRange>,
}

#[derive(Serialize)]
struct TimeRange {
    low_seconds: u64,
    high_seconds: u64,
    runs_compared: u64,
}

#[derive(Serialize)]
struct CostRange {
    low_usd: f64,
    high_usd: f64,
    runs_compared: u64,
}

fn time(value: &Value) -> Option<TimeRange> {
    Some(TimeRange {
        low_seconds: value["low"].as_u64()?,
        high_seconds: value["high"].as_u64()?,
        runs_compared: value["runs"].as_u64()?,
    })
}

fn price(value: &Value) -> Option<CostRange> {
    if value["complete"] != true {
        return None;
    }
    Some(CostRange {
        low_usd: value["low"].as_f64()?,
        high_usd: value["high"].as_f64()?,
        runs_compared: value["runs"].as_u64()?,
    })
}

pub(super) fn forecast(history: &Remaining, run: &Run) -> Forecast {
    let result = history.forecast(run);
    Forecast {
        estimate: time(&result["estimate"]),
        active_seconds: result["active_seconds"].as_u64(),
        remaining: time(&result["remaining"]["seconds"]),
        cost_estimate: price(&result["cost_estimate"]),
    }
}
