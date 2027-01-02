//! Interpret only holds written by admission. Never echo arbitrary hold text.
use super::{Reached, RunId, Scope, Store, clock, totals};
use crate::registry::Registry;
use rusqlite::OptionalExtension;

fn subject(text: &str) -> Option<(Scope, Option<&str>, &str)> {
    use clap::ValueEnum;
    let (scope, rest) = text.split_once(' ')?;
    let scope = Scope::from_str(scope, false).ok()?;
    if scope.is_workspace() {
        let (name, metric) = rest.split_once(' ')?;
        crate::spaces::valid_name(name).then_some((scope, Some(name), metric))
    } else {
        Some((scope, None, rest))
    }
}

fn price_count(text: &str) -> Option<&str> {
    let (counts, rest) = text
        .strip_prefix(" (")?
        .split_once(" calls reported no cost)")?;
    let (missing, calls) = counts.split_once(" of ")?;
    let count = |s: &str| {
        s.parse::<u64>()
            .ok()
            .filter(|v| *v > 0 && v.to_string() == s)
    };
    (count(missing)? <= count(calls)?).then_some(rest)
}

impl Reached {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let (key, values) = text
            .strip_prefix("provider limit reached for ")?
            .split_once(" (used ")?;
        let (scope, workspace, metric) = subject(key)?;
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
        let mut expected = workspace;
        while !rest.is_empty() {
            let (part, tail) = rest
                .strip_prefix(". ")?
                .split_once(" total incomplete, exact usage cannot be measured")?;
            let (_, name, unit) = subject(part)?;
            if let Some(name) = name
                && *expected.get_or_insert(name) != name
            {
                return None;
            }
            rest = match unit {
                "cost_usd" if name.is_some() => price_count(tail)?,
                "tokens" | "cost_usd" => tail,
                _ => return None,
            };
        }
        Some(Self {
            scope,
            workspace: workspace.map(str::to_owned),
            metric,
            used: used.into(),
            limit: limit.into(),
            warning: warning.into(),
        })
    }

    pub(super) fn higher_value(&self) -> Option<String> {
        if self.metric == "cost_usd" {
            return self.higher_cost();
        }
        let cap = self.limit.parse::<u128>().ok()?;
        let used = self.used.parse::<u128>().ok()?;
        let maximum = if self.metric == "tokens" {
            u128::MAX
        } else {
            u128::from(u64::MAX)
        };
        let double = cap.checked_mul(2)?;
        let above = if double > used {
            double
        } else {
            used.checked_add(cap.max(1))?
        };
        (above <= maximum).then(|| above.to_string())
    }

    fn higher_cost(&self) -> Option<String> {
        let cap = self.limit.parse::<f64>().ok()?;
        let used = self.used.parse::<f64>().ok()?;
        let double = cap * 2.0;
        let above = if double > used {
            double
        } else if used == 0.0 {
            0.01
        } else {
            used + cap.max(1.0)
        };
        if !above.is_finite() {
            return None;
        }
        let mut rounded = format!("{above:.2}");
        let cents = rounded.parse::<f64>().ok()?;
        if cents < above {
            rounded = format!("{:.2}", cents + 0.01);
        }
        (rounded.len() <= 64
            && rounded
                .parse::<f64>()
                .is_ok_and(|value| value >= above && value > used))
        .then_some(rounded)
    }
}

impl Store {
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
        let workspace = self.run_workspace(id)?;
        if hold.scope.is_workspace() && workspace != hold.workspace {
            return Ok(None);
        }
        let global = self.effective_limits(id, workspace.as_deref())?;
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
            workspace.as_deref(),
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
            let scope = scope.label(workspace.as_deref());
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
            workspace: None,
            metric: "cost_usd",
            used: "1.25".into(),
            limit: "1.011".into(),
            warning: ". issue cost_usd total incomplete, exact usage cannot be measured".into(),
        };
        let text = hold.to_string();
        let parsed = Reached::parse(&text).unwrap();
        assert_eq!(parsed.to_string(), text);
        assert_eq!(parsed.higher_value().as_deref(), Some("2.03"));
        assert!(Reached::parse(&format!("{text} changed")).is_none());
        assert!(Reached::parse("budget").is_none());
    }

    #[test]
    fn suggested_ceilings_allow_more_than_the_recorded_use() {
        for (metric, used, limit, expected) in [
            ("wall_seconds", "30", "10", Some("40")),
            ("attempts", "0", "0", Some("1")),
            ("attempts", "18446744073709551615", "1", None),
            ("cost_usd", "2.5", "1.125", Some("3.63")),
            ("cost_usd", "0", "0", Some("0.01")),
        ] {
            let text =
                format!("provider limit reached for run {metric} (used {used}, limit {limit})");
            assert_eq!(
                Reached::parse(&text).unwrap().higher_value().as_deref(),
                expected
            );
        }
    }

    #[test]
    fn workspace_admission_text_round_trips() {
        for scope in [Scope::Workspace, Scope::WorkspaceDay] {
            let text = format!(
                "provider limit reached for {scope} a.b-c_d cost_usd (used 1.25, limit 1). {scope} a.b-c_d cost_usd total incomplete, exact usage cannot be measured (2 of 5 calls reported no cost)"
            );
            let parsed = Reached::parse(&text).unwrap();
            assert_eq!(parsed.scope, scope);
            assert_eq!(parsed.workspace.as_deref(), Some("a.b-c_d"));
            assert_eq!(parsed.to_string(), text);
            for changed in [
                text.replace("a.b-c_d", "a:b"),
                text.replace("2 of 5", "2 of 05"),
                text.replacen("a.b-c_d", "a", 1),
            ] {
                assert!(Reached::parse(&changed).is_none());
            }
        }
    }
}
