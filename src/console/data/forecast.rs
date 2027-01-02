use super::{Config, Run, Serialize, Store};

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
    runs_compared: usize,
}

#[derive(Serialize)]
struct CostRange {
    low_usd: f64,
    high_usd: f64,
    runs_compared: usize,
}

pub(super) fn forecast(_store: &Store, _config: &Config, _run: &Run) -> Forecast {
    Forecast {
        estimate: None,
        active_seconds: None,
        remaining: None,
        cost_estimate: None,
    }
}
