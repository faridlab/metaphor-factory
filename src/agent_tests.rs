use super::{Agent, Import, Permission, Role, digest, intersect};
use serde_json::json;
use std::path::Path;

#[test]
fn permissions_are_the_intersection_and_excess_is_an_error() {
    use Permission::{Disabled, FilteredRead, WorkspaceWrite};
    for (policy, provider, requested, expected) in [
        (
            WorkspaceWrite,
            WorkspaceWrite,
            WorkspaceWrite,
            Some(WorkspaceWrite),
        ),
        (FilteredRead, FilteredRead, Disabled, Some(Disabled)),
        (Disabled, FilteredRead, FilteredRead, None),
        (FilteredRead, Disabled, FilteredRead, None),
        (FilteredRead, FilteredRead, WorkspaceWrite, None),
        (Disabled, Disabled, Disabled, Some(Disabled)),
    ] {
        assert_eq!(intersect(policy, provider, requested).ok(), expected);
    }
}

#[test]
fn files_are_strict_and_hash_the_original_bytes() -> anyhow::Result<()> {
    let bytes = include_bytes!("../agents/engineering/database-engineer.json");
    let original = Agent::parse(bytes)?;
    let changed = Agent::parse(&[bytes.as_slice(), b"\n"].concat())?;
    assert_ne!(original.identity().sha256, changed.identity().sha256);
    for (key, value) in [
        ("extra", json!(true)),
        ("id", json!("../outside")),
        ("version", json!("")),
        ("responsibilities", json!(" ")),
        ("capabilities", json!([])),
        ("limits", json!({"timeout_seconds":0})),
        ("tool_permissions", json!({"implement":"network"})),
        ("instructions", json!("-----BEGIN PRIVATE KEY-----")),
    ] {
        let mut file: serde_json::Value = serde_json::from_slice(bytes)?;
        file[key] = value;
        assert!(Agent::parse(&serde_json::to_vec(&file)?).is_err(), "{key}");
    }
    Ok(())
}

fn policy(agents: serde_json::Value) -> anyhow::Result<crate::workflow::Policy> {
    let mut doc = json!({
        "version":1,"write_paths":["src"],"timeout_seconds":10,"attempts":1,
        "review":{"mode":"context"},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    });
    if !agents.is_null() {
        doc["agents"] = agents;
    }
    Ok(crate::workflow::Policy::decode(&serde_json::to_vec(&doc)?)?)
}

#[test]
fn import_checks_version_preferences_permissions_and_timeout() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("local.json");
    let registry = crate::registry::Registry::default();
    let mut file: serde_json::Value =
        serde_json::from_str(include_str!("../agents/quality/security-engineer.json"))?;
    file["id"] = json!("local");
    file["limits"]["timeout_seconds"] = json!(3);
    let resolve = |file: &serde_json::Value,
                   version: &str|
     -> anyhow::Result<crate::workflow::Policy> {
        let bytes = serde_json::to_vec(file)?;
        std::fs::write(&path, &bytes)?;
        let import: Import =
            serde_json::from_value(json!({"version":version,"sha256":digest(&bytes),"path":path}))?;
        let mut policy = policy(json!({"review":"local"}))?;
        policy.resolve_with_agents(&registry, &[import])?;
        Ok(policy)
    };
    let agent = Agent::parse(&serde_json::to_vec(&file)?)?;
    assert_eq!(agent.timeout(10), 3);
    assert_eq!(agent.timeout(1), 1);
    assert!(resolve(&file, "2").is_err());
    let restricted = resolve(&file, "1")?;
    assert!(!restricted.review_with_files());
    let first = restricted.agent_identities();
    file["instructions"] = json!("Trace the input.");
    let second = resolve(&file, "1")?.agent_identities();
    assert_ne!(first["review"].sha256, second["review"].sha256);
    file["tool_permissions"]["review"] = json!("workspace_write");
    assert!(resolve(&file, "1").is_err());
    file["tool_permissions"]["review"] = json!("filtered_read");
    assert!(resolve(&file, "1")?.review_with_files());
    file["provider_preference"] = json!("other");
    assert!(resolve(&file, "1").is_err());
    file["provider_preference"] = json!("claude");
    file["model_preference"] = json!("other");
    assert!(resolve(&file, "1").is_err());
    Ok(())
}

#[test]
fn legacy_context_is_identical_and_text_imports_are_bound_once() -> anyhow::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scope = Path::new(".");
    let task = "Update the example";
    let registry = crate::registry::Registry::default();
    let mut legacy = policy(serde_json::Value::Null)?;
    legacy.resolve_providers(&registry)?;
    let mut plain = crate::context::implementation(root, scope, "HEAD", task, None, 0)?;
    crate::scoped_prompt::add(&mut plain, "src");
    let actual = legacy.implementation_context(root, scope, "HEAD", task, None)?;
    assert_eq!(actual.prompt, plain.prompt);
    assert_eq!(
        serde_json::to_vec(&actual.snapshot)?,
        serde_json::to_vec(&plain.snapshot)?
    );
    assert!(
        serde_json::to_value(&actual.snapshot)?
            .get("agent")
            .is_none()
    );

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("guide.md");
    let guide = "Always verify rollback steps.";
    std::fs::write(&path, guide)?;
    let imports = [Import {
        id: Some("local".into()),
        capability: Some(Role::Implement),
        version: "3".into(),
        sha256: digest(guide.as_bytes()),
        path: path.clone(),
    }];
    let mut selected = policy(json!({"implement":"local"}))?;
    selected.resolve_with_agents(&registry, &imports)?;
    std::fs::write(&path, "Changed after validation.")?;
    let context = selected.implementation_context(root, scope, "HEAD", task, None)?;
    assert!(context.prompt.contains(guide));
    assert!(!context.prompt.contains("Changed after validation."));
    assert_eq!(context.snapshot.agent.unwrap().sha256, imports[0].sha256);
    assert_ne!(context.snapshot.context_hash, plain.snapshot.context_hash);
    assert!(selected.resolve_with_agents(&registry, &imports).is_err());
    assert!(
        selected
            .implementation_context(root, scope, "HEAD", task, None)
            .is_err()
    );
    Ok(())
}

#[test]
fn provider_permissions_follow_the_installed_role() -> anyhow::Result<()> {
    use Permission::{Disabled, FilteredRead, WorkspaceWrite};
    let registry: crate::registry::Registry = serde_json::from_value(json!([
        {"id":"writer","adapter":"claude","roles":["implement"]},
        {"id":"reader","adapter":"codex","roles":["review"]},
        {"id":"codex","adapter":"codex","roles":["review","implement"]},
        {"id":"claude","adapter":"claude","roles":["implement","review"]}
    ]))?;
    for (entry, expected) in
        registry
            .entries()
            .iter()
            .zip([WorkspaceWrite, Disabled, WorkspaceWrite, FilteredRead])
    {
        assert_eq!(super::provider_permission(entry)?, expected);
    }
    Ok(())
}
