//! Environment forwarding policy for untrusted checks.

use std::collections::BTreeSet;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::provider::host_environment_key;
use crate::workflow::slots::Slot;

#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct GateEnvironment(Vec<String>);

#[derive(Serialize)]
pub(crate) struct EnvironmentPlan<'a> {
    requested: &'a [String],
    withheld_credentials: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filtered_in_current_shell: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_sensitive: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
}

impl GateEnvironment {
    pub(crate) fn names(&self) -> &[String] {
        &self.0
    }

    pub(crate) fn valid(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.0
            .iter()
            .all(|name| valid_name(name) && seen.insert(name))
    }

    pub(crate) fn fingerprint(&self, allow_sensitive: &[String]) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut values: Vec<_> = std::env::vars_os()
            .filter(|(name, _)| {
                name.to_str()
                    .is_some_and(|key| self.allowed(key, allow_sensitive))
            })
            .collect();
        values.sort_unstable();
        let mut hash = Sha256::new();
        for (name, value) in values {
            hash.update(name.as_encoded_bytes());
            hash.update([0]);
            hash.update(value.as_encoded_bytes());
            hash.update([0]);
        }
        hash.finalize().into()
    }

    pub(crate) fn apply(&self, command: &mut Command) -> Vec<String> {
        self.apply_host(command, None, &[])
    }

    pub(crate) fn apply_slot(&self, command: &mut Command, slot: &Slot) -> Vec<String> {
        self.apply_host(command, Some(slot), &[])
    }

    pub(crate) fn apply_host(
        &self,
        command: &mut Command,
        slot: Option<&Slot>,
        allow_sensitive: &[String],
    ) -> Vec<String> {
        let present: Vec<_> = std::env::vars_os()
            .filter(|(key, _)| {
                key.to_str()
                    .is_some_and(|key| self.allowed(key, allow_sensitive))
            })
            .collect();
        let mut extra: Vec<_> = present
            .iter()
            .filter_map(|(key, _)| {
                key.to_str()
                    .filter(|key| self.0.iter().any(|item| item == key))
                    .map(str::to_owned)
            })
            .collect();
        command.env_clear().envs(present);
        for (name, value) in slot.into_iter().flat_map(Slot::variables) {
            // A shell value must never override the reservation.
            if self.0.iter().any(|requested| requested == name) {
                command.env(name, value);
                extra.push(name.to_owned());
            }
        }
        extra.sort_unstable();
        extra.dedup();
        extra
    }

    pub(crate) fn plan<'a>(
        &'a self,
        check_shell: bool,
        allow_sensitive: &'a [String],
    ) -> EnvironmentPlan<'a> {
        let filtered_in_current_shell = check_shell.then(|| {
            let keys: BTreeSet<_> = std::env::vars_os()
                .filter_map(|(name, _)| {
                    name.into_string()
                        .ok()
                        .filter(|key| !self.allowed(key, allow_sensitive))
                })
                .collect();
            keys.into_iter().collect()
        });
        EnvironmentPlan {
            requested: &self.0,
            withheld_credentials: self
                .0
                .iter()
                .filter(|key| unsafe_key(key) && !allow_sensitive.contains(key))
                .map(String::as_str)
                .collect(),
            filtered_in_current_shell,
            allow_sensitive: (!allow_sensitive.is_empty()).then_some(allow_sensitive),
            warning: (!allow_sensitive.is_empty()).then_some(
                "This gate will receive the listed secret-like variables when present. Value lines shorter than 8 bytes are not searched for in output. Credential assignments are still masked.",
            ),
        }
    }

    fn allowed(&self, key: &str, allow_sensitive: &[String]) -> bool {
        allow_sensitive.iter().any(|name| name == key)
            || !unsafe_key(key)
                && (host_environment_key(key) || self.0.iter().any(|name| name == key))
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn forbidden_sensitive_name(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    crate::claude::PROVIDER_ENV
        .iter()
        .chain(crate::codex::PROVIDER_ENV)
        .any(|name| key.eq_ignore_ascii_case(name))
        || ["ANTHROPIC", "CLAUDE", "OPENAI", "CODEX", "PRIVATE_KEY"]
            .iter()
            .any(|marker| key.contains(marker))
        || [
            // Model providers.
            "GEMINI_",
            "MISTRAL_",
            "GROQ_",
            "OPENROUTER_",
            "ZAI_",
            "ZHIPU_",
            "XAI_",
            "DEEPSEEK_",
            "COHERE_",
            "TOGETHER_",
            "HF_",
            "HUGGING",
            // Cloud and source hosting.
            "AWS_",
            "AZURE_",
            "GOOGLE_",
            "GCP_",
            "GCLOUD_",
            "CLOUDFLARE_",
            "DIGITALOCEAN_",
            "CF_",
            "ARM_",
            "ALIBABA_",
            "ALICLOUD_",
            "OCI_",
            "HCLOUD_",
            "VERCEL_",
            "NETLIFY_",
            "HEROKU_",
            "GITHUB_",
            "GH_",
            "GITLAB_",
            "BITBUCKET_",
            "GITEA_",
            "FORGEJO_",
        ]
        .iter()
        .any(|prefix| key.starts_with(prefix))
        || matches!(
            key.as_str(),
            "GIT_DIR"
                | "GIT_WORK_TREE"
                | "GIT_COMMON_DIR"
                | "SSH_AUTH_SOCK"
                | "SSH_ASKPASS"
                | "GIT_ASKPASS"
        )
}

pub(crate) fn unsafe_key(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    key.starts_with("GIT_")
        && matches!(key.as_str(), "GIT_DIR" | "GIT_WORK_TREE" | "GIT_COMMON_DIR")
        || [
            "TOKEN",
            "PASSWORD",
            "PASSWD",
            "SECRET",
            "API_KEY",
            "APIKEY",
            "CREDENTIAL",
            "AUTHORIZATION",
            "PRIVATE_KEY",
            "ACCESS_KEY",
            "SSH_AUTH_SOCK",
            "DATABASE_URL",
            "SSH_ASKPASS",
            "GIT_ASKPASS",
        ]
        .iter()
        .any(|marker| key.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::forbidden_sensitive_name;
    use crate::{claude, codex};

    #[test]
    fn adapter_sign_in_settings_are_refused() {
        for &name in claude::PROVIDER_ENV.iter().chain(codex::PROVIDER_ENV) {
            assert!(forbidden_sensitive_name(name), "{name}");
            assert!(
                forbidden_sensitive_name(&name.to_ascii_lowercase()),
                "{name}"
            );
        }
    }
}
