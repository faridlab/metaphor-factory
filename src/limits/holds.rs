//! Interpret only holds written by admission. Never echo arbitrary hold text.
use super::{Reached, RunId, Scope, Store, clock, totals};
use crate::registry::Registry;
use rusqlite::OptionalExtension;

impl Reached {
    fn parse(text: &str) -> Option<Self> {
        let (key, values) = text
            .strip_prefix("provider limit reached for ")?
            .split_once(" (used ")?;
        let (scope, metric) = key.split_once(' ')?;
        let scope = [Scope::Run, Scope::Issue, Scope::Project, Scope::Day]
            .into_iter()
            .find(|s| s.to_string() == scope)?;
        let metric = ["sessions", "attempts", "wall_seconds", "tokens", "cost_usd"]
            .into_iter()
            .find(|&m| m == metric)?;
        let (numbers, warning) = values.split_once(')')?;
        let (used, limit) = numbers.split_once(", limit ")?;
        let valid = |v: &str| {
            if metric == "cost_usd" {
                v.parse::<f64>()
                    .is_ok_and(|n| n.is_finite() && n >= 0.0 && n.to_string() == v)
            } else {
                v.parse::<u128>().is_ok_and(|n| n.to_string() == v)
            }
        };
        if !valid(used) || !valid(limit) {
            return None;
        }
        let mut rest = warning;
        while !rest.is_empty() {
            let (part, tail) = rest
                .strip_prefix(". ")?
                .split_once(" total incomplete, exact usage cannot be measured")?;
            let (name, unit) = part.split_once(' ')?;
            if !matches!(name, "run" | "issue" | "project" | "day")
                || !matches!(unit, "tokens" | "cost_usd")
            {
                return None;
            }
            rest = tail;
        }
        Some(Self {
            scope,
            metric,
            used: used.into(),
            limit: limit.into(),
            warning: warning.into(),
        })
    }

    fn doubled(&self) -> Option<String> {
        if self.metric != "cost_usd" {
            return Some(self.limit.parse::<u128>().ok()?.checked_mul(2)?.to_string());
        }
        let double = self.limit.parse::<f64>().ok()? * 2.0;
        if !double.is_finite() {
            return None;
        }
        let rounded = format!("{double:.2}");
        if rounded.parse::<f64>().ok()? < double {
            Some(format!("{:.2}", double + 0.01))
        } else {
            Some(rounded)
        }
    }
}

impl Store {
    /// Suggest a higher value only for a matching effective global threshold.
    #[must_use]
    pub fn higher_limit(&self, id: RunId, reason: &str) -> Option<(Reached, String)> {
        let reached = Reached::parse(reason)?;
        let value = reached.doubled()?;
        if value.len() > 64 {
            return None;
        }
        let (_, previous) = self
            .check_raise(id, reached.scope, reached.metric, &value)
            .ok()?;
        (previous == reached.limit).then_some((reached, value))
    }

    /// Explain incomplete price coverage using the same scope and calls as admission.
    ///
    /// # Errors
    /// Returns an error when usage or limits cannot be read.
    pub fn limit_coverage(
        &self,
        id: RunId,
        registry: &Registry,
    ) -> rusqlite::Result<Option<String>> {
        if crate::store::schema_version(&self.connection)? < crate::store::LIMITS_VERSION {
            return Ok(None);
        }
        let reason: Option<String> = self
            .connection
            .query_row(
                "SELECT reason FROM limit_holds WHERE run_id=?1 AND released=0",
                [id.get()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(hold) = reason
            .as_deref()
            .and_then(Reached::parse)
            .filter(|h| h.metric == "cost_usd")
        else {
            return Ok(None);
        };
        let global = self.effective_limits(id)?;
        let matches = |limits: &super::Limits| {
            limits
                .get(&hold.scope)
                .and_then(|b| b.cost_usd)
                .is_some_and(|v| v.to_string() == hold.limit)
        };
        let mut sources = registry.entries().iter().filter(|p| matches(&p.limits));
        let local = if matches(&global) {
            None
        } else {
            let entry = sources.next();
            if sources.next().is_some() {
                return Ok(None);
            }
            entry
        };
        let db = &self.connection;
        let project: Option<String> = db
            .query_row(
                "SELECT project FROM attempt_usage u JOIN attempts a ON a.id=u.attempt_id
             WHERE a.run_id=?1 ORDER BY a.id DESC LIMIT 1",
                [id.get()],
                |row| row.get(0),
            )
            .optional()?;
        if hold.scope == Scope::Project && project.is_none() {
            return Ok(None);
        }
        let scope = [(hold.scope, super::Budget::default())]
            .into_iter()
            .collect();
        let history = totals(
            db,
            id,
            project.as_deref().unwrap_or_default(),
            clock(db)?,
            &scope,
            local.map(|p| p.id.as_str()),
        )?;
        let total = &history[&hold.scope];
        if !total.missing_cost {
            return Ok(None);
        }
        let mut bounds = Vec::new();
        for (scope, cap) in global
            .iter()
            .chain(local.into_iter().flat_map(|p| &p.limits))
        {
            if let Some(n) = cap.attempts {
                bounds.push(format!("{scope} attempts ({n})"));
            }
            if let Some(n) = cap.wall_seconds {
                bounds.push(format!("{scope} wall time ({n} seconds)"));
            }
        }
        let bound = if bounds.is_empty() {
            "No attempt or wall time limit bounds this work.".into()
        } else {
            format!("Other limits still apply to {}.", bounds.join(" and "))
        };
        Ok(Some(format!(
            "The known cost is ${:.2}. {} of {} calls reported no cost. {bound}",
            total.cost,
            total.calls - total.priced,
            total.calls
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_text_round_trips() {
        let hold = Reached {
            scope: Scope::Issue,
            metric: "cost_usd",
            used: "1.25".into(),
            limit: "1.011".into(),
            warning: ". issue cost_usd total incomplete, exact usage cannot be measured".into(),
        };
        let text = hold.to_string();
        let parsed = Reached::parse(&text).unwrap();
        assert_eq!(parsed.to_string(), text);
        assert_eq!(parsed.doubled().as_deref(), Some("2.03"));
        assert!(Reached::parse(&format!("{text} changed")).is_none());
        assert!(Reached::parse("budget").is_none());
    }
}
