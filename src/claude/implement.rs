//! File edits through Claude Code's restricted tools. No command runner.

use serde_json::Value;

pub(super) fn supported(help: &str) -> bool {
    let words: Vec<_> = help.split_whitespace().collect();
    let Some(start) = words
        .iter()
        .position(|&word| word == "--permission-prompts")
    else {
        return false;
    };
    // The description names other flags with punctuation ("--print:") before
    // the choices. Only a bare flag starts the next option.
    let bare_flag = |word: &str| {
        word.starts_with("--") && word.bytes().all(|c| c == b'-' || c.is_ascii_lowercase())
    };
    super::supports_restrictions(help)
        && ["--model", "--effort"]
            .iter()
            .all(|flag| words.contains(flag))
        && help.contains("acceptEdits")
        && words[start..]
            .iter()
            .skip(1)
            .take_while(|word| !bare_flag(word))
            .any(|word| word.trim_matches(|c: char| !c.is_alphanumeric()) == "none")
}

pub(super) fn configure(command: &mut std::process::Command, preflight: bool) {
    command.args([
        "--restricted",
        "--safe-mode",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--tools",
        if preflight {
            ""
        } else {
            "Read,Grep,Glob,Edit,Write"
        },
        "--permission-mode",
        if preflight { "dontAsk" } else { "acceptEdits" },
        "--permission-prompts",
        "none",
        "--disable-slash-commands",
        "--no-chrome",
    ]);
}

fn allowed(name: &Value) -> bool {
    matches!(
        name.as_str(),
        Some("Read" | "Grep" | "Glob" | "Edit" | "Write")
    )
}

fn valid_start(event: &Value) -> bool {
    event["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().all(allowed))
        && event["mcp_servers"].as_array().is_some_and(Vec::is_empty)
        && matches!(
            event["permissionMode"].as_str(),
            Some("acceptEdits" | "dontAsk")
        )
        && ["slash_commands", "skills", "additional_directories"]
            .iter()
            .all(|&key| {
                event
                    .get(key)
                    .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty))
            })
        && event.get("plugins").is_none_or(|value| {
            value
                .as_array()
                .is_some_and(|plugins| plugins.iter().all(|plugin| plugin["path"] == "builtin"))
        })
}

fn valid_block(block: &Value) -> bool {
    block["type"] != "tool_use" || allowed(&block["name"])
}

pub(super) fn check(event: &Value) -> Result<(), super::ProviderError> {
    let valid = match event["type"].as_str() {
        Some("system") if event["subtype"] == "init" => valid_start(event),
        Some("assistant") => event["message"]["content"]
            .as_array()
            .is_none_or(|blocks| blocks.iter().all(valid_block)),
        Some("stream_event") => valid_block(&event["event"]["content_block"]),
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(super::ProviderError::ToolBoundary)
    }
}
