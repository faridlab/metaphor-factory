use crate::{gates::Operation, integration::Mode, spaces::Account};

impl super::Policy {
    /// Bind CI clients before the gates can fan out to other threads.
    /// # Errors
    /// Rejects a required GitHub operation without a private GitHub login.
    pub fn bind_account(&mut self, account: &Account) -> anyhow::Result<()> {
        let mut github = self
            .integration()
            .is_some_and(|(policy, _)| policy.mode == Mode::PullRequest);
        for gate in &mut self.document.gates {
            if let Operation::Ci(policy) = &mut gate.operation {
                policy.account = account.clone();
                github = true;
            }
        }
        if github {
            account.check_github()?;
        }
        Ok(())
    }
}

/// A registry edit can race the first probe. Check the selection again under the run lease.
pub(super) fn lock(
    store: &crate::store::Store,
    input: &super::Inputs<'_>,
    pair: [&dyn crate::provider::Adapter; 2],
) -> Result<crate::store::LocalLease, super::WorkflowError> {
    use crate::isolation::IsolationError;
    input
        .policy
        .check_assignment(pair[0], pair[1], input.worker.is_some())?;
    let lease = store.lock_workflow(input.run)?;
    let account =
        Account::for_root(store, input.source).map_err(|e| IsolationError::Space(e.to_string()))?;
    if pair
        .iter()
        .any(|a| a.account() != account.key(a.adapter_name()))
    {
        return Err(
            IsolationError::Space("The sign-in changed. Repeat the run.".to_owned()).into(),
        );
    }
    Ok(lease)
}
