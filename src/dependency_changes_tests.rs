use std::{fs, path::Path};

use anyhow::Result;
use serde_json::json;

use super::{Policy, assess};
use crate::{git, handoff::Revision, secret_scan::Scanner, worktree::Changes};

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
            "--allow-empty",
            "-qm",
            "Fixture",
        ],
    )?;
    Ok(git::text(root, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

fn compare(files: &[(&str, &str, &str)], allow: serde_json::Value) -> Result<(bool, String)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git::output(root, &["init", "-q"])?;
    for &(name, before, _) in files {
        if !before.is_empty() {
            fs::write(root.join(name), before)?;
        }
    }
    let base = commit(root)?;
    for &(name, _, after) in files {
        if after.is_empty() {
            fs::remove_file(root.join(name))?;
        } else {
            fs::write(root.join(name), after)?;
        }
    }
    let changes = Changes {
        base,
        tested: commit(root)?,
        files: files
            .iter()
            .filter(|(_, a, b)| a != b)
            .map(|(name, _, _)| (*name).into())
            .collect(),
    };
    // The worktree must never supply either side of the comparison.
    for &(name, _, _) in files {
        fs::write(root.join(name), "uncommitted")?;
    }
    let mut settings = json!({});
    settings["allow"] = allow;
    let policy: Policy = serde_json::from_value(settings)?;
    let report = assess(root, &changes, &policy, Scanner::new(root, &[]))?;
    Ok((report.held, report.summary))
}

#[test]
fn ordinary_changes_need_no_repository_access() -> Result<()> {
    let changes = Changes {
        base: "a".repeat(40).try_into()?,
        tested: "b".repeat(40).try_into()?,
        files: vec!["src/lib.rs".into()],
    };
    let report = assess(
        Path::new("absent"),
        &changes,
        &Policy::default(),
        Scanner::default(),
    )?;
    assert!(!report.held && report.summary.is_empty());
    Ok(())
}

#[test]
fn direct_additions_and_exact_updates_across_ecosystems() -> Result<()> {
    for (ecosystem, manifest, declaration, lock, resolution) in [
        (
            "cargo",
            "Cargo.toml",
            "[target.'cfg(unix)'.build-dependencies]\nlib = '1.0.0'\n",
            "Cargo.lock",
            "version = 4\n[[package]]\nname = 'lib'\nversion = '1.0.0'\nsource = 'registry+https://example.org'\n",
        ),
        (
            "npm",
            "package.json",
            r#"{"devDependencies":{"lib":"1.0.0"}}"#,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{"node_modules/lib":{"version":"1.0.0"}}}"#,
        ),
        (
            "npm",
            "package.json",
            r#"{"optionalDependencies":{"lib":"1.0.0"}}"#,
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\npackages:\n  lib@1.0.0:\n    resolution: {integrity: abc}\n",
        ),
        (
            "composer",
            "composer.json",
            r#"{"require":{"lib":"1.0.0"}}"#,
            "composer.lock",
            r#"{"packages":[{"name":"lib","version":"1.0.0"}],"packages-dev":[]}"#,
        ),
    ] {
        let files = [(manifest, "", declaration), (lock, "", resolution)];
        let (held, summary) = compare(&files, json!([]))?;
        assert!(
            held && summary.contains("new direct") && summary.contains("lib"),
            "{summary}"
        );
        assert!(summary.contains("1.0.0") && summary.contains("unknown"));
        let unchanged = [
            (manifest, declaration, declaration),
            (lock, resolution, resolution),
        ];
        assert_eq!(compare(&unchanged, json!([]))?, (false, String::new()));
        let updated = declaration.replace("1.0.0", "2.0.0");
        let resolved = resolution.replace("1.0.0", "2.0.0");
        let update = [
            (manifest, declaration, updated.as_str()),
            (lock, resolution, resolved.as_str()),
        ];
        let (held, summary) = compare(
            &update,
            json!([{"ecosystem":ecosystem,"name":"lib","version":"2.0.0"}]),
        )?;
        assert!(
            !held && summary.contains("1.0.0") && summary.contains("2.0.0"),
            "{summary}"
        );
        assert!(
            compare(
                &update,
                json!([{"ecosystem":ecosystem,"name":"lib","version":"2.0"}])
            )?
            .0
        );
    }
    Ok(())
}

#[test]
fn scripts_sources_and_unpaired_files_are_reported() -> Result<()> {
    for (file, contents, signal) in [
        (
            "Cargo.toml",
            "[dependencies]\na = { git = 'https://example.org' }",
            "git",
        ),
        (
            "Cargo.toml",
            "[workspace.dependencies]\na = { path = '../a' }",
            "path",
        ),
        (
            "Cargo.lock",
            "version = 4\n[[package]]\nname = 'lib'\nversion = '1'",
            "build scripts unknown",
        ),
        (
            "package.json",
            r#"{"dependencies":{"lib":"https://example.org/lib.GIT"}}"#,
            "git source",
        ),
        (
            "package.json",
            r#"{"scripts":{"postinstall":"danger"}}"#,
            "postinstall",
        ),
        (
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{"node_modules/a":{"version":"1","hasInstallScript":true}}}"#,
            "hasInstallScript",
        ),
        (
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\npackages:\n  '@org/lib@1.0.0': {requiresBuild: true}",
            "requiresBuild",
        ),
        (
            "composer.lock",
            r#"{"packages":[{"name":"a/b","version":"1","type":"composer-plugin","license":["MIT"],"time":"2025-01-01"}]}"#,
            "composer-plugin",
        ),
        (
            "composer.json",
            r#"{"scripts":{"pre-install-cmd":"danger"}}"#,
            "pre-install-cmd",
        ),
    ] {
        let (held, summary) = compare(&[(file, "", contents)], json!([]))?;
        assert!(
            held && summary.contains(signal) && summary.contains("without"),
            "{summary}"
        );
        assert!(!summary.contains("danger"));
        if file == "composer.lock" {
            assert!(summary.contains("MIT") && summary.contains("2025-01-01"));
        }
    }
    Ok(())
}

#[test]
fn unknown_formats_and_registry_changes_cannot_pass_silently() -> Result<()> {
    for contents in [
        "lockfileVersion: '99.0'",
        "lockfileVersion: '9.0'\npackages: [bad]",
        "???",
    ] {
        let (held, text) = compare(&[("pnpm-lock.yaml", "", contents)], json!([]))?;
        assert!(held && text.contains("unsupported"), "{text}");
    }
    let old = r#"{"lockfileVersion":3,"packages":{"node_modules/a":{"version":"1","resolved":"https://old/a"}}}"#;
    let (held, text) = compare(
        &[("package-lock.json", old, &old.replace("old", "new"))],
        json!([]),
    )?;
    assert!(held && text.contains("source"), "{text}");
    Ok(())
}

#[test]
fn decoded_secrets_are_rejected_and_terminal_text_is_bounded() -> Result<()> {
    let secret = format!(
        r#"{{"dependencies":{{"gh\u0070_{}":"1"}}}}"#,
        "A7".repeat(18)
    );
    let err = compare(&[("package.json", "", &secret)], json!([])).unwrap_err();
    assert!(err.to_string().contains("secret") && !err.to_string().contains("A7A7"));
    let hostile = json!({"dependencies":{"bad\u{1b}[31m":"x".repeat(500)}}).to_string();
    let (_, text) = compare(&[("package.json", "", &hostile)], json!([]))?;
    assert!(!text.contains('\u{1b}') && !text.contains(&"x".repeat(200)));
    Ok(())
}

#[test]
fn indirect_list_is_bounded_without_hiding_the_total_or_a_hold() -> Result<()> {
    let mut packages = serde_json::Map::new();
    let mut allow = Vec::new();
    for index in 0..25 {
        let name = format!("lib-{index:02}");
        packages.insert(format!("node_modules/{name}"), json!({"version":"1"}));
        if index < 24 {
            allow.push(json!({"ecosystem":"npm","name":name,"version":"1"}));
        }
    }
    let lock = json!({"lockfileVersion":3,"packages":packages}).to_string();
    let (held, text) = compare(
        &[("package.json", "", "{}"), ("package-lock.json", "", &lock)],
        json!(allow),
    )?;
    assert!(held && text.contains("25 new indirect packages") && text.contains("lib-00"));
    assert!(!text.contains("lib-24"));
    Ok(())
}

#[test]
fn version_allowance_does_not_authorize_another_registry() -> Result<()> {
    let old = r#"{"lockfileVersion":3,"packages":{"node_modules/a":{"version":"1","resolved":"https://old/a-1.tgz"}}}"#;
    let new = old.replace('1', "2");
    let compare_update = |lock: &str| {
        compare(
            &[
                (
                    "package.json",
                    r#"{"dependencies":{"a":"1"}}"#,
                    r#"{"dependencies":{"a":"2"}}"#,
                ),
                ("package-lock.json", old, lock),
            ],
            json!([{"ecosystem":"npm","name":"a","version":"2"}]),
        )
    };
    assert!(!compare_update(&new)?.0);
    assert!(compare_update(&new.replace("old", "other"))?.0);
    Ok(())
}

#[test]
fn unsupported_input_cannot_be_approved_by_a_version_rule() -> Result<()> {
    for (file, contents) in [
        ("Cargo.toml", "[dependencies"),
        ("Cargo.lock", "version=100\npackage=[]"),
        (
            "package-lock.json",
            r#"{"lockfileVersion":8,"packages":{}}"#,
        ),
        (
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\npackages: &base {}",
        ),
        (
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\npackages: {lib@1: &pkg {}, other@1: *pkg}",
        ),
        (
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\npackages: {}\n'packages': {}",
        ),
        ("composer.lock", "{"),
    ] {
        let (held, text) = compare(&[(file, "", contents)], json!([]))?;
        assert!(held && text.contains("unsupported"), "{text}");
    }
    let large = " ".repeat(super::MAX_FILE_BYTES + 1) + "{}";
    let (held, text) = compare(&[("package.json", "", &large)], json!([]))?;
    assert!(held && text.contains("unsupported"));
    Ok(())
}

#[test]
fn acceptance_needs_the_stable_issue_and_a_factory_hold() -> Result<()> {
    use crate::{run::TaskRef, store::Store};

    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let register = |issue: u32, identity: &str| -> Result<_> {
        let run = store.register(TaskRef::new("fixture".into(), issue.try_into()?)?)?;
        store.bind_issue(run.id, identity)?;
        Ok(run.id)
    };
    let first = register(1, "first")?;
    store.connection.execute_batch(
        "INSERT INTO attempts (run_id,status,role) VALUES (1,'completed','review');
         INSERT INTO review_findings (attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
             VALUES (1,'fake','critical','dependency-change',0,'held','example','fix');
         INSERT INTO finding_decisions (attempt_id,finding_id,revision,policy,disposition,operator,reason)
             VALUES (1,'fake','revision','policy','accepted','owner','example');"
    )?;
    let same = register(1, "first")?;
    let proposal = &[0_u8; 32];
    assert!(store.dependency_decision(same, Some(proposal))?.is_none());
    assert!(!store.has_dependency_hold(first)?);
    store.connection.execute_batch(
        "UPDATE attempts SET role='implement' WHERE id=1;
         INSERT INTO dependency_holds VALUES (1,'revision','policy','checkout',zeroblob(32));",
    )?;
    assert!(store.dependency_decision(same, Some(proposal))?.is_some());
    assert!(store.has_dependency_hold(first)?);
    for other in [register(1, "second")?, register(2, "first")?] {
        assert!(store.dependency_decision(other, Some(proposal))?.is_none());
    }
    Ok(())
}

#[test]
fn lock_changes_surface_checksum_and_build_flags() -> Result<()> {
    let lock = "version = 4\n[[package]]\nname = 'lib'\nversion = '1'\nchecksum = 'abc'\n";
    let (held, text) = compare(
        &[("Cargo.lock", lock, &lock.replace("abc", "def"))],
        json!([]),
    )?;
    assert!(held && text.contains("checksum"), "{text}");
    let pnpm = "lockfileVersion: '9.0'\npackages:\n  lib@1.0.0: {}\nsnapshots:\n  lib@1.0.0: {requiresBuild: true}";
    let (held, text) = compare(&[("pnpm-lock.yaml", "", pnpm)], json!([]))?;
    assert!(held && text.contains("requiresBuild"), "{text}");
    Ok(())
}

#[test]
fn first_pnpm_install_can_start_from_an_empty_importer() -> Result<()> {
    let empty = "lockfileVersion: '9.0'\nimporters:\n  .: {}\n";
    let lock =
        format!("{empty}packages:\n  lib@1.0.0: {{resolution: {{integrity: sha512-test}}}}\n");
    let (held, text) = compare(
        &[
            ("package.json", "{}", r#"{"dependencies":{"lib":"1.0.0"}}"#),
            ("pnpm-lock.yaml", empty, &lock),
        ],
        json!([]),
    )?;
    assert!(
        held && text.contains("new resolution") && !text.contains("unsupported"),
        "{text}"
    );
    Ok(())
}

#[test]
fn pnpm_workspace_preserves_scopes_peers_and_build_flags() -> Result<()> {
    let lock = r"# pnpm workspace
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:
  .:
    devDependencies:
      '@types/node':
        specifier: ^22.0.0
        version: 22.10.1
  apps/web:
    dependencies:
      react-dom:
        specifier: ^18.3.1
        version: 18.3.1(react@18.3.1)
      '@local/ui':
        specifier: 'workspace:*'
        version: link:../../packages/ui

packages:
  '@types/node@22.10.1':
    resolution: {integrity: sha512-X+y/z==}
  react@18.3.1:
    resolution: {integrity: sha512-a}
  react-dom@18.3.1:
    resolution: {integrity: sha512-b, tarball: https://example.org/react.tgz#v1}
    engines: {node: '>=16, <23'}
    peerDependencies: {react: ^18.3.1}

snapshots:
  '@types/node@22.10.1': {}
  react@18.3.1: {}
  react-dom@18.3.1(react@18.3.1):
    dependencies:
      react: 18.3.1
    requiresBuild: true # visible to the owner
    transitivePeerDependencies: [node, '@scope/peer']
";
    let value = super::decode("pnpm-lock.yaml", lock.as_bytes())
        .ok_or_else(|| anyhow::anyhow!("expected a supported pnpm lock"))?;
    assert_eq!(value["settings"]["excludeLinksFromLockfile"], false);
    assert_eq!(
        value["importers"]["."]["devDependencies"]["@types/node"]["version"],
        "22.10.1"
    );
    assert_eq!(
        value["importers"]["apps/web"]["dependencies"]["@local/ui"]["version"],
        "link:../../packages/ui"
    );
    let packages = &value["packages"];
    assert_eq!(
        packages["@types/node@22.10.1"]["resolution"]["integrity"],
        "sha512-X+y/z=="
    );
    assert_eq!(
        packages["react-dom@18.3.1"]["resolution"]["tarball"],
        "https://example.org/react.tgz#v1"
    );
    assert_eq!(packages["react-dom@18.3.1"]["engines"]["node"], ">=16, <23");
    let peer = &value["snapshots"]["react-dom@18.3.1(react@18.3.1)"];
    assert_eq!(
        peer["transitivePeerDependencies"],
        json!(["node", "@scope/peer"])
    );
    let (held, text) = compare(&[("pnpm-lock.yaml", "", lock)], json!([]))?;
    assert!(
        held && text.contains("@types/node") && text.contains("requiresBuild"),
        "{text}"
    );
    Ok(())
}

#[test]
fn pnpm_quoted_scalars_are_data() {
    let text = "settings:\r\n  'it''s: here': ['*', 'true', 'a # b', 'x & y', 42] # comment\r\n";
    assert_eq!(
        super::decode("pnpm-lock.yaml", text.as_bytes()),
        Some(json!({"settings":{"it's: here":["*", "true", "a # b", "x & y", 42]}}))
    );
}

macro_rules! unsupported_pnpm {
    ($name:ident, $body:expr) => {
        #[test]
        fn $name() {
            let body = $body;
            let text = format!("lockfileVersion: '9.0'\npackages:\n  lib@1.0.0:\n    {body}");
            assert!(super::decode("pnpm-lock.yaml", text.as_bytes()).is_none());
        }
    };
}

unsupported_pnpm!(pnpm_rejects_tabs, "requiresBuild:\ttrue");
unsupported_pnpm!(pnpm_rejects_anchors, "resolution: &base {integrity: abc}");
unsupported_pnpm!(pnpm_rejects_aliases, "resolution: {integrity: *base}");
unsupported_pnpm!(pnpm_rejects_tags, "requiresBuild: !!bool true");
unsupported_pnpm!(pnpm_rejects_literal_blocks, "name: |-\n      literal");
unsupported_pnpm!(pnpm_rejects_folded_blocks, "name: >\n      folded");
unsupported_pnpm!(
    pnpm_rejects_multiple_documents,
    "name: lib\n---\npackages: {}"
);
unsupported_pnpm!(pnpm_rejects_duplicate_keys, "name: lib\n    'name': other");
unsupported_pnpm!(
    pnpm_rejects_duplicate_flow_keys,
    "resolution: {integrity: abc, 'integrity': xyz}"
);
unsupported_pnpm!(pnpm_rejects_odd_indent, "name: lib\n   version: 1");
unsupported_pnpm!(
    pnpm_rejects_skipped_indent,
    "resolution:\n        integrity: abc"
);
unsupported_pnpm!(pnpm_rejects_double_quoted_escapes, r#"name: "lib\u001b""#);
unsupported_pnpm!(pnpm_rejects_unclosed_quotes, "name: 'lib");
unsupported_pnpm!(pnpm_rejects_block_lists, "os:\n      - linux");
unsupported_pnpm!(pnpm_rejects_multiline_flow, "os: [linux,\n      darwin]");
unsupported_pnpm!(pnpm_rejects_trailing_text, "resolution: {} another");
unsupported_pnpm!(pnpm_rejects_missing_values, "resolution: {integrity: }");
unsupported_pnpm!(
    pnpm_bounds_flow_depth,
    format!("os: {}x{}", "[".repeat(64), "]".repeat(64))
);
unsupported_pnpm!(
    pnpm_bounds_flow_entries,
    format!("os: [{}x]", "x,".repeat(100_000))
);

#[test]
fn pnpm_bounds_block_depth() -> Result<()> {
    use std::fmt::Write as _;
    let mut text = String::new();
    for level in 0..64 {
        writeln!(text, "{}child:", "  ".repeat(level))?;
    }
    write!(text, "{}leaf: true", "  ".repeat(64))?;
    assert!(super::decode("pnpm-lock.yaml", text.as_bytes()).is_none());
    Ok(())
}
