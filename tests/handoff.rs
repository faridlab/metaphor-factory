use metaphor_factory::handoff::{Handoff, HandoffError};
use serde_json::{Value, json};

fn example() -> Value {
    json!({
        "version": 1,
        "run_id": 20,
        "source": "codex",
        "reviewer": "claude",
        "base": "a".repeat(40),
        "tested": "b".repeat(40),
        "environment": "fixture",
        "changed_files": ["src/model.rs"],
        "evidence": [{
            "gate": "library tests",
            "revision": "b".repeat(40),
            "environment": "fixture",
            "outcome": "passed",
            "source": "runner",
            "artifact": "gates/library.json"
        }],
        "remaining_work": []
    })
}

#[test]
fn round_trips_reviewer_references_and_rejects_invalid_evidence() -> anyhow::Result<()> {
    let mut payload = example();
    let verified = Handoff::decode(&serde_json::to_vec(&payload)?)?;
    assert_eq!(serde_json::to_value(&verified)?, payload);

    let evidence = payload
        .pointer_mut("/evidence/0/revision")
        .ok_or_else(|| anyhow::anyhow!("missing fixture field"))?;
    *evidence = json!("c".repeat(40));
    assert!(matches!(
        Handoff::decode(&serde_json::to_vec(&payload)?),
        Err(HandoffError::Evidence)
    ));

    let mut payload = example();
    let artifact = payload
        .pointer_mut("/evidence/0/artifact")
        .ok_or_else(|| anyhow::anyhow!("missing fixture field"))?;
    *artifact = json!("../unapproved.json");
    assert!(matches!(
        Handoff::decode(&serde_json::to_vec(&payload)?),
        Err(HandoffError::Path)
    ));

    let mut payload = example();
    let source = payload
        .pointer_mut("/evidence/0/source")
        .ok_or_else(|| anyhow::anyhow!("missing fixture field"))?;
    *source = json!("agent");
    assert!(matches!(
        Handoff::decode(&serde_json::to_vec(&payload)?),
        Err(HandoffError::MissingVerifiedEvidence)
    ));
    Ok(())
}
