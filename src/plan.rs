//! The operator-visible execution order for a validated policy.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;

use crate::gate_environment::{EnvironmentPlan, GateEnvironment};
use crate::gates::{Baseline, Gate};
use crate::isolation::{GateIsolation, GateLimits};
use crate::workflow::definition::{Kind, Program};
use crate::workflow::review_access::AccessPlan;
use crate::workflow::slots::{Pool, SlotPlan};

#[derive(Serialize)]
pub struct Plan<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_rules: Option<serde_json::Value>,
    version: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) solutions: Vec<crate::solutions::Suggestion>,
    gate_isolation: GateIsolation,
    gate_guarantee: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow: Option<&'a serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<&'a serde_json::Value>,
    policy: &'a str,
    write_paths: &'a [PathBuf],
    timeout_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocking_severity: Option<crate::review::Severity>,
    implementation_attempts: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    remediation: Option<RepairPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    team: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    substitutes: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_access: Option<AccessPlan<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slot: Option<SlotPlan<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel: Option<&'a crate::workflow::parallel::Settings>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    selection: BTreeMap<&'static str, serde_json::Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    gate_resources: BTreeMap<&'a str, &'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<&'a crate::workflow::ContextPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    questions: Option<&'a crate::workflow::questions::Settings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    explanation: Option<&'a crate::explanation::Settings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    planning: Option<&'a crate::workflow::planning::Settings>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    planning_warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    change_size: Option<&'a crate::workflow::change_size::Settings>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<&'static str, crate::context::AgentIdentity>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    templates: Vec<crate::context::TemplateIdentity>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    extensions: BTreeMap<&'static str, serde_json::Value>,
    steps: Vec<Step<'a>>,
}

#[derive(Serialize)]
struct RepairPlan {
    gate_attempts: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_rounds: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settle_calls: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_implementation_attempts: Option<u8>,
    rounds: Vec<u8>,
    scope_repair: &'static str,
    on_repairable_failure: &'static str,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepKind {
    Collect,
    Proposal,
    Critique,
    Audit,
    Disprove,
    Report,
    Plan,
    Reproduce,
    Describe,
    Compare,
    Implement,
    Prove,
    DependencyReview,
    MigrationCheck,
    MigrationGate,
    BrowserGate,
    HiddenGate,
    NativeGate,
    OrcargoGate,
    CiGate,
    ExtensionGate,
    MorseGate,
    Review,
    CompletionCheck,
    HumanApproval,
    Tracker,
    Integrate,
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
    pub workspace_rules: Option<&'a crate::workspace_rules::Bound>,
    pub flow: &'a Program,
    pub route: Option<&'a serde_json::Value>,
    pub blocking_severity: Option<crate::review::Severity>,
    pub attempts: u8,
    pub planning: Option<&'a crate::workflow::planning::Settings>,
    pub questions: Option<&'a crate::workflow::questions::Settings>,
    pub explanation: Option<&'a crate::explanation::Settings>,
    pub change_size: Option<&'a crate::workflow::change_size::Settings>,
    pub dependency_review: bool,
    pub migrations: bool,
    pub browser: bool,
    pub hidden: Option<&'static str>,
}

impl Implementation<'_> {
    fn append_gates<'a>(
        self,
        steps: &mut Vec<Step<'a>>,
        step: &crate::workflow::definition::Operation,
        gates: &'a [Gate],
        check_shell: bool,
    ) {
        for &index in &step.gates {
            let gate = &gates[index];
            let gate_id = if step.remaining {
                format!("gate-{index}")
            } else {
                step.id.clone()
            };
            append_gate(steps, gate_id, gate, check_shell, None);
        }
        if step.remaining {
            self.extra_gates(steps);
        }
    }

    fn implement(self, steps: &mut Vec<Step<'_>>, id: String) {
        append(
            steps,
            id,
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

    fn extra_gates(self, steps: &mut Vec<Step<'_>>) {
        if self.migrations {
            append(
                steps,
                "migrations".into(),
                StepKind::MigrationGate,
                "Prove changed migrations on empty and populated databases",
                None,
                None,
            );
        }
        if self.browser {
            append(
                steps,
                "browser".into(),
                StepKind::BrowserGate,
                "Walk changed interface paths in a private browser",
                None,
                None,
            );
        }
        if let Some(description) = self.hidden {
            append(
                steps,
                "hidden".into(),
                StepKind::HiddenGate,
                description,
                None,
                None,
            );
        }
    }
}

fn append_tracker<'a>(
    steps: &mut Vec<Step<'a>>,
    id: String,
    publish: bool,
    completion: Option<&'a GateEnvironment>,
    check_shell: bool,
) {
    if publish {
        append(
            steps,
            id,
            StepKind::Tracker,
            "Publish the review to DIT",
            None,
            None,
        );
    }
    if let Some(completion) = completion {
        append_completion(steps, completion, check_shell);
    }
}

impl<'a> Plan<'a> {
    pub(crate) fn with_review_access(mut self, review_access: Option<AccessPlan<'a>>) -> Self {
        self.review_access = review_access;
        self
    }

    pub(crate) fn with_substitutes(mut self, substitutes: Option<serde_json::Value>) -> Self {
        self.substitutes = substitutes;
        self
    }

    pub(crate) fn with_team(mut self, team: Option<serde_json::Value>) -> Self {
        self.team = team;
        self
    }

    pub(crate) fn from_workflow(
        policy: &'a str,
        write_paths: &'a [PathBuf],
        timeout_seconds: u64,
        implementation: Implementation<'a>,
        gates: &'a [Gate],
        completion: Option<&'a GateEnvironment>,
        check_shell: bool,
    ) -> Self {
        let workflow = implementation.flow.identity.as_ref();
        let selected = workflow.and_then(|w| w["id"].as_str());
        let mut steps = if selected == Some("product.v1") {
            Vec::new()
        } else {
            baseline_steps(gates, check_shell)
        };
        for step in &implementation.flow.steps {
            let id = step.id.clone();
            match step.kind {
                Kind::Collect
                | Kind::Proposal
                | Kind::Critique
                | Kind::Audit
                | Kind::Disprove
                | Kind::Report => {
                    append_report(&mut steps, id, step.kind, selected);
                }
                Kind::Plan => append(
                    &mut steps,
                    id,
                    StepKind::Plan,
                    "Plan with Claude and apply owner approval rules",
                    None,
                    None,
                ),
                Kind::Describe | Kind::Compare => {
                    append_comparison(&mut steps, step, gates, check_shell);
                }
                Kind::Reproduce | Kind::Prove => append_proof(&mut steps, step, gates, check_shell),
                Kind::Implement => implementation.implement(&mut steps, id),
                Kind::Gates => implementation.append_gates(&mut steps, step, gates, check_shell),
                Kind::Review => append(
                    &mut steps,
                    id,
                    StepKind::Review,
                    "Review with Claude",
                    None,
                    None,
                ),
                Kind::Tracker => {
                    append_tracker(&mut steps, id, workflow.is_some(), completion, check_shell);
                }
                Kind::Approval => append(
                    &mut steps,
                    id,
                    StepKind::HumanApproval,
                    "Approve the tested revision",
                    None,
                    None,
                ),
                Kind::Integrate if workflow.is_some() => append(
                    &mut steps,
                    id,
                    StepKind::Integrate,
                    "Integrate the approved revision",
                    None,
                    None,
                ),
                Kind::Integrate => {}
            }
        }
        Self {
            version: 1,
            workspace_rules: implementation
                .workspace_rules
                .map(crate::workspace_rules::Bound::summary),
            solutions: Vec::new(),
            route: implementation.route,
            gate_isolation: GateIsolation::TrustedLocal,
            gate_guarantee: GateIsolation::TrustedLocal.guarantee(None),
            workflow,
            policy,
            write_paths,
            timeout_seconds,
            blocking_severity: implementation.blocking_severity,
            implementation_attempts: implementation.attempts,
            remediation: None,
            team: None,
            substitutes: None,
            review_access: None,
            slot: None,
            parallel: None,
            selection: BTreeMap::new(),
            gate_resources: BTreeMap::new(),
            context: None,
            questions: implementation.questions,
            explanation: implementation.explanation,
            planning: implementation.planning,
            planning_warnings: implementation
                .planning
                .map_or_else(Vec::new, crate::workflow::planning::Settings::warnings),
            change_size: implementation.change_size,
            agents: BTreeMap::new(),
            templates: Vec::new(),
            extensions: BTreeMap::new(),
            steps,
        }
    }

    pub(crate) fn with_selection(
        mut self,
        selection: BTreeMap<&'static str, serde_json::Value>,
    ) -> Self {
        self.selection = selection;
        self
    }

    pub(crate) fn with_resources(
        mut self,
        slot: Option<&'a Pool>,
        gates: &'a [Gate],
        parallel: &'a crate::workflow::parallel::Settings,
    ) -> Self {
        self.parallel = parallel.enabled().then_some(parallel);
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
        templates: Vec<crate::context::TemplateIdentity>,
        extensions: BTreeMap<&'static str, serde_json::Value>,
    ) -> Self {
        self.templates = templates;
        self.extensions = extensions;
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
        if self
            .steps
            .iter()
            .any(|step| matches!(step.kind, StepKind::CiGate))
        {
            self.gate_guarantee
                .push_str(" Factory reads GitHub Actions results on the host through gh.");
        }
        self
    }

    pub(crate) fn with_remediation(
        mut self,
        gate_attempts: u8,
        review_rounds: u8,
        settle_calls: u8,
    ) -> Self {
        let maximum = 1 + gate_attempts + review_rounds;
        self.remediation = (maximum > 1 || settle_calls > 0).then(|| RepairPlan {
            settle_calls: (settle_calls > 0).then_some(settle_calls),
            gate_attempts,
            review_rounds: (review_rounds > 0).then_some(review_rounds),
            max_implementation_attempts: (review_rounds > 0).then_some(maximum * self.implementation_attempts),
            rounds: (1..=maximum).collect(),
            scope_repair: "Undoing ordinary edits outside the write paths uses gate_attempts before staging. Test-only steps stop immediately.",
            on_repairable_failure: if self.workflow.is_some() {
                "Repair in the same worktree. Repeat all gates in workflow order and review each passing revision."
            } else if review_rounds > 0 {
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

fn append_report(steps: &mut Vec<Step<'_>>, id: String, kind: Kind, workflow: Option<&str>) {
    let (kind, name) = match kind {
        Kind::Collect => (StepKind::Collect, "Read scoped files at the base"),
        Kind::Proposal if workflow == Some("rewrite.v1") => {
            (StepKind::Proposal, "List behaviour with source locations")
        }
        Kind::Critique if workflow == Some("rewrite.v1") => {
            (StepKind::Critique, "Find missing behaviour independently")
        }
        Kind::Proposal if workflow == Some("product.v1") => (
            StepKind::Proposal,
            "Clarify the requirement and propose tasks",
        ),
        Kind::Critique if workflow == Some("product.v1") => {
            (StepKind::Critique, "Compare tasks with existing issues")
        }
        Kind::Proposal => (StepKind::Proposal, "Compare options"),
        Kind::Critique => (StepKind::Critique, "Challenge the deciding assumption"),
        Kind::Audit => (StepKind::Audit, "Review the scoped code and checks"),
        Kind::Disprove => (StepKind::Disprove, "Challenge high findings"),
        Kind::Report => (StepKind::Report, "Save the local report"),
        _ => unreachable!("expected a report step"),
    };
    append(steps, id, kind, name, None, None);
}

fn baseline_steps(gates: &[Gate], check_shell: bool) -> Vec<Step<'_>> {
    let mut steps = Vec::new();
    for (index, gate) in gates.iter().enumerate() {
        if let Some(mode) = gate.baseline {
            append_gate(
                &mut steps,
                format!("baseline-{index}"),
                gate,
                check_shell,
                Some(mode),
            );
        }
    }
    steps
}

fn append_completion<'a>(
    steps: &mut Vec<Step<'a>>,
    completion: &'a GateEnvironment,
    check_shell: bool,
) {
    append(
        steps,
        "completion".to_owned(),
        StepKind::CompletionCheck,
        "Metaphor completion",
        Some(completion.plan(check_shell, &[])),
        None,
    );
}

fn append_comparison<'a>(
    steps: &mut Vec<Step<'a>>,
    step: &crate::workflow::definition::Operation,
    gates: &'a [Gate],
    check_shell: bool,
) {
    let kind = if step.kind == Kind::Describe {
        StepKind::Describe
    } else {
        StepKind::Compare
    };
    for &index in &step.gates {
        let gate = &gates[index];
        append(
            steps,
            format!("{}-{index}", step.id),
            kind,
            gate.name(),
            Some(gate_environment(gate, check_shell)),
            None,
        );
    }
}

fn append_proof<'a>(
    steps: &mut Vec<Step<'a>>,
    step: &crate::workflow::definition::Operation,
    gates: &'a [Gate],
    check_shell: bool,
) {
    if let Some(&index) = step.gates.first() {
        let gate = &gates[index];
        append(
            steps,
            step.id.clone(),
            StepKind::Prove,
            gate.name(),
            Some(gate_environment(gate, check_shell)),
            None,
        );
    } else {
        append(
            steps,
            step.id.clone(),
            StepKind::Reproduce,
            "Add a regression test and confirm failure on the base",
            None,
            None,
        );
    }
}

fn append_gate<'a>(
    steps: &mut Vec<Step<'a>>,
    id: String,
    gate: &'a Gate,
    check_shell: bool,
    baseline: Option<Baseline>,
) {
    append(
        steps,
        id,
        gate.step_kind(),
        gate.name(),
        Some(gate_environment(gate, check_shell)),
        baseline,
    );
}

fn gate_environment(gate: &Gate, check_shell: bool) -> EnvironmentPlan<'_> {
    gate.environment_variables()
        .plan(check_shell, gate.allow_sensitive())
}
