//! Gate and review repairs share one guard for tests added since the approved base.
//! The normal assessments and their review receipts stay unchanged.

use super::{
    Assessment, BTreeMap, BTreeSet, CheckChangesError, Kind, Path, PathBuf, Revision, Severity,
    definitions, function_keyword, git, inspect_changes, kind, source_kind, test_path,
};

#[cfg(test)]
mod tests;

pub(crate) fn assess_repair_tests(
    root: &Path,
    base: &Revision,
    parent: &Revision,
    tested: &Revision,
    total: &Assessment,
    protected: &BTreeSet<PathBuf>,
) -> Result<(Assessment, BTreeSet<PathBuf>), CheckChangesError> {
    let mut candidates = BTreeMap::new();
    let mut removed = BTreeSet::new();
    let mut complete = true;
    let mut remember = |status: &str, old: &str, new: &str, before: &str, after: &str| {
        if status != "A"
            && let Some(language) = source_kind(old)
        {
            let Some(tokens) = definitions::code(language, before) else {
                complete = false;
                return;
            };
            let mut names = functions(language, &tokens);
            if let Some(current) = source_kind(new)
                && let Some(code) = definitions::code(current, after)
            {
                let remaining = functions(current, &code);
                names.retain(|name| !remaining.contains(name));
            }
            removed.extend(names);
        }
    };
    let repair = inspect_changes(root, parent, tested, |status, old, new, before, after| {
        remember(status, old, new, before, after);
        let path = Path::new(new);
        if status == "M"
            && !protected.contains(path)
            && let Some(language) = test_language(path)
            && let Some(added) = correction(language, before, after)
        {
            candidates.insert(path.to_owned(), added);
        }
    })?;
    let mut corrected = BTreeSet::new();
    if candidates.is_empty() {
        return Ok((repair, corrected));
    }
    // A function may disappear a round before it reappears in a test.
    // The last step was already inspected with the correction candidates.
    let history = git::text(
        root,
        &[
            "--no-replace-objects",
            "rev-list",
            "--reverse",
            &format!("{}..{}", base.as_str(), tested.as_str()),
        ],
    )?;
    let mut previous = base.clone();
    for id in history.lines().take_while(|&id| id != tested.as_str()) {
        let revision: Revision = id
            .to_owned()
            .try_into()
            .map_err(|_| CheckChangesError::Change)?;
        inspect_changes(root, &previous, &revision, &mut remember)?;
        previous = revision;
    }
    // Git can report a rename as a deletion and an unrelated modification.
    // Never let a missing base check become editable under another name.
    if complete
        && previous == *parent
        && total
            .protected_paths()
            .all(|path| entry(root, tested, path).is_ok_and(|row| !row.is_empty()))
    {
        for (path, added) in candidates {
            if added.is_disjoint(&removed)
                && !repair
                    .findings
                    .iter()
                    .chain(&total.findings)
                    .any(|finding| {
                        finding.severity != Severity::Nit && finding.file.as_ref() == Some(&path)
                    })
                && same_file(root, base, parent, tested, &path).unwrap_or(false)
            {
                corrected.insert(path);
            }
        }
    }
    Ok((repair, corrected))
}

fn test_language(path: &Path) -> Option<Kind> {
    if !test_path(path)
        || path.components().any(|part| {
            matches!(
                part.as_os_str().to_str(),
                Some("fixtures" | "fixture" | "__fixtures__")
            )
        })
    {
        return None;
    }
    kind(path).filter(|language| matches!(language, Kind::Rust | Kind::TypeScript | Kind::Php))
}

fn entry(root: &Path, revision: &Revision, path: &Path) -> Result<String, CheckChangesError> {
    // git::text uses --literal-pathspecs, including for names containing brackets.
    let path = path.to_str().ok_or(CheckChangesError::Change)?;
    Ok(git::text(
        root,
        &[
            "--no-replace-objects",
            "ls-tree",
            "-z",
            revision.as_str(),
            "--",
            path,
        ],
    )?)
}

pub(crate) fn in_revision(
    root: &Path,
    revision: &Revision,
    path: &Path,
) -> Result<bool, CheckChangesError> {
    Ok(!entry(root, revision, path)?.is_empty())
}

fn same_file(
    root: &Path,
    base: &Revision,
    parent: &Revision,
    tested: &Revision,
    path: &Path,
) -> Result<bool, CheckChangesError> {
    if in_revision(root, base, path)? {
        return Ok(false);
    }
    let old = entry(root, parent, path)?;
    let new = entry(root, tested, path)?;
    Ok(["100644 blob ", "100755 blob "]
        .into_iter()
        .any(|mode| old.starts_with(mode) && new.starts_with(mode)))
}

fn functions(language: Kind, tokens: &[&str]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (index, &keyword) in tokens.iter().enumerate() {
        // Include variable bindings for TypeScript arrow functions.
        if keyword == function_keyword(language)
            || (language == Kind::TypeScript && matches!(keyword, "const" | "let" | "var"))
        {
            let tail = &tokens[index + 1..];
            if let ["*" | "&", name, ..] | [name, ..] = tail
                && *name != "("
            {
                names.insert((*name).to_owned());
            }
        }
    }
    names
}

// Count each pattern separately. Removing one bypass must not hide another.
// Tokens keep comments, whitespace and literals from disguising a match.
const RISKS: &[&[&str]] = &[
    &["cfg"],
    &["cfg_attr"],
    &["macro_rules"],
    &["#", "!", "["],
    &["should_panic"],
    &["#", "[", "ignore"],
    &[".", "skip"],
    &[".", "only"],
    &[".", "todo"],
    &[".", "toBeTruthy"],
    &[".", "toBeDefined"],
    &[".", "skipIf"],
    &[".", "runIf"],
    &["xit"],
    &["xtest"],
    &["xdescribe"],
    &["fit"],
    &["fdescribe"],
    &["markTestSkipped"],
    &["markTestIncomplete"],
    &["if", "false"],
    &["if", "(", "false"],
    &["return"],
    &["exit"],
    &["die"],
    &["abort", "("],
    &["assert", "!", "(", "true"],
    &["assert", "(", "true"],
    &["expect", "(", "true"],
    &["assertTrue", "(", "true"],
    &["assertFalse", "(", "false"],
    &["assert_eq", "!", "(", "$same", ",", "$same"],
    &["assert", "!", "(", "$same", "=", "=", "$same"],
    &["assertEquals", "(", "$same", ",", "$same"],
    &["assertSame", "(", "$same", ",", "$same"],
];

fn occurrences(tokens: &[&str], pattern: &[&str]) -> usize {
    // In an equality check, both operands must be the same single token.
    if let Some(split) = pattern.iter().position(|&word| word == "$same") {
        let last = pattern.len() - 1;
        return tokens
            .windows(pattern.len() + 1)
            .filter(|window| {
                matches!(window[pattern.len()], ")" | ",")
                    && window[..split] == pattern[..split]
                    && window[split] == window[last]
                    && window[split + 1..last] == pattern[split + 1..last]
            })
            .count();
    }
    tokens
        .windows(pattern.len())
        .filter(|&window| window == pattern)
        .count()
}

fn correction(language: Kind, before: &str, after: &str) -> Option<BTreeSet<String>> {
    let old = definitions::code(language, before)?;
    let new = definitions::code(language, after)?;
    let previous = checks(language, &old)?;
    let current = checks(language, &new)?;
    if !previous
        .keys()
        .any(|key| matches!(key, Check::Test(_) | Check::Module(_)))
        || previous
            .iter()
            .any(|(name, count)| current.get(name).is_none_or(|n| n < count))
    {
        return None;
    }
    if RISKS
        .iter()
        .any(|pattern| occurrences(&new, pattern) > occurrences(&old, pattern))
    {
        return None;
    }
    let original = functions(language, &old);
    let mut added = functions(language, &new);
    added.retain(|name| !original.contains(name));
    Some(added)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Check<'a> {
    Test(&'a str),
    Module(&'a str),
    Assertion,
    Exact,
}

// Keep duplicate declarations, including identically named tests in different suites.
fn checks<'a>(language: Kind, tokens: &[&'a str]) -> Option<BTreeMap<Check<'a>, usize>> {
    let mut counts = BTreeMap::new();
    let mut annotated = false;
    for (index, &token) in tokens.iter().enumerate() {
        let tail = &tokens[index..];
        if matches!(
            (language, tail),
            (
                Kind::Rust,
                ["assert_eq" | "assert_ne", "!", "(" | "{" | "[", ..]
            ) | (
                Kind::TypeScript,
                [".", "toBe" | "toEqual" | "toStrictEqual", "(", ..]
            ) | (Kind::Php, ["assertSame" | "assertEquals", "(", ..])
        ) {
            *counts.entry(Check::Exact).or_insert(0) += 1;
        }
        let key = match language {
            Kind::Rust => match tail {
                ["#", "[", "test", "]", ..] | ["#", "[", _, ":", ":", "test", ..] => {
                    if annotated {
                        return None;
                    }
                    annotated = true;
                    continue;
                }
                ["fn", name, ..] if annotated => {
                    annotated = false;
                    Check::Test(name)
                }
                ["mod", name, ";", ..] => Check::Module(name),
                [
                    "assert" | "assert_eq" | "assert_ne",
                    "!",
                    "(" | "{" | "[",
                    ..,
                ] => Check::Assertion,
                _ => continue,
            },
            Kind::TypeScript => match tail {
                ["it" | "test", "(", name, ",", ..] if name.starts_with(['\'', '"', '`']) => {
                    Check::Test(name.get(1..name.len().checked_sub(1)?)?)
                }
                ["it" | "test", "(" | ".", ..] => return None,
                ["expect", "(", ..] => Check::Assertion,
                _ => continue,
            },
            Kind::Php => match tail {
                ["#", "[", "Test", "]", ..] | ["@test", ..] => {
                    annotated = true;
                    continue;
                }
                ["function", name, ..] if annotated || name.starts_with("test") => {
                    annotated = false;
                    Check::Test(name)
                }
                [_, "(", ..] if token.starts_with("assert") || token == "expect" => {
                    Check::Assertion
                }
                _ => continue,
            },
            Kind::Snapshot | Kind::Configuration => return None,
        };
        *counts.entry(key).or_insert(0) += 1;
    }
    (!annotated).then_some(counts)
}
