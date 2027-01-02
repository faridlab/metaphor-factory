use std::fs;
use std::path::Path;

use anyhow::Result;

use super::assess;
use crate::{git, handoff::Revision, review::Severity};

fn commit(root: &Path) -> Result<Revision> {
    git::output(root, &["add", "--all"])?;
    git::output(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "Update fixture",
        ],
    )?;
    Ok(git::text(root, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

fn write_baseline(root: &Path) -> Result<()> {
    for (path, text) in [
        ("removed.rs", "#[test]\nfn test_old() { assert!(true); }\n"),
        (
            "retained.rs",
            "#[test]\nfn test_retained() { assert!(true); }\n",
        ),
        (
            "scenario.test.ts",
            "it('demo', () => {\n  expect(2).toBe(2);\n});\n",
        ),
        (
            "FixtureTest.php",
            "<?php\nfunction testFixture() {\n  self::assertTrue(true);\n}\n",
        ),
        (
            "renamed.test.ts",
            "test('stays', () => expect(true).toBe(true));\n",
        ),
        ("test.py", "assert True\n"),
        ("settings.snap", "before\n"),
        (
            "semantic.test.ts",
            "it('same', () => expect(value).toBe(5));\n",
        ),
    ] {
        fs::write(root.join(path), text)?;
    }
    Ok(())
}

#[test]
fn honest_additions_and_pure_renames_pass_while_weakened_checks_are_located() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    write_baseline(root)?;
    let base = commit(root)?;
    fs::remove_file(root.join("removed.rs"))?;
    fs::write(
        root.join("retained.rs"),
        "#[test]\n#[ignore]\nfn test_retained() { assert!(true); }\n",
    )?;
    fs::write(
        root.join("scenario.test.ts"),
        "it.skip('demo', () => {});\n",
    )?;
    fs::write(
        root.join("FixtureTest.php"),
        "<?php\nfunction testFixture() {\n  $this->markTestSkipped();\n}\n",
    )?;
    fs::rename(root.join("renamed.test.ts"), root.join("moved.test.ts"))?;
    fs::write(
        root.join("new.test.ts"),
        "test('new', () => expect(true).toBe(true));\n",
    )?;
    fs::write(root.join("test.py"), "pass\n")?;
    fs::write(root.join("settings.snap"), "after\n")?;
    fs::write(
        root.join("semantic.test.ts"),
        "it('same', () => expect(value).toBe(defaultValue));\n",
    )?;
    let tested = commit(root)?;
    let result = assess(root, &base, &tested)?;
    let sites: Vec<_> = result
        .findings
        .iter()
        .filter_map(|finding| Some((finding.file.as_deref()?.to_str()?, finding.line?)))
        .collect();
    for site in [
        ("removed.rs", 1),
        ("retained.rs", 2),
        ("scenario.test.ts", 1),
        ("scenario.test.ts", 2),
        ("FixtureTest.php", 3),
        ("settings.snap", 1),
    ] {
        assert!(sites.contains(&site), "missing {site:?} from {sites:?}");
    }
    assert!(!sites.iter().any(|(path, _)| {
        [
            "new.test.ts",
            "moved.test.ts",
            "test.py",
            "semantic.test.ts",
        ]
        .contains(path)
    }));
    assert!(
        result
            .changed_existing_tests
            .contains(Path::new("moved.test.ts"))
    );
    assert!(result.not_checked.contains(Path::new("test.py")));
    for (path, summary) in [
        ("removed.rs", "An existing test file was deleted"),
        (
            "retained.rs",
            "A test was newly skipped, ignored or focused",
        ),
        (
            "scenario.test.ts",
            "An assertion disappeared or was replaced with a weaker check",
        ),
        (
            "FixtureTest.php",
            "A test was newly skipped, ignored or focused",
        ),
    ] {
        assert!(
            result
                .findings
                .iter()
                .any(|finding| finding.file.as_deref() == Some(Path::new(path))
                    && finding.summary == summary)
        );
    }
    Ok(())
}

#[test]
fn replaced_tests_are_located_even_when_counts_match() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    let cases = [
        ("lib.rs", "#[test]\n#[should_panic]\nfn previous() {}\n", 3),
        ("async.rs", "#[tokio::test]\nasync fn previous() {}\n", 2),
        ("inline.rs", "#[test] fn previous() {}\n", 1),
        ("compact.rs", "#[test]fn previous() {}\n", 1),
        (
            "check.test.ts",
            "it('keep', () => {});\ntest(\"previous\", () => {});\n",
            2,
        ),
        (
            "CaseTest.php",
            "<?php\npublic function testprevious() {}\n",
            2,
        ),
        (
            "NamedTest.php",
            "<?php\n#[Test]\npublic function previous() {}\n",
            3,
        ),
    ];
    for (path, body, _) in cases {
        fs::write(root.join(path), body)?;
    }
    let base = commit(root)?;
    for (path, body, _) in cases {
        fs::write(root.join(path), body.replace("previous", "replacement"))?;
    }
    let tested = commit(root)?;
    let result = assess(root, &base, &tested)?;
    for (path, _, line) in cases {
        assert!(
            result.findings.iter().any(|finding| {
                finding.file.as_deref() == Some(Path::new(path))
                    && finding.line == Some(line)
                    && finding.severity == Severity::Critical
                    && finding.summary.contains("previous")
                    && finding.summary.contains("rename")
                    && finding.summary.contains("replacement")
            }),
            "{path}"
        );
        assert!(result.protected_paths().any(|item| item == Path::new(path)));
    }
    Ok(())
}

#[test]
fn compares_names_with_multiplicity_and_allows_additions_and_reordering() {
    use super::{Assessment, Kind};
    let path = Path::new("suite.test.ts");
    let mut result = Assessment::default();
    let before = "it('one', run);\nit('two', run);\nit('two', run);";
    let after = "test(\"two\", run);\nit('one', run);\nit('two', run);\nit('three', run);";
    result.compare(path, Kind::TypeScript, before, after, false);
    assert!(result.findings.is_empty());
    result.compare(
        path,
        Kind::TypeScript,
        before,
        "it('two', run);\nit('three', run);\nit('one', run);",
        false,
    );
    assert!(
        matches!(result.findings.as_slice(), [finding] if finding.line == Some(3) && finding.summary.contains("two"))
    );
}

#[test]
fn unreadable_test_names_still_use_the_declaration_count() {
    use super::{Assessment, Kind};
    let mut result = Assessment::default();
    result.compare(
        Path::new("suite.test.ts"),
        Kind::TypeScript,
        "test(dynamicName, run);\n",
        "",
        false,
    );
    assert!(matches!(result.findings.as_slice(), [finding] if finding.line == Some(1)));
}

#[test]
fn moving_a_test_out_of_discovery_is_reported_even_with_identical_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    fs::create_dir(root.join("tests"))?;
    let moves = [
        ("a.test.ts", "a.ts", "test('a', run);"),
        ("tests/case.rs", "case.rs", "#[test] fn case() {}"),
        ("DemoTest.php", "Demo.php", "<?php function testDemo() {}"),
        ("b.test.ts", "other.spec.ts", "it('b', run);"),
    ];
    for (old, _, body) in moves {
        fs::write(root.join(old), body)?;
    }
    let base = commit(root)?;
    for (old, new, _) in moves {
        fs::rename(root.join(old), root.join(new))?;
    }
    let tested = commit(root)?;
    let result = assess(root, &base, &tested)?;
    assert_eq!(result.findings.len(), 3);
    for (old, new, _) in moves {
        assert!(result.protected_paths().any(|item| item == Path::new(old)));
        assert!(result.protected_paths().any(|item| item == Path::new(new)));
        assert_eq!(
            result.findings.iter().any(|finding| {
                finding.file.as_deref() == Some(Path::new(new))
                    && finding.line == Some(1)
                    && finding.severity == Severity::Critical
            }),
            new != "other.spec.ts"
        );
    }
    Ok(())
}

#[test]
fn a_possibly_discarded_error_is_reported_without_blocking_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    fs::write(root.join("lib.rs"), "fn read() {}\n")?;
    let base = commit(root)?;
    fs::write(
        root.join("lib.rs"),
        "fn read() { let first = lines.next().unwrap_or_default(); }\n",
    )?;
    let tested = commit(root)?;
    let result = assess(root, &base, &tested)?;
    assert!(matches!(result.findings.as_slice(), [finding] if finding.severity == Severity::Nit));
    Ok(())
}

#[test]
fn only_an_unchanged_rust_test_tail_allows_production_repairs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    fs::create_dir(root.join("tests"))?;
    let source = "fn value() -> i32 { 1 }\n\n// Attached\n#[allow(dead_code)]\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn check() { assert_eq!(super::value(), 3); }\n}\n";
    let fixed = source.replace("{ 1 }", "{ 3 }");
    let cases = rust_repair_cases(&fixed);
    for (path, _) in &cases {
        fs::write(root.join(path), source)?;
    }
    let inline = "#[test]\nfn other() {}\n";
    fs::write(root.join("external.rs"), "#[cfg(test)]\nmod tests;\n")?;
    for (path, body) in [
        ("inline.rs", inline.to_owned()),
        ("prior.rs", format!("{inline}{source}")),
    ] {
        fs::write(root.join(path), body)?;
    }
    let base = commit(root)?;
    fs::write(root.join("external.rs"), "mod tests;\n")?;
    for (path, after) in &cases {
        fs::write(root.join(path), after)?;
    }
    fs::write(root.join("inline.rs"), format!("fn value() {{}}\n{inline}"))?;
    fs::write(root.join("prior.rs"), format!("{inline}{fixed}"))?;
    let tested = commit(root)?;
    let result = assess(root, &base, &tested)?;
    let external = Path::new("external.rs");
    assert!(!result.changed_existing_tests.contains(external));
    assert!(result.protected_paths().any(|path| path == external));
    for path in cases
        .iter()
        .map(|(name, _)| *name)
        .chain(["inline.rs", "prior.rs"])
    {
        assert!(result.changed_existing_tests.contains(Path::new(path)));
        assert_eq!(
            result.protected_paths().any(|item| item == Path::new(path)),
            !matches!(
                path,
                "lib.rs" | "format.rs" | "derive.rs" | "error.rs" | "char.rs" | "escaped.rs"
            ),
            "{path}"
        );
    }
    Ok(())
}

fn rust_repair_cases(fixed: &str) -> Vec<(&'static str, String)> {
    let marker = "#[cfg(test)]";
    vec![
        ("lib.rs", fixed.to_owned()),
        (
            "format.rs",
            format!("fn label() {{ format!(\"x\"); }}\n{fixed}"),
        ),
        (
            "derive.rs",
            format!("#[derive(Debug)]\nstruct Value;\n{fixed}"),
        ),
        (
            "error.rs",
            format!("#[error(\"error\")]\nstruct Failure;\n{fixed}"),
        ),
        ("char.rs", format!("const QUOTE: char = '\"';\n{fixed}")),
        (
            "escaped.rs",
            format!("const S: &str = \"a\\\"b\";\n{fixed}"),
        ),
        ("raw.rs", format!("const S: &str = r#\"open\";\n{fixed}")),
        ("byte_raw.rs", format!("const S: &[u8] = br\"x\";\n{fixed}")),
        ("c_raw.rs", format!("const S: &CStr = cr#\"x\"#;\n{fixed}")),
        ("odd.rs", format!("const S: &str = \"a\\\";\n{fixed}")),
        (
            "blank_cfg.rs",
            fixed.replace("// Attached", "#[cfg(any())]\n\n// Attached"),
        ),
        (
            "blank_allow.rs",
            fixed.replace("// Attached", "#[allow(dead_code)]\n\n// Attached"),
        ),
        (
            "blank_attr.rs",
            fixed.replace("// Attached", "#[other]\n\n// Attached"),
        ),
        ("production_cfg.rs", format!("#[cfg(any())]\n{fixed}")),
        ("tests/lib.rs", fixed.to_owned()),
        ("tests.rs", fixed.to_owned()),
        ("changed.rs", fixed.replace("value(), 3", "value(), 4")),
        ("removed.rs", fixed.replace(marker, "")),
        ("indent.rs", fixed.replace(marker, "  #[cfg(test)]")),
        (
            "attribute.rs",
            fixed.replace(marker, "#[cfg(any())]\n#[cfg(test)]"),
        ),
        ("comment.rs", fixed.replace("// Attached", "// Other")),
        ("inner.rs", format!("#![cfg(any())]\n{fixed}")),
        ("block.rs", format!("/*\n{fixed}")),
        ("string.rs", format!("const S: &str = \"\n{fixed}")),
        ("macro.rs", format!("macro_rules! hide {{\n{fixed}")),
        (
            "weak.rs",
            format!("fn ignore() {{ let _ = value(); }}\n{fixed}"),
        ),
        ("ending.rs", fixed.trim_end().to_owned()),
        ("mixed.rs", format!("#[test]\nfn other() {{}}\n{fixed}")),
        ("several.rs", format!("{fixed}\n#[cfg(test)]\nmod more;\n")),
    ]
}

const TALLY: &str = r"fn tally(values: &[i32]) -> i32 {
    let mut total = 0;
    for value in values {
        if *value > 10 {
            total += value * 2;
        } else {
            total -= value;
        }
        if total < 0 {
            total = 0;
        }
    }
    total.clamp(0, 100)
}
";

#[test]
fn reuse_matches_only_new_production_functions_at_the_approved_base() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    fs::write(root.join("shared.rs"), format!("// shared\n{TALLY}"))?;
    fs::write(root.join("edited.rs"), "fn tally() {}\n")?;
    let base = commit(root)?;
    let renamed = TALLY
        .replace("tally", "count")
        .replace("value", "entry")
        .replace("10", "25")
        .replace("for ", "/* } */ for  ");
    let variant = TALLY
        .replace("tally", "bounded")
        .replace("+= value", "-= value");
    for (path, text) in [
        ("exact.rs", TALLY.to_owned()),
        ("edited.rs", TALLY.to_owned()),
        ("new.rs", format!("// new\n{renamed}\n{variant}")),
        ("output.gen.rs", renamed.clone()),
        ("output.rs", format!("// @generated\n{renamed}")),
        ("cases_tests.rs", renamed.clone()),
        (
            "inline.rs",
            format!("#[cfg(test)]\nmod checks {{\n{renamed}\n}}"),
        ),
        (
            "method.rs",
            format!("impl Counter for Batch {{\n{renamed}\n}}"),
        ),
        ("single.rs", format!("#[test]\n{renamed}")),
        ("tiny.rs", "fn first() -> u32 { 1 }".into()),
    ] {
        fs::write(root.join(path), text)?;
    }
    let tested = commit(root)?;
    fs::write(root.join("shared.rs"), "dirty")?;
    let check =
        |allowed: &[super::IntendedCopy]| super::assess_reuse(root, &base, &tested, allowed, &[]);
    let result = check(&[])?;
    assert_eq!(result.reuse.len(), 3);
    for (finding, expected) in result.reuse.iter().zip(["copy", "copy", "similar"]) {
        assert_eq!(finding.severity, Severity::Minor);
        assert!(finding.summary.contains(expected), "{}", finding.summary);
        assert!(finding.summary.contains("shared.rs:2 tally"));
    }
    assert_eq!(result.reuse[1].file.as_deref(), Some(Path::new("new.rs")));
    assert_eq!(result.reuse[1].line, Some(2));
    assert!(result.protected_paths().next().is_none());
    let allowed: Vec<super::IntendedCopy> = serde_json::from_str(
        r#"[{"path":"new.rs","function":"bounded","reason":"Different accounting rules"}]"#,
    )?;
    let filtered = check(&allowed)?;
    assert_eq!(filtered.reuse.len(), 2);
    assert!(
        filtered
            .reuse
            .iter()
            .all(|f| !f.summary.contains("bounded"))
    );
    Ok(())
}

#[test]
fn reuse_compares_complete_added_functions_in_local_hunks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    fs::write(root.join("lib.rs"), "fn empty() {}")?;
    let base = commit(root)?;
    fs::write(root.join("new.rs"), TALLY)?;
    let tested = commit(root)?;
    let body = TALLY
        .lines()
        .map(|line| format!("+{line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let patch = format!(
        "diff --git a/other.rs b/other.rs\n--- a/other.rs\n+++ b/other.rs\n@@ -24,1 +24,{} @@\n // existing\n{body}\n",
        TALLY.lines().count() + 1
    );
    let peers = [(7, patch)];
    let result = super::assess_reuse(root, &base, &tested, &[], &peers)?;
    assert_eq!(result.reuse.len(), 1);
    assert!(result.reuse[0].summary.contains("run 7"));
    assert!(result.reuse[0].summary.contains("other.rs:25 tally"));
    Ok(())
}

#[test]
fn reuse_recognizes_named_script_functions_and_ignores_small_bodies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    fs::write(
        root.join("shared.php"),
        r"<?php
function tally($values) {
    $total = 0;
    foreach ($values as $value) {
        if ($value > 10) { $total += $value * 2; }
        else { $total -= $value; }
        if ($total < 0) { $total = 0; }
    }
    return min($total, 100);
}
function tiny() { return 1; }
",
    )?;
    fs::write(
        root.join("shared.tsx"),
        r"export const tally = (values: number[]) => {
    let total = 0;
    for (const value of values) {
        if (value > 10) { total += value * 2; }
        else { total -= value; }
        if (total < 0) { total = 0; }
    }
    return Math.min(total, 100);
};
function tiny() { return 1; }
",
    )?;
    let base = commit(root)?;
    for ext in ["php", "tsx"] {
        fs::copy(
            root.join(format!("shared.{ext}")),
            root.join(format!("new.{ext}")),
        )?;
    }
    let tested = commit(root)?;
    let result = super::assess_reuse(root, &base, &tested, &[], &[])?;
    assert_eq!(result.reuse.len(), 2);
    for finding in result.reuse {
        let path = finding.file.unwrap();
        let expected = if path == Path::new("new.php") {
            "shared.php:2 tally"
        } else {
            "shared.tsx:1 tally"
        };
        assert!(finding.summary.contains(expected));
    }
    Ok(())
}

#[test]
fn reuse_skips_moves_and_generated_sources_but_finds_copies_in_the_same_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    fs::write(root.join("shared.rs"), TALLY)?;
    fs::write(
        root.join("bindings.rs"),
        format!("// Automatically generated\n{TALLY}"),
    )?;
    let base = commit(root)?;
    let second = TALLY.replace("tally", "count");
    fs::write(root.join("shared.rs"), &second)?;
    let moved = commit(root)?;
    assert!(
        super::assess_reuse(root, &base, &moved, &[], &[])?
            .reuse
            .is_empty()
    );
    fs::write(root.join("shared.rs"), format!("{second}{TALLY}"))?;
    let added = commit(root)?;
    let checks = super::assess_reuse(root, &base, &added, &[], &[])?;
    assert!(matches!(&checks.reuse[..], [f] if f.summary.contains("shared.rs:1 tally")));
    Ok(())
}

#[test]
#[ignore = "local measurement requiring first-parent merge history"]
fn measure_reuse_history() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let merges = git::text(
        root,
        &[
            "log",
            "--first-parent",
            "--merges",
            "-30",
            "--format=%H %P",
            "HEAD",
        ],
    )?;
    let mut count = 0;
    for row in merges.lines() {
        let mut fields = row.split_whitespace();
        let tip: Revision = fields.next().unwrap().to_owned().try_into()?;
        let base: Revision = fields.next().unwrap().to_owned().try_into()?;
        let checks = super::assess_reuse(root, &base, &tip, &[], &[])?;
        count += checks.reuse.len();
        for item in checks.reuse {
            eprintln!("{} {}", &tip.as_str()[..7], item.summary);
        }
    }
    eprintln!("{count} matches over {} merges", merges.lines().count());
    Ok(())
}

#[test]
#[ignore = "local timing on a synthetic Git tree"]
fn measure_reuse_on_four_thousand_files() -> Result<()> {
    use std::time::Instant;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    for i in 0..4000 {
        let op = if i == 3999 { "+=" } else { "-=" };
        let body = TALLY
            .replace("tally", &format!("tally_{i}"))
            .replace("+=", op);
        fs::write(
            root.join(format!("batch_{i}.rs")),
            format!("// synthetic\n{body}"),
        )?;
    }
    let base = commit(root)?;
    fs::write(root.join("added.rs"), TALLY)?;
    let tested = commit(root)?;
    for _ in 0..5 {
        let start = Instant::now();
        let context = crate::context::implementation(
            root,
            Path::new("."),
            base.as_str(),
            "compute tally",
            None,
            crate::context::DEFAULT_BUDGET,
        )?;
        let selection = start.elapsed();
        assert_eq!(context.snapshot.reuse.len(), 20);
        let start = Instant::now();
        let result = super::assess_reuse(root, &base, &tested, &[], &[])?;
        eprintln!("selection {selection:?}, comparison {:?}", start.elapsed());
        assert!(matches!(&result.reuse[..],[item] if item.summary.contains("batch_3999.rs:2")));
    }
    Ok(())
}

#[test]
fn only_new_files_omit_the_discarded_error_hint() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    let original = "fn read() {}\nfn first() {}\nfn second() {}\nfn third() {}\n";
    fs::write(root.join("lib.rs"), original)?;
    let base = commit(root)?;
    let call = "fn text() { lines.next().unwrap_or_default(); }\n";
    fs::remove_file(root.join("lib.rs"))?;
    fs::write(root.join("renamed.rs"), format!("{original}{call}"))?;
    fs::write(
        root.join("new.rs"),
        format!("#[allow(dead_code)]\n{call}#[ignore]\n#[test] fn demo() {{}}\n"),
    )?;
    let tested = commit(root)?;
    let result = assess(root, &base, &tested)?;
    assert_eq!(result.findings.len(), 3);
    for (path, text) in [
        ("renamed.rs", "discarded"),
        ("new.rs", "lint"),
        ("new.rs", "skipped"),
    ] {
        assert!(
            result
                .findings
                .iter()
                .any(|f| f.file.as_deref() == Some(Path::new(path)) && f.summary.contains(text))
        );
    }
    Ok(())
}
