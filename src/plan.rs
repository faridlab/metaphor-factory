//! The operator-visible execution order for a validated policy.

use std::path::PathBuf;

use serde::Serialize;

use crate::gates::Gate;

#[derive(Serialize)]
pub struct Plan<'a> {
    version: u32,
    policy: &'a str,
    write_paths: &'a [PathBuf],
    timeout_seconds: u64,
    implementation_attempts: u8,
    steps: Vec<Step<'a>>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepKind {
    Implement,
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
}

impl<'a> Plan<'a> {
    pub(crate) fn sequential(
        policy: &'a str,
        write_paths: &'a [PathBuf],
        timeout_seconds: u64,
        implementation_attempts: u8,
        gates: &'a [Gate],
        metaphor_done: bool,
    ) -> Self {
        let mut steps = vec![Step {
            id: "implement".to_owned(),
            kind: StepKind::Implement,
            name: "Implement with Codex",
            depends_on: None,
        }];
        for (index, gate) in gates.iter().enumerate() {
            append(
                &mut steps,
                format!("gate-{index}"),
                gate.step_kind(),
                gate.name(),
            );
        }
        append(
            &mut steps,
            "review".to_owned(),
            StepKind::Review,
            "Review with Claude",
        );
        if metaphor_done {
            append(
                &mut steps,
                "completion".to_owned(),
                StepKind::CompletionCheck,
                "Metaphor completion",
            );
        }
        append(
            &mut steps,
            "approve".to_owned(),
            StepKind::HumanApproval,
            "Approve the tested revision",
        );
        Self {
            version: 1,
            policy,
            write_paths,
            timeout_seconds,
            implementation_attempts,
            steps,
        }
    }
}

fn append<'a>(steps: &mut Vec<Step<'a>>, id: String, kind: StepKind, name: &'a str) {
    steps.push(Step {
        id,
        kind,
        name,
        depends_on: steps.last().map(|step| step.id.clone()),
    });
}
