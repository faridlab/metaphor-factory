use super::{Limits, Measures, Range, Registry, Scope, Value, json, limits, money};

#[derive(Default)]
struct Report {
    warnings: Vec<Value>,
    skipped: Vec<Value>,
}

struct Threshold<'a> {
    scope: Scope,
    metric: &'static str,
    provider: Option<&'a str>,
}

impl Report {
    fn skip(&mut self, key: &Threshold<'_>, limit: Value, reason: &str) {
        let mut item = json!({"scope":key.scope,"metric":key.metric,
            "provider":key.provider,"reason":reason});
        item["limit"] = limit;
        self.skipped.push(item);
    }

    fn check<T: Copy + PartialOrd + serde::Serialize>(
        &mut self,
        key: &Threshold<'_>,
        limit: T,
        remaining: Option<T>,
        estimate: Option<Range<T>>,
        partial: bool,
        display: impl Fn(T) -> T,
    ) {
        let Some(range) = estimate else {
            self.skip(key, json!(display(limit)), "The estimate is unknown.");
            return;
        };
        let ceiling = remaining.unwrap_or(limit);
        if range.high <= ceiling {
            if partial {
                self.skip(
                    key,
                    json!(display(limit)),
                    "The known part fits, but the rest is unknown.",
                );
            }
            return;
        }
        let over = range.low > ceiling;
        let subject = if partial && key.metric == "cost_usd" {
            "The known part of the cost alone"
        } else {
            match key.metric {
                "wall_seconds" => "Estimated provider time",
                "tokens" => "Estimated token use",
                _ => "Estimated cost",
            }
        };
        let verb = if over { "exceeds" } else { "may exceed" };
        let object = if remaining.is_some() {
            "what is left today"
        } else {
            "the run limit"
        };
        self.warnings.push(json!({"scope":key.scope,"metric":key.metric,"limit":display(limit),
            "left":remaining.map(&display),"low":display(range.low),"high":display(range.high),
            "level":if over{"above"}else{"may_exceed"},"text":format!("{subject} {verb} {object}.")}));
    }

    fn add(
        &mut self,
        limits: &Limits,
        provider: Option<&str>,
        measures: &Measures,
        day: Option<(&limits::Total, i64)>,
    ) {
        for (&scope, cap) in limits {
            let key = |metric| Threshold {
                scope,
                metric,
                provider,
            };
            let unsupported = if provider.is_some() {
                Some("This limit applies to one provider.")
            } else if matches!(scope, Scope::Project | Scope::Issue) {
                Some("This scope can include other runs.")
            } else {
                None
            };
            for (name, value) in [("attempts", cap.attempts), ("sessions", cap.sessions)] {
                if let Some(n) = value {
                    self.skip(
                        &key(name),
                        json!(n),
                        unsupported.unwrap_or("This measure is not estimated."),
                    );
                }
            }
            let today = day.filter(|_| scope == Scope::Day).map(|(d, _)| d);
            if let Some(max) = cap.cost_usd {
                if let Some(reason) = unsupported {
                    self.skip(&key("cost_usd"), json!(money(max)), reason);
                } else {
                    self.check(
                        &key("cost_usd"),
                        max,
                        today.map(|d| (max - d.cost).max(0.0)),
                        measures.cost,
                        !measures.complete || today.is_some_and(|d| d.missing_cost),
                        money,
                    );
                }
            }
            if let Some(max) = cap.tokens {
                if let Some(reason) = unsupported {
                    self.skip(&key("tokens"), json!(max), reason);
                } else {
                    self.check(
                        &key("tokens"),
                        max,
                        today.map(|d| max.saturating_sub(d.tokens)),
                        measures.tokens,
                        today.is_some_and(|d| d.missing_tokens),
                        std::convert::identity,
                    );
                }
            }
            if let Some(max) = cap.wall_seconds {
                if let Some(reason) = unsupported {
                    self.skip(&key("wall_seconds"), json!(max), reason);
                } else {
                    self.check(
                        &key("wall_seconds"),
                        max,
                        day.filter(|_| scope == Scope::Day)
                            .map(|(d, now)| max.saturating_sub(d.wall_seconds(now))),
                        measures.seconds,
                        false,
                        std::convert::identity,
                    );
                }
            }
        }
    }
}

pub(super) fn compare(
    measures: &Measures,
    limits: &Limits,
    registry: &Registry,
    day: Option<(&limits::Total, i64)>,
) -> (Vec<Value>, Vec<Value>) {
    let mut report = Report::default();
    report.add(limits, None, measures, day);
    for entry in registry.entries() {
        report.add(&entry.limits, Some(&entry.id), measures, day);
    }
    (report.warnings, report.skipped)
}
