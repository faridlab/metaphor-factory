//! Accept a small, literal subset of repository commands. Never evaluate shell syntax.

use std::path::Path;

use serde_json::{Value, json};

use super::Discovery;
use crate::secret_scan::Scanner;

fn simple(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
}

fn plain(command: &str) -> Option<Vec<&str>> {
    if !command
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" ./_+-:=,@".contains(&b))
        || Scanner::default().check("command", command).is_err()
    {
        return None;
    }
    let words: Vec<_> = command.split_ascii_whitespace().collect();
    let program = *words.first()?;
    let shells = [
        "sh",
        "bash",
        "zsh",
        "dash",
        "fish",
        "ksh",
        "pwsh",
        "powershell",
        "cmd",
        "env",
        "eval",
        "exec",
        "source",
    ];
    if program == "."
        || program.starts_with(['-', '@'])
        || program.contains(['=', ':'])
        || words
            .iter()
            .any(|word| shells.contains(&word.rsplit('/').next().unwrap_or_default()))
    {
        return None;
    }
    Some(words)
}

fn quality_script(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let mut parts = lower.split([':', '-', '_', '.']);
    let prefix = parts.next().unwrap_or_default();
    if !simple(name)
        || parts.any(|part| {
            matches!(
                part,
                "publish" | "deploy" | "release" | "install" | "format" | "fix" | "write"
            )
        })
    {
        return false;
    }
    [
        "test",
        "tests",
        "lint",
        "check",
        "checks",
        "typecheck",
        "type",
        "build",
        "validate",
        "verify",
        "analyse",
        "analyze",
        "phpstan",
        "phpunit",
        "ci",
        "qa",
        "unit",
        "e2e",
    ]
    .contains(&prefix)
}

fn check_script(path: &str) -> bool {
    let path = Path::new(path);
    path.is_relative()
        && !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        && path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(quality_script)
}

// Apply the same allow rule to workflow steps, script bodies and lifecycle hooks.
// Package manager invocations are proposed only by the manifest reader.
fn check_command(words: &[&str]) -> bool {
    let Some((&program, args)) = words.split_first() else {
        return false;
    };
    if args.iter().any(|arg| {
        matches!(
            arg.split('=').next().unwrap_or_default(),
            "--fix"
                | "--write"
                | "--apply"
                | "--unsafe-fixes"
                | "--fix-only"
                | "--update-snapshots"
                | "--updateSnapshot"
                | "-u"
        )
    }) {
        return false;
    }
    match words {
        ["cargo", "check" | "test" | "clippy", ..]
        | ["cargo", "deny", "check", ..]
        | ["cargo", "nextest", "run", ..]
        | ["ruff", "check", ..]
        | ["go", "test" | "vet", ..]
        | ["flutter" | "dart", "test" | "analyze", ..]
        | [
            "python" | "python3",
            "-m",
            "pytest" | "unittest" | "mypy" | "flake8",
            ..,
        ]
        | ["node", "--test", ..]
        | ["php", "artisan", "test", ..]
        | [
            "pytest" | "jest" | "vitest" | "mocha" | "eslint" | "stylelint" | "mypy" | "flake8"
            | "pylint" | "phpunit" | "vendor/bin/phpunit" | "phpstan" | "vendor/bin/phpstan"
            | "pest" | "vendor/bin/pest" | "shellcheck",
            ..,
        ] => true,
        ["cargo", "fmt", ..] | ["ruff", "format", ..] | ["prettier" | "black" | "rustfmt", ..] => {
            args.contains(&"--check")
        }
        ["tsc", ..] => args.contains(&"--noEmit"),
        ["make", target] => quality_script(target),
        ["node" | "python" | "python3" | "php", script, ..] => check_script(script),
        _ => program.contains('/') && check_script(program),
    }
}

fn script_words(value: &Value, npm: bool) -> Option<Vec<&str>> {
    let values = match value {
        Value::Array(items) if !npm && !items.is_empty() => items.as_slice(),
        _ => std::slice::from_ref(value),
    };
    let mut words = Vec::new();
    for item in values {
        let command = item.as_str()?;
        let command = if !npm && command.starts_with("@php ") {
            &command[1..]
        } else {
            command
        };
        let args = plain(command)?;
        if !check_command(&args) {
            return None;
        }
        words.extend(args);
    }
    Some(words)
}

impl Discovery {
    pub(super) fn manifest(&mut self, file: &str, text: &str, npm: bool) {
        self.kinds.insert(if npm { "javascript" } else { "php" });
        let Ok(data) = serde_json::from_str::<Value>(text) else {
            self.notes
                .push(json!({"file":file, "reason":"Invalid JSON. Check scripts manually."}));
            return;
        };
        if npm {
            for key in ["dependencies", "devDependencies", "peerDependencies"] {
                for (package, kind) in [
                    ("react", "react"),
                    ("react-native", "mobile"),
                    ("backbone", "backbone"),
                ] {
                    if data[key].get(package).is_some() {
                        self.kinds.insert(kind);
                    }
                }
            }
        }
        let Some(scripts) = data["scripts"].as_object() else {
            return;
        };
        let dir = file.rsplit_once('/').map_or("", |(dir, _)| dir);
        for (name, script) in scripts {
            if !simple(name)
                || name.starts_with(['-', '.'])
                || Scanner::default().check("script", name).is_err()
            {
                self.skip(file, "scripts", "Unsafe script name");
                continue;
            }
            let key = format!("scripts.{name}");
            let mut commands = script_words(script, npm);
            if npm {
                for prefix in ["pre", "post"] {
                    if let Some(hook) = scripts.get(&format!("{prefix}{name}")) {
                        commands = commands
                            .zip(script_words(hook, npm))
                            .map(|(mut main, hook)| {
                                main.extend(hook);
                                main
                            });
                    }
                }
            }
            let Some(commands) = commands else {
                self.skip(file, &key, "Needs a shell or unsupported script syntax");
                continue;
            };
            if !quality_script(name) {
                self.skip(file, &key, "Not a recognized check name");
                continue;
            }
            self.protect(dir, commands.into_iter());
            let mut words = if npm { vec!["npm"] } else { vec!["composer"] };
            if !dir.is_empty() {
                if npm {
                    words.extend(["--prefix", dir]);
                } else {
                    words.extend(["--working-dir", dir]);
                }
            }
            words.extend([if npm { "run" } else { "run-script" }, name]);
            self.gate(file, &key, &words);
        }
    }

    // Only read direct run keys on list items under jobs.<job>.steps.
    // A nested example, an expression or a block scalar is not a command.
    pub(super) fn workflow(&mut self, file: &str, text: &str) {
        let mut parents = Vec::<(usize, &str)>::new();
        let mut step = None;
        let mut runs = Vec::new();
        let mut unsupported = false;
        let defaults = text
            .lines()
            .any(|line| line.trim_start().starts_with("defaults:"));
        for (line_no, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = line.len() - trimmed.len();
            if step.is_some_and(|level| indent <= level) {
                self.workflow_step(file, &runs, unsupported || defaults);
                runs.clear();
                unsupported = false;
                step = None;
            }
            while parents.last().is_some_and(|&(level, key)| {
                level > indent
                    || (level == indent && !(key == "steps:" && trimmed.starts_with("- ")))
            }) {
                parents.pop();
            }
            let field = if let Some(level) = step {
                if indent != level + 2 {
                    if !runs.is_empty() {
                        unsupported = true;
                    }
                    continue;
                }
                trimmed
            } else if matches!(parents.as_slice(), [(0, "jobs:"), (_, _), (_, "steps:")])
                && let Some(field) = trimmed.strip_prefix("- ")
            {
                step = Some(indent);
                field
            } else {
                parents.push((indent, trimmed.trim_end()));
                continue;
            };
            if let Some(command) = field.strip_prefix("run: ") {
                let command = command.trim();
                let unquoted = ['\'', '"']
                    .into_iter()
                    .find_map(|quote| command.strip_prefix(quote)?.strip_suffix(quote));
                runs.push((line_no + 1, unquoted.unwrap_or(command)));
            } else if field.starts_with("shell:") || field.starts_with("working-directory:") {
                unsupported = true;
            }
        }
        self.workflow_step(file, &runs, unsupported || defaults);
    }

    fn workflow_step(&mut self, file: &str, runs: &[(usize, &str)], unsupported: bool) {
        for &(line, command) in runs {
            let key = format!("run:{line}");
            if !unsupported
                && runs.len() == 1
                && let Some(words) = plain(command)
            {
                if !check_command(&words) {
                    self.skip(file, &key, "Not a recognized check");
                    continue;
                }
                self.protect("", words.iter().copied());
                self.gate(file, &key, &words);
            } else {
                self.skip(file, &key, "Needs a shell or unsupported workflow settings");
            }
        }
    }
}
