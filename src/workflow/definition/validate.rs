//! Only steps present on every incoming path can supply a prerequisite.
use std::collections::{BTreeMap, BTreeSet};

use super::{Document, Kind, Limits, PolicyDocument, Problem, Step, When};
use crate::model_policy::valid_id;

fn identifier(s: &str) -> bool {
    s.len() <= 64 && valid_id(s)
}

impl Limits {
    fn validate(&self, policy: Option<&PolicyDocument>, errors: &mut Vec<Problem>) {
        let mut check = |name, value: Option<u64>, min, max| {
            if value.is_some_and(|n| n < min || n > max) {
                errors.push(Problem::new(
                    "workflow",
                    format!("{name} must be between {min} and {max}"),
                ));
            }
        };
        check(
            "timeout_seconds",
            self.timeout_seconds,
            1,
            policy.map_or(3600, |p| p.timeout_seconds),
        );
        check(
            "attempts",
            self.attempts.map(u64::from),
            1,
            policy.map_or(3, |p| u64::from(p.attempts)),
        );
        check(
            "gate_attempts",
            self.gate_attempts.map(u64::from),
            0,
            policy.map_or(5, |p| u64::from(p.remediation.gate_attempts)),
        );
        check(
            "settle_calls",
            self.settle_calls.map(u64::from),
            0,
            policy.map_or(3, |p| u64::from(p.remediation.settle_calls)),
        );
        check(
            "review_rounds",
            self.review_rounds.map(u64::from),
            0,
            policy.map_or(3, |p| u64::from(p.remediation.review_rounds)),
        );
    }
}

impl Step {
    fn validate(&self, policy: Option<&PolicyDocument>, errors: &mut Vec<Problem>) {
        let mut fail = |reason| errors.push(Problem::new(&self.id, reason));
        if !identifier(&self.id) {
            fail("invalid step ID");
        }
        if matches!(
            self.id.as_str(),
            "completion"
                | "migration-check"
                | "dependency-review"
                | "migrations"
                | "browser"
                | "hidden"
        ) || ["gate-", "baseline-"].iter().any(|prefix| {
            self.id
                .strip_prefix(*prefix)
                .is_some_and(|suffix| suffix.parse::<usize>().is_ok())
        }) {
            fail("step ID reserved for a policy check");
        }
        if !matches!(
            (self.when, self.kind),
            (When::Always, _) | (When::Planning, Kind::Plan) | (When::Integration, Kind::Integrate)
        ) {
            fail("condition cannot skip this step");
        }
        if let Some(name) = &self.gate {
            if self.kind != Kind::Gates {
                fail("gate reference requires a gates step");
            } else if name.trim().is_empty()
                || policy.is_some_and(|p| !p.gates.iter().any(|g| g.name() == name))
            {
                fail("unknown gate");
            }
        }
        if let Some(id) = &self.agent {
            let assigned = match self.kind {
                Kind::Implement => policy.and_then(|p| p.agents.implement.as_ref()),
                Kind::Review => policy.and_then(|p| p.agents.review.as_ref()),
                _ => {
                    fail("only implement and review can name an agent");
                    None
                }
            };
            if !identifier(id) {
                fail("invalid agent ID");
            }
            if assigned.is_some_and(|required| required != id) {
                fail("agent conflicts with the policy assignment");
            }
        }
        if self.kind == Kind::Integrate
            && matches!(self.when, When::Always)
            && policy.is_some_and(|p| p.integration.is_none())
        {
            fail("integration requires policy authorization and owner approval");
        }
    }
}

impl Document {
    pub(super) fn validate(&self, policy: Option<&PolicyDocument>) -> Vec<Problem> {
        let mut errors = Vec::new();
        if !identifier(&self.id) {
            errors.push(Problem::new("workflow", "invalid workflow ID"));
        }
        if !identifier(&self.version) {
            errors.push(Problem::new("workflow", "invalid version"));
        }
        if self.steps.iter().any(|s| s.kind.report_step())
            || matches!(
                self.id.as_str(),
                "architecture.v1" | "security.v1" | "product.v1" | "rewrite.v1"
            )
            || policy.is_some_and(PolicyDocument::is_report)
        {
            return self.validate_report(policy);
        }
        self.validate_outputs(&mut errors);
        self.limits.validate(policy, &mut errors);
        if !(1..=64).contains(&self.steps.len()) {
            errors.push(Problem::new("workflow", "expected 1 to 64 steps"));
            return errors;
        }
        let mut ids = BTreeMap::new();
        let mut named = BTreeSet::new();
        let mut kinds = BTreeSet::new();
        for (i, s) in self.steps.iter().enumerate() {
            s.validate(policy, &mut errors);
            if ids.insert(s.id.as_str(), i).is_some() {
                errors.push(Problem::new(&s.id, "duplicate step ID"));
            }
            if let Some(name) = &s.gate {
                if !named.insert(name) {
                    errors.push(Problem::new(&s.id, "duplicate policy gate"));
                }
                if kinds.contains(&Kind::Gates) {
                    errors.push(Problem::new(
                        &s.id,
                        "named gates must precede remaining gates",
                    ));
                }
            } else if !kinds.insert(s.kind) {
                errors.push(Problem::new(&s.id, "duplicate step kind"));
            }
            if matches!(
                s.kind,
                Kind::Implement | Kind::Plan | Kind::Reproduce | Kind::Describe
            ) {
                if self.inputs.task != "text" {
                    errors.push(Problem::new(&s.id, "task input must be text"));
                }
                if self.inputs.base != "revision" {
                    errors.push(Problem::new(&s.id, "base input must be a revision"));
                }
            }
        }
        for kind in [
            Kind::Plan,
            Kind::Implement,
            Kind::Gates,
            Kind::Review,
            Kind::Tracker,
            Kind::Approval,
            Kind::Integrate,
        ] {
            let required = match kind {
                Kind::Plan => policy.is_some_and(|p| p.planning.is_some()),
                Kind::Integrate => policy.is_some_and(|p| p.integration.is_some()),
                _ => true,
            };
            if required && !kinds.contains(&kind) {
                errors.push(Problem::new(kind.name(), "missing mandatory step"));
            }
        }
        if kinds.contains(&Kind::Reproduce)
            || kinds.contains(&Kind::Prove)
            || policy.is_some_and(|p| p.bugfix.is_some())
        {
            for kind in [Kind::Reproduce, Kind::Prove] {
                if !kinds.contains(&kind) {
                    errors.push(Problem::new(kind.name(), "missing mandatory step"));
                }
            }
            if kinds.contains(&Kind::Plan) {
                errors.push(Problem::new(
                    "plan",
                    "reproduction must be the first provider step",
                ));
            }
            if let Some(policy) = policy {
                Self::validate_proof(policy, &named, &mut errors);
            }
        }
        self.validate_comparison(&kinds, &named, policy, &mut errors);
        self.paths(&ids, &mut errors);
        errors
    }

    fn validate_outputs(&self, errors: &mut Vec<Problem>) {
        let mut outputs = BTreeSet::new();
        if self.outputs.is_empty()
            || self.outputs.iter().any(|o| {
                !matches!(o.as_str(), "handoff" | "review" | "revision") || !outputs.insert(o)
            })
        {
            errors.push(Problem::new(
                "workflow",
                "expected distinct handoff, review or revision outputs",
            ));
        }
    }

    fn validate_comparison(
        &self,
        kinds: &BTreeSet<Kind>,
        named: &BTreeSet<&String>,
        policy: Option<&PolicyDocument>,
        errors: &mut Vec<Problem>,
    ) {
        if !kinds.contains(&Kind::Describe)
            && !kinds.contains(&Kind::Compare)
            && policy.is_none_or(|p| p.refactor.is_none())
        {
            return;
        }
        for kind in [Kind::Describe, Kind::Compare] {
            if !kinds.contains(&kind) {
                errors.push(Problem::new(kind.name(), "missing mandatory step"));
            }
        }
        if kinds.contains(&Kind::Reproduce) || kinds.contains(&Kind::Prove) {
            errors.push(Problem::new(
                "compare",
                "cannot combine refactor and bugfix steps",
            ));
        }
        if let Some(policy) = policy {
            if let Some(settings) = &policy.refactor {
                if settings.tests_first
                    && self.steps.iter().any(|s| {
                        s.kind == Kind::Plan
                            && (matches!(s.when, When::Always) || policy.planning.is_some())
                    })
                {
                    errors.push(Problem::new(
                        "describe",
                        "tests_first requires the first provider call. Plan slices separately",
                    ));
                }
                if let Err(reason) = settings.validate(policy, named) {
                    errors.push(Problem::new("compare", reason));
                }
            } else {
                errors.push(Problem::new(
                    "describe",
                    "policy requires refactor settings",
                ));
            }
        }
    }

    fn validate_proof(
        policy: &PolicyDocument,
        named: &BTreeSet<&String>,
        errors: &mut Vec<Problem>,
    ) {
        if let Some(settings) = &policy.bugfix {
            if !settings.valid_paths(policy) {
                errors.push(Problem::new(
                    "reproduce",
                    "bugfix.test_paths must be nonempty relative paths within write_paths",
                ));
            }
            if settings.index(policy).is_none() || named.contains(&settings.gate) {
                errors.push(Problem::new(
                    "prove",
                    "expected a native bugfix gate without a baseline and a matching runner, used only by prove",
                ));
            }
        } else {
            errors.push(Problem::new(
                "reproduce",
                "policy requires bugfix.test_paths, gate and runner",
            ));
        }
    }

    fn paths(&self, ids: &BTreeMap<&str, usize>, errors: &mut Vec<Problem>) {
        let mut parents = vec![BTreeSet::new(); self.steps.len()];
        for (i, s) in self.steps.iter().enumerate() {
            if s.after.len() > 64 {
                errors.push(Problem::new(&s.id, "too many dependencies"));
                continue;
            }
            for dep in &s.after {
                let Some(&j) = ids.get(dep.as_str()) else {
                    errors.push(Problem::new(&s.id, format!("unknown dependency {dep}")));
                    continue;
                };
                if !parents[i].insert(j) {
                    errors.push(Problem::new(&s.id, format!("duplicate dependency {dep}")));
                }
            }
        }
        let mut paths: Vec<BTreeSet<usize>> = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            let mut ancestors = BTreeSet::new();
            let mut todo = vec![i];
            while let Some(j) = todo.pop() {
                for &k in &parents[j] {
                    if ancestors.insert(k) {
                        todo.push(k);
                    }
                }
            }
            if ancestors.contains(&i) {
                errors.push(Problem::new(&s.id, "dependency cycle"));
            } else if parents[i].iter().any(|&j| j >= i) {
                errors.push(Problem::new(&s.id, "dependency must come earlier"));
            }
            if i > 0 && !ancestors.contains(&0) {
                errors.push(Problem::new(&s.id, "unreachable from the first step"));
            }
            let mut common = BTreeSet::new();
            if let Some(path) = parents[i].first().and_then(|&j| paths.get(j)) {
                common.clone_from(path);
                common.retain(|k| {
                    parents[i]
                        .iter()
                        .all(|&j| paths.get(j).is_some_and(|p| p.contains(k)))
                });
            }
            for (j, required) in self.steps.iter().enumerate() {
                if required.must_precede(s) && !common.contains(&j) {
                    errors.push(Problem::new(
                        &s.id,
                        format!(
                            "path skips mandatory {} step {}",
                            required.kind.name(),
                            required.id
                        ),
                    ));
                }
            }
            common.insert(i);
            paths.push(common);
        }
    }
}

impl Step {
    fn must_precede(&self, next: &Self) -> bool {
        use Kind::{
            Approval, Compare, Describe, Gates, Implement, Integrate, Plan, Prove, Reproduce,
            Review, Tracker,
        };
        match next.kind {
            Kind::Collect
            | Kind::Proposal
            | Kind::Critique
            | Kind::Audit
            | Kind::Disprove
            | Kind::Report
            | Plan
            | Reproduce => false,
            Describe => self.kind == Plan,
            Implement => matches!(self.kind, Plan | Reproduce | Describe),
            Prove | Compare => self.kind == Implement,
            Gates => {
                matches!(self.kind, Implement | Prove | Compare)
                    || (next.gate.is_none() && self.gate.is_some())
            }
            Review => self.kind == Gates,
            Tracker => self.kind == Review,
            Approval => matches!(self.kind, Gates | Review | Tracker),
            Integrate => matches!(self.kind, Gates | Review | Approval),
        }
    }
}

impl Kind {
    fn report_step(self) -> bool {
        matches!(
            self,
            Self::Collect
                | Self::Proposal
                | Self::Critique
                | Self::Audit
                | Self::Disprove
                | Self::Report
        )
    }

    fn name(self) -> &'static str {
        match self {
            Self::Collect => "collect",
            Self::Proposal => "proposal",
            Self::Critique => "critique",
            Self::Audit => "audit",
            Self::Disprove => "disprove",
            Self::Report => "report",
            Self::Plan => "plan",
            Self::Describe => "describe",
            Self::Compare => "compare",
            Self::Reproduce => "reproduce",
            Self::Prove => "prove",
            Self::Implement => "implement",
            Self::Gates => "gates",
            Self::Review => "review",
            Self::Tracker => "tracker",
            Self::Approval => "approval",
            Self::Integrate => "integrate",
        }
    }
}

impl Document {
    // A report program is a closed sequence. Imports cannot add writes,
    // replace an agent or bypass the independent pass.
    fn validate_report(&self, policy: Option<&PolicyDocument>) -> Vec<Problem> {
        use Kind::{Audit, Collect, Critique, Disprove, Gates, Proposal, Report};
        let expected: &[Kind] = match self.id.as_str() {
            "architecture.v1" | "product.v1" | "rewrite.v1" => {
                &[Collect, Proposal, Critique, Report]
            }
            "security.v1" => &[Collect, Gates, Audit, Disprove, Report],
            _ => return vec![Problem::new("workflow", "unknown report workflow")],
        };
        let mut errors = Vec::new();
        self.limits.validate(policy, &mut errors);
        if self.version != "1"
            || self.inputs.task != "text"
            || self.inputs.base != "revision"
            || self.outputs != ["report"]
            || !self
                .steps
                .iter()
                .map(|s| s.kind)
                .eq(expected.iter().copied())
            || self.steps.iter().enumerate().any(|(i, s)| {
                s.id != s.kind.name()
                    || s.agent.is_some()
                    || s.gate.is_some()
                    || !matches!(s.when, When::Always)
                    || !s
                        .after
                        .iter()
                        .map(String::as_str)
                        .eq(i.checked_sub(1).map(|j| self.steps[j].id.as_str()))
            })
        {
            errors.push(Problem::new(
                "report",
                "expected the complete read-only report sequence",
            ));
        }
        if policy.is_some_and(|p| !p.valid_report(&self.id)) {
            errors.push(Problem::new(
                "report",
                "expected a matching scope, empty write_paths and only the allowed checks",
            ));
        }
        errors
    }
}
