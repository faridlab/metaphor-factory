//! Commands copied into tracker comments and local views.
use std::path::Path;
use std::sync::OnceLock;

/// A diagnostic must be safe even when the caller has stopped reading stderr.
pub fn diagnostic(message: String) {
    use std::io::Write as _;
    let (sent, done) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let _ = writeln!(std::io::stderr(), "{message}");
            let _ = sent.send(());
        })
        .is_ok()
    {
        let _ = done.recv_timeout(std::time::Duration::from_millis(100));
    }
}

static CONFIG: OnceLock<String> = OnceLock::new();

/// Remember the spelling used by the caller, including relative directories.
pub fn set_config(path: &Path) {
    if let Some(value) = path
        .to_str()
        .filter(|v| *v != "factory.json" && single_line(v))
    {
        let _ = CONFIG.set(value.to_owned());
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
    command(args, false)
}

pub(crate) fn tracker(args: &str) -> String {
    command(args, true)
}

fn private_path(path: &str) -> bool {
    path.starts_with(['/', '~'])
        || path
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
        || path.split('/').any(|component| component == "..")
}

// Check free text separately from generated commands. Relative project files
// and ordinary web links can be useful in a question or approval.
pub(crate) fn public_text(text: &str) -> bool {
    !text
        .split(|c: char| c.is_whitespace() || "([<={*;|\"'`,".contains(c))
        .any(|word| {
            word != "/"
                && (private_path(word)
                    || word.contains(":/")
                        && !word.starts_with("https://")
                        && !word.starts_with("http://"))
        })
}

pub(crate) fn public_field(text: &str) -> &str {
    if public_text(text) {
        text
    } else {
        "[local detail withheld]"
    }
}

fn command(args: &str, shared: bool) -> String {
    match CONFIG.get() {
        Some(config) if shared && private_path(config) => {
            format!("metaphor-factory --config \"$FACTORY_CONFIG\" {args}")
        }
        Some(config) => format!("metaphor-factory --config {} {args}", quote(config)),
        None => format!("metaphor-factory {args}"),
    }
}

#[cfg(test)]
#[test]
fn relative_config_keeps_spaces_and_quotes() {
    assert_eq!(quote("local dir/it's.json"), "'local dir/it'\\''s.json'");
    assert!(!single_line("bad\npath"));
}

#[test]
fn private_paths_stay_local() {
    for path in [
        "/home/private-marker/config",
        "~user/settings",
        "file:///tmp/settings",
        "sub/../settings",
        "../settings",
    ] {
        assert!(private_path(path));
    }
    assert!(!private_path("team config/settings.json"));
    assert!(!private_path("team..name/settings.json"));
    assert!(!public_text(
        "A change was found in /home/private-marker/file."
    ));
    assert!(!public_text("Use file:///tmp/private-marker"));
    assert!(!public_text("Location:/home/private-marker"));
    assert!(public_text("Change src/example.rs and tests/example.rs."));
    assert!(public_text(
        "See https://example.org/help for input / output."
    ));
}
