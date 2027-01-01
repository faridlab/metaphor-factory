use super::*;
use crate::agent::Import;
use crate::provider::{Adapter, Request};
use crate::registry::Registry;
use crate::workflow::Policy;
use serde_json::{Value, json};
use std::fs;

fn policy(extensions: Option<Value>) -> anyhow::Result<Policy> {
    let mut document = json!({
        "version":1, "write_paths":["src"], "timeout_seconds":10, "attempts":1,
        "agents":{"implement":"local"},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    });
    if let Some(settings) = extensions {
        document["extensions"] = settings;
    }
    Ok(Policy::decode(&serde_json::to_vec(&document)?)?)
}

fn import(root: &Path, tools: Option<Value>) -> anyhow::Result<Import> {
    let mut agent: Value = serde_json::from_str(include_str!(
        "../../agents/engineering/backend-engineer.json"
    ))?;
    agent["id"] = json!("local");
    agent["skill_refs"] = json!(["guide"]);
    if let Some(tools) = tools {
        agent["mcp"] = tools;
    }
    let bytes = serde_json::to_vec(&agent)?;
    let file = root.join("agent.json");
    fs::write(&file, &bytes)?;
    Ok(serde_json::from_value(
        json!({"path":file,"version":"1","sha256":digest(&bytes)}),
    )?)
}

#[test]
fn changed_skill_including_unused_scripts_is_refused_at_use() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("guide");
    fs::create_dir(&path)?;
    fs::write(path.join("SKILL.md"), "Check callers first.")?;
    fs::write(path.join("helper.sh"), "never offer this script")?;
    let pin = skill::load(&path)?.0;
    let mut registry = Registry::default();
    let config = root.join("factory.json");
    fs::write(&config, "{}")?;
    Registrations::deserialize(json!({
        "skills":[{"name":"guide","version":"1","path":path,"sha256":pin}]
    }))?
    .bind(&config, &mut registry)?;
    let imports = [import(root, None)?];
    let mut selected = policy(Some(json!({"skills":["guide"]})))?;
    selected.resolve_with_agents(&registry, &imports)?;
    let plan = serde_json::to_value(selected.plan())?;
    assert_eq!(plan["extensions"]["implement"]["skills"][0]["sha256"], pin);
    let context = || {
        selected.implementation_context(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            Path::new("."),
            "HEAD",
            "Trace callers",
            None,
        )
    };
    let prompt = context()?.prompt;
    assert!(prompt.contains("Check callers first."));
    assert!(!prompt.contains("never offer"));
    fs::write(path.join("helper.sh"), "changed")?;
    assert!(context().err().unwrap().to_string().contains("guide"));
    fs::write(path.join("helper.sh"), "never offer this script")?;
    fs::write(path.join("SKILL.md"), "changed")?;
    assert!(context().is_err());
    Ok(())
}

#[test]
fn excess_requests_name_the_denied_permission() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let registry = Registry::default();
    let imports = [import(dir.path(), None)?];
    let mut denied = policy(Some(json!({})))?;
    let error = denied
        .resolve_with_agents(&registry, &imports)
        .err()
        .unwrap();
    assert!(error.to_string().contains("guide"));
    let mcp = json!({"server":"graph","tools":["write"]});
    let imports = [import(dir.path(), Some(mcp))?];
    let mut denied = policy(None)?;
    let error = denied
        .resolve_with_agents(&registry, &imports)
        .err()
        .unwrap();
    assert!(error.to_string().contains("write"));
    Ok(())
}

#[test]
fn documentation_refs_without_policy_leave_prompt_plan_and_snapshot_alone() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let imports = [import(dir.path(), None)?];
    let mut legacy = policy(None)?;
    legacy.resolve_with_agents(&Registry::default(), &imports)?;
    assert!(
        serde_json::to_value(legacy.plan())?
            .get("extensions")
            .is_none()
    );
    assert_eq!(legacy.extension_digest()?, None);
    let context = legacy.implementation_context(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        Path::new("."),
        "HEAD",
        "Trace callers",
        None,
    )?;
    assert!(!context.prompt.contains("Operator-approved skill"));
    assert!(
        serde_json::to_value(context.snapshot)?
            .get("extensions")
            .is_none()
    );
    Ok(())
}

#[test]
fn providers_keep_exact_default_arguments() -> anyhow::Result<()> {
    let request = Request {
        role: Role::Implement,
        checkout: Path::new("."),
        prompt: "task",
    };
    let call = crate::codex::Codex::default().prepare_probed(&request, None, false)?;
    assert_eq!(
        call.command.get_args().collect::<Vec<_>>(),
        [
            "--ask-for-approval",
            "never",
            "exec",
            "--sandbox",
            "workspace-write",
            "-c",
            "sandbox_workspace_write.exclude_slash_tmp=true",
            "-c",
            "sandbox_workspace_write.exclude_tmpdir_env_var=true",
            "-c",
            "sandbox_workspace_write.writable_roots=[]",
            "-c",
            "sandbox_workspace_write.network_access=false",
            "--json",
            "--ephemeral",
            "--no-read-memories",
            "--no-subagents",
            "--ignore-user-config",
            "--web-search",
            "disabled",
            "-"
        ]
    );
    let review = Request {
        role: Role::Review,
        ..request
    };
    let call = crate::claude::Claude::default().prepare_probed(&review, None, false)?;
    let args = call.command.get_args().collect::<Vec<_>>();
    let schema = args[5].to_str().unwrap();
    assert!(schema.contains("findings"));
    assert_eq!(
        args,
        [
            "--print",
            "--output-format",
            "stream-json",
            "--verbose",
            "--json-schema",
            schema,
            "--restricted",
            "--safe-mode",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--tools",
            "",
            "--permission-mode",
            "dontAsk",
            "--no-chrome"
        ]
    );
    Ok(())
}

fn registration() -> Value {
    json!({"servers":[{
        "name":"graph","project":"project","command":"graph-server","args":["--stdio"],
        "tools":["query","search"],"tools_sha256":"1".repeat(64),
        "response_bytes":4096,"timeout_ms":1000,"max_calls":3
    }]})
}

#[test]
fn registration_rejects_credentials_links_and_repository_files() -> anyhow::Result<()> {
    for (field, value) in [
        ("command", json!("https://user:sensitive@invalid")),
        ("args", json!(["--token", "sensitive"])),
        ("args", json!(["--header=Bearer sensitive"])),
        ("env", json!({"NAME":"sensitive"})),
        ("tools", json!(["*"])),
        ("max_calls", json!(0)),
    ] {
        let mut settings = registration();
        settings["servers"][0][field] = value;
        let error = Registrations::deserialize(settings).err().unwrap();
        assert!(!error.to_string().contains("sensitive"));
    }
    let repo = tempfile::tempdir()?;
    fs::create_dir(repo.path().join(".git"))?;
    let config = repo.path().join("factory.json");
    fs::write(&config, "{}")?;
    assert!(matches!(
        Registrations::deserialize(registration())?.bind(&config, &mut Registry::default()),
        Err(AgentError::Registration)
    ));
    let dir = tempfile::tempdir()?;
    std::os::unix::fs::symlink(config, dir.path().join("SKILL.md"))?;
    assert!(skill::load(dir.path()).is_err());
    Ok(())
}

#[test]
fn approved_graph_is_project_scoped_and_codex_gets_only_the_bridge() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let config = root.join("factory.json");
    fs::write(&config, "{}")?;
    fs::write(root.join("graph-server"), "fixture")?;
    let project = root.join("project");
    fs::create_dir(&project)?;
    let mut registry = Registry::default();
    Registrations::deserialize(registration())?.bind(&config, &mut registry)?;
    let request: super::Request =
        serde_json::from_value(json!({"server":"graph","tools":["query"]}))?;
    let allow: Allow = serde_json::from_value(json!({"mcp":request}))?;
    let resolve = |request: &super::Request, role, provider| {
        registry
            .extensions
            .resolve(&[], Some(request), Some(&allow), role, provider)
    };
    let effective = resolve(&request, Role::Implement, Provider::Codex)?;
    effective.verify_project(&project)?;
    assert!(effective.verify_project(root).is_err());
    assert_eq!(effective.plan()["mcp"]["tools"], json!(["query"]));
    assert!(matches!(
        resolve(&request, Role::Review, Provider::Claude),
        Err(AgentError::Broker(_))
    ));
    let extra = super::Request {
        server: "graph".into(),
        tools: vec!["query".into(), "search".into()],
    };
    assert!(
        resolve(&extra, Role::Implement, Provider::Codex)
            .err()
            .unwrap()
            .to_string()
            .contains("search")
    );
    let mut call = crate::codex::Codex::default().prepare_probed(
        &Request {
            role: Role::Implement,
            checkout: &project,
            prompt: "Trace callers",
        },
        None,
        false,
    )?;
    crate::codex::add_broker(&mut call.command, &root.join("socket"), &request.tools)?;
    let args = call
        .command
        .get_args()
        .map(|a| a.to_str().unwrap())
        .collect::<Vec<_>>();
    assert!(args.contains(&"--ignore-user-config") && args.contains(&"--strict-config"));
    assert!(!args.contains(&"--trust"));
    let config = args.iter().find(|a| a.starts_with("mcp_servers=")).unwrap();
    assert!(!config.contains("graph-server"));
    let settings: Value = toml::from_str(config)?;
    assert_eq!(settings["mcp_servers"].as_object().unwrap().len(), 1);
    let broker = &settings["mcp_servers"]["factory"];
    assert_eq!(broker["enabled_tools"], json!(["query"]));
    assert_eq!(broker["args"][1], "bridge");
    assert_eq!(broker["required"], true);
    Ok(())
}

#[test]
fn example_plan_matches_the_pinned_graph_catalogue() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join("project"))?;
    fs::create_dir(root.join("bin"))?;
    fs::write(root.join("bin/code-graph"), "never run in preview")?;
    let file = root.join("factory.json");
    let config = include_bytes!("../../docs/code-graph/factory.json");
    fs::write(&file, config)?;
    let config: Value = serde_json::from_slice(config)?;
    let mut registry = Registry::default();
    Registrations::deserialize(&config["extensions"])?.bind(&file, &mut registry)?;
    let mut agent: Import = serde_json::from_value(config["agents"][0].clone())?;
    agent.path = root.join(agent.path);
    fs::write(
        &agent.path,
        include_bytes!("../../docs/code-graph/agent.json"),
    )?;
    let bytes = include_bytes!("../../docs/code-graph/policy.json");
    let mut policy = Policy::decode(bytes)?;
    policy.resolve_with_agents(&registry, &[agent])?;
    policy.verify_extensions(&root.join("project"))?;
    let plan = serde_json::to_value(policy.plan())?;
    let graph = &plan["extensions"]["implement"]["mcp"];
    assert_eq!(graph["tools"], json!(["lookup_symbol"]));
    assert_eq!(
        graph["tools_sha256"],
        tools_hash(include_bytes!("../../docs/code-graph/tools.json"))?
    );
    assert!(policy.extension_digest()?.is_some());
    assert!(!plan.to_string().contains("bin/code-graph"));
    Ok(())
}
