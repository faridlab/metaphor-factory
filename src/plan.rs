//! The operator-visible execution order for a validated policy.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;

use crate::gate_environment::{EnvironmentPlan, GateEnvironment};
use crate::gates::{Baseline, Gate};
use crate::isolation::{GateIsolation, GateLimits};
use crate::workflow::slots::{Pool, SlotPlan};

#[derive(Serialize)]
pub struct Plan<'a> {
    version: u32,
    gate_isolation: GateIsolation,
    gate_guarantee: String,
    policy: &'a str,
    write_paths: &'a [PathBuf],
    timeout_seconds: u64,
    implementation_attempts: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    remediation: Option<RepairPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slot: Option<SlotPlan<'a>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    gate_resources: BTreeMap<&'a str, &'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<&'a crate::workflow::ContextPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    planning: Option<&'a crate::workflow::planning::Settings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    change_size: Option<&'a crate::workflow::change_size::Settings>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<&'static str, crate::context::AgentIdentity>,
    steps: Vec<Step<'a>>,
}

#[derive(Serialize)]
struct RepairPlan {
    gate_attempts: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_rounds: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_implementation_attempts: Option<u8>,
    rounds: Vec<u8>,
    on_repairable_failure: &'static str,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepKind {
    Plan,
    Implement,
    DependencyReview,
    MigrationCheck,
    MigrationGate,
    BrowserGate,
    HiddenGate,
    NativeGate,
    OrcargoGate,
    Review,
    CompletionCheck,
    HumanApproval,
}

#[derive(Serialize)]
struct Step<'a> {
    id: String,
    kind: StepKind,
    name: &'a str,
    depends_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline: Option<Baseline>,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment: Option<EnvironmentPlan<'a>>,
}

impl GateIsolation {
    fn guarantee(self, limits: Option<GateLimits>) -> String {
        match self {
            Self::TrustedLocal => {
                "Gates run on the host with the operator's file and network access. Environment filtering does not sandbox code.".to_owned()
            }
            Self::Container => {
                let label = if limits.is_some() { "Worker limits" } else { "Default worker limits" };
                let GateLimits { memory_mib, cpus, processes } = limits.unwrap_or_default();
                let cpu_unit = if cpus == 1 { "CPU" } else { "CPUs" };
                format!(
                    "Gates run as non-root with no network, a read-only root, a writable worktree and scratch space. \
                     The host home, engine socket, Factory state directory, approval database and Git metadata directory stay outside the mounts. \
                     {label} are {memory_mib} MiB of memory with no additional swap, {cpus} {cpu_unit} and {processes} processes. \
                     Isolation depends on the engine and kernel."
                )
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Implementation<'a> {
    pub change_size: Option<&'a crate::workflow::change_size::Settings>,
    pub planning: Option<&'a crate::workflow::planning::Settings>,
    pub attempts: u8,
    pub dependency_review: bool,
    pub migrations: bool,
    pub browser: bool,
    pub hidden: Option<&'static str>,
}

impl Implementation<'_> {
    fn append_steps(self, steps: &mut Vec<Step<'_>>) {
        if self.planning.is_some() {
            append(
                steps,
                "plan".into(),
                StepKind::Plan,
                "Plan with Claude and apply owner approval rules",
                None,
                None,
            );
        }
        append(
            steps,
            "implement".to_owned(),
            StepKind::Implement,
            "Implement with Codex",
            None,
            None,
        );
        if self.migrations {
            append(
                steps,
                "migration-check".into(),
                StepKind::MigrationCheck,
                "Check migration order and released files",
                None,
                None,
            );
        }
        if self.dependency_review {
            append(
                steps,
                "dependency-review".to_owned(),
                StepKind::DependencyReview,
                "Check dependency changes before gates",
                None,
                None,
            );
        }
    }
}

impl<'a> Plan<'a> {
    pub(crate) fn sequential(
        policy: &'a str,
        write_paths: &'a [PathBuf],
        timeout_seconds: u64,
        implementation: Implementation<'a>,
        gates: &'a [Gate],
        completion: Option<&'a GateEnvironment>,
        check_shell: bool,
    ) -> Self {
        let mut steps = Vec::new();
        for (index, gate) in gates.iter().enumerate() {
            if let Some(mode) = gate.baseline {
                append(
                    &mut steps,
                    format!("baseline-{index}"),
                    gate.step_kind(),
                    gate.name(),
                    Some(gate.environment_variables().plan(check_shell)),
                    Some(mode),
                );
            }
        }
        implementation.append_steps(&mut steps);
        for (index, gate) in gates.iter().enumerate() {
            append(
                &mut steps,
                format!("gate-{index}"),
                gate.step_kind(),
                gate.name(),
                Some(gate.environment_variables().plan(check_shell)),
                None,
            );
        }
        if implementation.migrations {
            append(
                &mut steps,
                "migrations".into(),
                StepKind::MigrationGate,
                "Prove changed migrations on empty and populated databases",
                None,
                None,
            );
        }
        if implementation.browser {
            append(
                &mut steps,
                "browser".into(),
                StepKind::BrowserGate,
                "Walk changed interface paths in a private browser",
                None,
                None,
            );
        }
        if let Some(description) = implementation.hidden {
            append(
                &mut steps,
                "hidden".into(),
                StepKind::HiddenGate,
                description,
                None,
                None,
            );
        }
        append(
            &mut steps,
            "review".to_owned(),
            StepKind::Review,
            "Review with Claude",
            None,
            None,
        );
        if let Some(completion) = completion {
            append(
                &mut steps,
                "completion".to_owned(),
                StepKind::CompletionCheck,
                "Metaphor completion",
                Some(completion.plan(check_shell)),
                None,
            );
        }
        append(
            &mut steps,
            "approve".to_owned(),
            StepKind::HumanApproval,
            "Approve the tested revision",
            None,
            None,
        );
        Self {
            version: 1,
            gate_isolation: GateIsolation::TrustedLocal,
            gate_guarantee: GateIsolation::TrustedLocal.guarantee(None),
            policy,
            write_paths,
            timeout_seconds,
            implementation_attempts: implementation.attempts,
            remediation: None,
            slot: None,
            gate_resources: BTreeMap::new(),
            context: None,
            agents: BTreeMap::new(),
            planning: implementation.planning,
            change_size: implementation.change_size,
            steps,
        }
    }

    pub(crate) fn with_resources(mut self, slot: Option<&'a Pool>, gates: &'a [Gate]) -> Self {
        self.slot = slot.map(Pool::plan);
        self.gate_resources = gates
            .iter()
            .filter(|gate| !gate.resources().is_empty())
            .map(|gate| (gate.name(), gate.resources()))
            .collect();
        self
    }

    pub(crate) fn with_context(
        mut self,
        context: Option<&'a crate::workflow::ContextPolicy>,
        agents: BTreeMap<&'static str, crate::context::AgentIdentity>,
    ) -> Self {
        self.agents = agents;
        self.context = context;
        self
    }

    #[must_use]
    pub fn with_worker_limits(self, limits: GateLimits) -> Self {
        self.with_isolation(GateIsolation::Container, Some(limits))
    }

    pub(crate) fn with_isolation(
        mut self,
        isolation: GateIsolation,
        limits: Option<GateLimits>,
    ) -> Self {
        self.gate_isolation = isolation;
        self.gate_guarantee = isolation.guarantee(limits);
        self
    }

    pub(crate) fn with_remediation(mut self, gate_attempts: u8, review_rounds: u8) -> Self {
        let maximum = 1 + gate_attempts + review_rounds;
        self.remediation = (maximum > 1).then(|| RepairPlan {
            gate_attempts,
            review_rounds: (review_rounds > 0).then_some(review_rounds),
            max_implementation_attempts: (review_rounds > 0).then_some(maximum * self.implementation_attempts),
            rounds: (1..=maximum).collect(),
            on_repairable_failure: if review_rounds > 0 {
                "Repair failed gates or blocking findings in the same worktree. Restart at gate-0 and review each passing revision. Gate repairs share one budget."
            } else {
                "Repair in the same worktree and restart at gate-0. Review only the final passing revision."
            },
        });
        self
    }
}

fn append<'a>(
    steps: &mut Vec<Step<'a>>,
    id: String,
    kind: StepKind,
    name: &'a str,
    environment: Option<EnvironmentPlan<'a>>,
    baseline: Option<Baseline>,
) {
    steps.push(Step {
        id,
        kind,
        name,
        depends_on: steps.last().map(|step| step.id.clone()),
        baseline,
        environment,
    });
}
