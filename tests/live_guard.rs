//! Every test that can reach a signed-in provider must ask for an explicit variable first.

use anyhow::{Result, ensure};
use std::fs;
use std::path::{Path, PathBuf};

fn sources(dir: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            sources(&path, found)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
    Ok(())
}

/// Return the names of live tests and of those without a guard.
fn inspect(text: &str) -> (Vec<String>, Vec<String>) {
    let (mut live, mut open) = (Vec::new(), Vec::new());
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    for (at, reason) in lines.iter().enumerate() {
        if !reason.starts_with("#[ignore") {
            continue;
        }
        let Some((start, name)) = lines.iter().enumerate().skip(at).find_map(|(line, text)| {
            let name = text.strip_prefix("fn ")?.split('(').next()?;
            Some((line, name))
        }) else {
            continue;
        };
        let marked = ["authenticated", "signed-in", "live"]
            .iter()
            .any(|word| reason.contains(word));
        if !marked && !name.starts_with("live_") {
            continue;
        }
        live.push(name.to_owned());
        let guarded = lines[start + 1..]
            .iter()
            .filter(|line| !line.is_empty() && !line.starts_with("use ") && !line.starts_with("//"))
            .take(3)
            .any(|line| {
                line.contains(&format!("live::requested(\"{name}\")?"))
                    || line.contains("= enabled()?")
                    || line.contains("std::env::var(\"FACTORY_")
            });
        if !guarded {
            open.push(name.to_owned());
        }
    }
    (live, open)
}

#[test]
fn live_tests_need_an_explicit_request() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files)?;
    sources(&root.join("tests"), &mut files)?;
    let mut count = 0;
    for path in files {
        let (live, open) = inspect(&fs::read_to_string(&path)?);
        count += live.len();
        ensure!(open.is_empty(), "{}: no guard in {open:?}", path.display());
    }
    ensure!(count >= 10, "found only {count} live tests");
    Ok(())
}

#[test]
fn a_live_test_without_a_guard_is_found() {
    let text = |body: &str| {
        format!(
            "#[test]\n#[{} = \"requires authenticated Codex\"]\nfn sample() {{\n{body}\n}}",
            "ignore"
        )
    };
    assert_eq!(inspect(&text("run();")).1, ["sample"]);
    assert_eq!(inspect(&text("live::requested(\"other\")?;")).1, ["sample"]);
    assert_eq!(
        inspect(&text("live::requested(\"sample\")?;")),
        (vec!["sample".to_owned()], Vec::new())
    );
}
