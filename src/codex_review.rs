//! Patch-only Codex review. The checkout is never the command's working directory.

use std::cell::Cell;

use super::{
    Codex, Invocation, ModelSelection, ProviderError, ProviderExecution, Request, Role, Value,
};
use crate::review::ReviewOutput;

#[derive(Default)]
pub(super) struct Profile {
    pub(super) criteria: bool,
    pub(super) resolutions: bool,
    pub(super) verdicts: bool,
    pub(super) directory: Cell<Option<tempfile::TempDir>>,
}

pub(super) fn supported(help: &str) -> bool {
    let words: Vec<_> = help.split_whitespace().collect();
    [
        "--output-schema",
        "--sandbox",
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        "--strict-config",
        "--skip-git-repo-check",
    ]
    .iter()
    .all(|flag| words.contains(flag))
}

fn private_file(source: std::io::Error) -> ProviderError {
    ProviderError::Unavailable {
        name: "private review schema",
        source,
    }
}

impl Profile {
    pub(super) fn invocation(
        &self,
        adapter: &Codex,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
    ) -> Result<Invocation, ProviderError> {
        self.directory.set(None);
        if !matches!(adapter.execution, ProviderExecution::Host) {
            return Err(ProviderError::UnsupportedRole(Role::Review));
        }
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().map_err(private_file)?;
        let schema = directory.path().join("schema.json");
        std::fs::write(
            &schema,
            crate::claude::review_schema(self.criteria, self.resolutions, self.verdicts)?,
        )
        .map_err(private_file)?;
        let mut command = adapter.command()?;
        command
            .current_dir(directory.path())
            .args([
                "-c",
                "features.shell_tool=false",
                "-c",
                "features.unified_exec=false",
                "-c",
                "features.apps=false",
                "-c",
                "features.plugins=false",
                "-c",
                "features.hooks=false",
                "-c",
                "features.image_generation=false",
                "-c",
                "features.view_image=false",
                "-c",
                "mcp_servers={}",
                "--ask-for-approval",
                "never",
                "exec",
                "--strict-config",
                "--ignore-rules",
                "--sandbox",
                "read-only",
                "--output-schema",
            ])
            .arg(schema)
            .args([
                "--json",
                "--ephemeral",
                "--no-read-memories",
                "--no-subagents",
                "--ignore-user-config",
                "--web-search",
                "disabled",
                "--skip-git-repo-check",
            ]);
        super::select_model(&mut command, selection);
        command.arg("-");
        self.directory.set(Some(directory));
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    pub(super) fn output(&self, text: &str) -> Result<String, ProviderError> {
        if self.verdicts {
            return Ok(text.to_owned());
        }
        // Read the original text to catch duplicate keys. Serde also accepts
        // positional arrays for structs, which are not review documents.
        if !text.trim_start().starts_with('{') {
            return Err(ProviderError::InvalidField("review"));
        }
        let review: ReviewOutput =
            serde_json::from_str(text).map_err(|_| ProviderError::InvalidField("review"))?;
        if review.verdicts.is_some() || review.criteria.is_some() != self.criteria {
            return Err(ProviderError::InvalidField("criteria"));
        }
        Ok(serde_json::to_string(&review)?)
    }
}

pub(super) fn check(event: &Value) -> Result<(), ProviderError> {
    if let Some(item) = event.get("item")
        && !matches!(
            item["type"].as_str(),
            Some("agent_message" | "reasoning" | "error")
        )
    {
        return Err(ProviderError::ReviewOperation);
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use crate::codex::{Codex, VerifiedHost};
    use crate::provider::{Adapter, Request, Role};

    #[test]
    fn host_verification_never_selects_writer_permissions_for_review() -> anyhow::Result<()> {
        let mut reviewer = Codex::new(None, Role::Review);
        reviewer.verified = Some(VerifiedHost {
            executable: "/fixture/codex".into(),
            fixture: tempfile::tempdir()?,
        });
        let request = Request {
            role: Role::Review,
            checkout: std::path::Path::new("checkout"),
            prompt: "fixture",
        };
        for preflight in [false, true] {
            let call = reviewer.prepare_probed(&request, None, preflight)?;
            let args: Vec<_> = call.command.get_args().collect();
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--sandbox", "read-only"])
            );
            assert!(
                !args
                    .iter()
                    .any(|arg| arg.to_string_lossy().contains("permissions"))
            );
            assert_eq!(reviewer.permission_profile(preflight), "read-only-sandbox");
        }
        Ok(())
    }
}
