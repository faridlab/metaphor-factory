//! Commands copied into tracker comments and local views.
use std::path::Path;
use std::sync::OnceLock;

static CONFIG: OnceLock<String> = OnceLock::new();

/// Remember the spelling used by the caller, including relative directories.
pub fn set_config(path: &Path) {
    if let Some(value) = path
        .to_str()
        .filter(|v| *v != "factory.json" && single_line(v))
    {
        let _ = CONFIG.set(quote(value));
    }
}

fn single_line(value: &str) -> bool {
    !value
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

/// Quote a single POSIX shell argument.
#[must_use]
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(crate) fn factory(args: &str) -> String {
    match CONFIG.get() {
        Some(config) => format!("metaphor-factory --config {config} {args}"),
        None => format!("metaphor-factory {args}"),
    }
}

#[cfg(test)]
#[test]
fn relative_config_keeps_spaces_and_quotes() {
    assert_eq!(quote("local dir/it's.json"), "'local dir/it'\\''s.json'");
    assert!(!single_line("bad\npath"));
}
