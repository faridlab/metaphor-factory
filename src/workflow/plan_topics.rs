//! A planner can add reasons to ask the owner. It cannot dismiss file evidence.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{Policy, Round, WorkflowError, planning::Settings};
use crate::audit::PlanAudit;
use crate::provider::{Claim, TechnicalPlan, Topic};
use crate::store::{StoreError, append_event};

#[cfg(test)]
#[path = "plan_topics_tests.rs"]
mod tests;

pub(super) type Paths = BTreeMap<Topic, Vec<PathBuf>>;

impl Topic {
    fn label(self) -> &'static str {
        match self {
            Self::Database => "the database",
            Self::Money => "money",
            Self::SignIn => "sign-in or permissions",
            Self::PersonalData => "personal data",
            Self::Contract => "a contract other modules use",
        }
    }
}

fn names(topics: impl IntoIterator<Item = Topic>) -> String {
    let mut labels: Vec<_> = topics.into_iter().map(Topic::label).collect();
    if labels.len() < 2 {
        return labels.join("");
    }
    let last = labels.pop().expect("two or more topics");
    format!("{} and {last}", labels.join(", "))
}

impl Settings {
    pub(crate) fn warnings(&self) -> Vec<String> {
        let Some(paths) = &self.topics else {
            return Vec::new();
        };
        let missing = |topic: &Topic| paths.get(topic).is_none_or(Vec::is_empty);
        let claims = names(
            [Topic::Money, Topic::PersonalData]
                .into_iter()
                .filter(missing),
        );
        let built_in = names(
            [Topic::Database, Topic::SignIn, Topic::Contract]
                .into_iter()
                .filter(missing),
        );
        let mut warnings = Vec::new();
        if !claims.is_empty() {
            warnings.push(format!(
                "Without configured paths, only the planner's claim covers {claims}."
            ));
        }
        if !built_in.is_empty() {
            warnings.push(format!("For {built_in}, Factory recognises only the file names listed in the documentation."));
        }
        warnings
    }
}

impl Policy {
    pub(super) fn topic_paths(&self) -> Option<&Paths> {
        self.document.planning.as_ref()?.topics.as_ref()
    }
}

fn words(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    for part in text.split(|ch: char| !ch.is_alphanumeric()) {
        let mut chars = part.char_indices().peekable();
        let Some((_, mut previous)) = chars.next() else {
            continue;
        };
        let mut start = 0;
        while let Some((index, ch)) = chars.next() {
            // In JWTAuth the A starts a new word after the acronym.
            let after_acronym = previous.is_uppercase()
                && chars.peek().is_some_and(|(_, next)| next.is_lowercase());
            if previous.is_numeric() != ch.is_numeric()
                || (ch.is_uppercase() && (previous.is_lowercase() || after_acronym))
            {
                result.push(part[start..index].to_ascii_lowercase());
                start = index;
            }
            previous = ch;
        }
        result.push(part[start..].to_ascii_lowercase());
    }
    result
}

fn api_spec(name: &str) -> bool {
    let parts = words(name);
    parts
        .iter()
        .any(|word| matches!(word.as_str(), "openapi" | "swagger" | "asyncapi"))
        || parts
            .windows(2)
            .any(|pair| pair == ["open", "api"] || pair == ["async", "api"])
}

fn built_in(file: &Path, policy: &Policy) -> BTreeSet<Topic> {
    let mut hits = BTreeSet::new();
    let parts = words(&file.to_string_lossy());
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let extension = file
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if policy
        .document
        .migrations
        .as_ref()
        .is_some_and(|m| m.covers(file))
        || parts
            .iter()
            .any(|word| matches!(word.as_str(), "migration" | "migrations"))
        || file.parent().is_some_and(|dir| {
            dir.iter()
                .any(|part| part.to_string_lossy().eq_ignore_ascii_case("migrate"))
        })
        || extension == "sql"
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "schema.prisma" | "schema.rb"
        )
    {
        hits.insert(Topic::Database);
    }
    if parts.iter().any(|word| {
        matches!(
            word.as_str(),
            "auth"
                | "authentication"
                | "authorization"
                | "oauth"
                | "oidc"
                | "login"
                | "signin"
                | "permission"
                | "permissions"
                | "password"
                | "passwords"
                | "credential"
                | "credentials"
        )
    }) || parts.windows(2).any(|pair| pair == ["sign", "in"])
    {
        hits.insert(Topic::SignIn);
    }
    if matches!(
        extension.as_str(),
        "proto" | "graphql" | "graphqls" | "avsc" | "thrift" | "wsdl"
    ) || (matches!(extension.as_str(), "json" | "yaml" | "yml") && api_spec(&name))
    {
        hits.insert(Topic::Contract);
    }
    hits
}

fn found(files: &[PathBuf], policy: &Policy) -> Paths {
    let mut evidence = Paths::new();
    if let Some(paths) = policy.topic_paths() {
        for file in files {
            let mut hits = built_in(file, policy);
            for (&topic, prefixes) in paths {
                if prefixes.iter().any(|prefix| file.starts_with(prefix)) {
                    hits.insert(topic);
                }
            }
            for topic in hits {
                evidence.entry(topic).or_default().push(file.clone());
            }
        }
    }
    evidence
}

impl TechnicalPlan {
    fn valid_claims(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.topics.iter().flatten().all(|claim| {
            seen.insert(claim.topic)
                && !claim.files.is_empty()
                && claim.files.iter().all(|path| {
                    self.files
                        .iter()
                        .any(|file| file.as_os_str() == path.as_os_str())
                })
        })
    }

    pub(super) fn check_topics(&self, policy: &Policy, stored: bool) -> Result<(), WorkflowError> {
        let enabled = policy.topic_paths().is_some();
        if self.topics.is_some() != enabled || !self.valid_claims() {
            return Err(if stored && enabled {
                WorkflowError::StalePlan
            } else {
                WorkflowError::InvalidPlan
            });
        }
        if stored && let Some(claims) = &self.topics {
            for (topic, files) in found(&self.files, policy) {
                if !claims.iter().any(|claim| {
                    claim.topic == topic && files.iter().all(|file| claim.files.contains(file))
                }) {
                    return Err(WorkflowError::StalePlan);
                }
            }
        }
        Ok(())
    }

    pub(super) fn merge_topics(&mut self, round: &Round<'_>) -> Result<(), WorkflowError> {
        let Some(claims) = &mut self.topics else {
            return Ok(());
        };
        let mut evidence = found(&self.files, round.input.policy);
        for topic in round.previous_topics()? {
            evidence.insert(topic, self.files.clone());
        }
        for claim in claims.drain(..) {
            evidence.entry(claim.topic).or_default().extend(claim.files);
        }
        for (topic, mut files) in evidence {
            files.sort();
            files.dedup();
            claims.push(Claim { topic, files });
        }
        Ok(())
    }
}

impl Round<'_> {
    // History informs new proposals only. A later hold cannot change an existing approval.
    fn previous_topics(&self) -> Result<BTreeSet<Topic>, WorkflowError> {
        let mut statement = self
            .store
            .connection
            .prepare(
                "SELECT d.summary FROM runs current_run
             JOIN run_coordination current_issue ON current_issue.run_id=current_run.id
             JOIN run_coordination prior_issue ON prior_issue.issue_id=current_issue.issue_id
             JOIN runs prior ON prior.id=prior_issue.run_id AND prior.tracker=current_run.tracker
                 AND prior.issue=current_run.issue AND prior.id<current_run.id
             JOIN attempts a ON a.run_id=prior.id AND a.role='implement'
             JOIN attempt_events e ON e.attempt_id=a.id AND e.name='plan_topic_held'
             LEFT JOIN event_details d ON d.event_id=e.id
             WHERE current_run.id=?1",
            )
            .map_err(StoreError::from)?;
        let rows = statement
            .query_map([self.input.run.get()], |row| row.get::<_, String>(0))
            .map_err(StoreError::from)?;
        let mut topics = BTreeSet::new();
        for row in rows {
            let held = serde_json::from_str::<Vec<Topic>>(&row.map_err(StoreError::from)?)
                .map_err(|_| WorkflowError::InvalidPlan)?;
            topics.extend(held);
        }
        Ok(topics)
    }

    pub(super) fn check_plan_topics(
        &self,
        files: &[PathBuf],
        attempt: i64,
    ) -> Result<(), WorkflowError> {
        if self.input.policy.topic_paths().is_none() {
            return Ok(());
        }
        let claims = self
            .proposal
            .as_ref()
            .and_then(|plan| plan.topics.as_ref())
            .ok_or(WorkflowError::StalePlan)?;
        let mut extra = found(files, self.input.policy);
        for claim in claims {
            extra.remove(&claim.topic);
        }
        if extra.is_empty() {
            return Ok(());
        }
        let topics: Vec<_> = extra.keys().copied().collect();
        let summary = serde_json::to_string(&topics)?;
        append_event(
            &self.store.connection,
            attempt,
            "plan_topic_held",
            Some(&summary),
        )
        .map_err(StoreError::from)?;
        let paths: BTreeSet<_> = extra.values().flatten().collect();
        Err(WorkflowError::PlanTopic(crate::stop_reason::plan_topic(
            &names(topics),
            &paths,
            self.input.scanner(),
        )))
    }
}

impl PlanAudit {
    fn claims(&self) -> Option<Vec<Claim>> {
        let plan: TechnicalPlan = serde_json::from_str(&self.document).ok()?;
        plan.topics.as_ref()?;
        if !plan.valid_claims()
            || !plan
                .topic_shape(&serde_json::from_str(&self.document).ok()?)
                .ok()?
        {
            return None;
        }
        plan.topics
    }

    /// Plain topic names for the owner decision. Never include planner prose.
    #[must_use]
    pub fn topic_names(&self) -> Option<String> {
        let claims = self.claims().filter(|claims| !claims.is_empty())?;
        Some(names(claims.iter().map(|claim| claim.topic)))
    }

    /// Topic evidence for display alongside the untrusted plan.
    #[must_use]
    pub fn topic_files(&self) -> Option<String> {
        let claims = self.claims()?;
        if claims.is_empty() {
            return Some("none".into());
        }
        Some(
            claims
                .iter()
                .map(|claim| {
                    let paths = claim
                        .files
                        .iter()
                        .map(|path| path.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{} ({paths})", claim.topic.label())
                })
                .collect::<Vec<_>>()
                .join(" · "),
        )
    }
}
