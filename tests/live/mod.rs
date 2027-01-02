//! Signed-in provider tests spend the owner's quota. `--ignored` alone must not start them.

pub fn requested(test: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::var("FACTORY_LIVE_TEST").as_deref() == Ok(test),
        "not run: this test calls a signed-in provider. With the owner's approval, set FACTORY_LIVE_TEST={test}"
    );
    Ok(())
}
