//! Environment forwarding policy for untrusted checks.

use std::collections::BTreeSet;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::provider::host_environment_key;

#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct GateEnvironment(Vec<String>);

#[derive(Serialize)]
pub(crate) struct EnvironmentPlan<'a> {
    requested: &'a [String],
    withheld_credentials: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filtered_in_current_shell: Option<Vec<String>>,
}

impl GateEnvironment {
    pub(crate) fn names(&self) -> &[String] {
        &self.0
    }

    pub(crate) fn valid(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.0.iter().all(|name| {
            let mut bytes = name.bytes();
            bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && seen.insert(name)
        })
    }

    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut values: Vec<_> = std::env::vars_os()
            .filter(|(name, _)| name.to_str().is_some_and(|key| self.allowed(key)))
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
        let present: Vec<_> = std::env::vars_os()
            .filter(|(key, _)| key.to_str().is_some_and(|key| self.allowed(key)))
            .collect();
        let mut extra: Vec<_> = present
            .iter()
            .filter_map(|(key, _)| {
                key.to_str()
                    .filter(|key| self.0.iter().any(|item| item == key))
                    .map(str::to_owned)
            })
            .collect();
        extra.sort_unstable();
        command.env_clear().envs(present);
        extra
    }

    pub(crate) fn apply_slot(
        &self,
        command: &mut Command,
        slot: &crate::workflow::slots::Slot,
    ) -> Vec<String> {
        let mut extra = self.apply(command);
        for (name, value) in slot.variables() {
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

    pub(crate) fn plan(&self, check_shell: bool) -> EnvironmentPlan<'_> {
        let filtered_in_current_shell = check_shell.then(|| {
            let keys: BTreeSet<_> = std::env::vars_os()
                .filter_map(|(name, _)| name.into_string().ok().filter(|key| !self.allowed(key)))
                .collect();
            keys.into_iter().collect()
        });
        EnvironmentPlan {
            requested: &self.0,
            withheld_credentials: self
                .0
                .iter()
                .filter(|key| unsafe_key(key))
                .map(String::as_str)
                .collect(),
            filtered_in_current_shell,
        }
    }

    fn allowed(&self, key: &str) -> bool {
        !unsafe_key(key) && (host_environment_key(key) || self.0.iter().any(|name| name == key))
    }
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
