#![forbid(unsafe_code)]

#[cfg(unix)]
mod acceptance;
#[cfg(unix)]
pub mod agent;
#[cfg(unix)]
pub mod approval;
pub mod audit;
#[cfg(unix)]
pub mod change_set;
#[cfg(unix)]
mod check_changes;
pub mod claude;
#[cfg(unix)]
pub mod clean;
pub mod codex;
pub mod commands;
#[cfg(unix)]
mod completion;
pub mod context;
#[cfg(unix)]
pub mod coordination;
#[cfg(unix)]
mod dependency_changes;
pub mod dit;
pub mod estimate;
#[cfg(unix)]
pub mod explanation;
#[cfg(unix)]
pub mod extensions;
#[cfg(unix)]
pub mod faults;
#[cfg(unix)]
pub mod finding_decisions;
#[cfg(unix)]
pub mod findings;
#[cfg(unix)]
mod gate_diagnostics;
#[cfg(unix)]
mod gate_environment;
#[cfg(unix)]
pub mod gates;
mod git;
pub mod handoff;
#[cfg(unix)]
pub mod health;
pub mod history;
#[cfg(unix)]
pub mod hotfix;
#[cfg(unix)]
pub mod integration;
#[cfg(unix)]
pub mod isolation;
#[cfg(unix)]
pub mod limits;
pub mod model_policy;
#[cfg(unix)]
pub mod notify;
pub mod outage;
#[cfg(unix)]
pub mod outcomes;
#[cfg(unix)]
pub mod overlap;
#[cfg(unix)]
pub mod plan;
#[cfg(unix)]
pub mod presence;
#[cfg(unix)]
pub mod preview;
mod prompts;
pub mod provider;
#[cfg(unix)]
pub mod queue;
#[cfg(unix)]
pub mod recovery;
#[cfg(unix)]
pub mod registry;
pub mod review;
pub mod run;
#[cfg(unix)]
pub mod safety;
#[cfg(all(test, unix))]
#[path = "../tests/fixtures/scoped_prompt.rs"]
mod scoped_prompt;
#[cfg(unix)]
mod secret_scan;
#[cfg(unix)]
pub mod service;
#[cfg(unix)]
pub mod solutions;
#[cfg(unix)]
pub mod spaces;
#[cfg(unix)]
pub mod spend;
#[cfg(unix)]
pub mod stop_reason;
pub mod store;
#[cfg(unix)]
pub mod supervisor;
#[cfg(unix)]
pub mod team;
#[cfg(unix)]
pub mod watch;
#[cfg(unix)]
pub mod workflow;
#[cfg(unix)]
pub mod workspace_rules;
pub mod worktree;

#[cfg(unix)]
pub mod shared_dit;
