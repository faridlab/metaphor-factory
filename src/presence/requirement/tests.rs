use super::*;
use crate::presence::{self, Settings};
use nix::unistd::{Uid, mkfifo};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

fn source(root: &Path) -> Source {
    Source {
        anchor: root.to_owned(),
        path: root.join("approval-requirement.json"),
        owner: Uid::current().as_raw(),
    }
}

fn mode(path: &Path, bits: u32) -> Result<()> {
    Ok(fs::set_permissions(path, fs::Permissions::from_mode(bits))?)
}

#[test]
fn only_missing_components_count_as_absent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let reader = source(root);
    let parent = root.join("folder");
    let file = parent.join("file");
    assert!(reader.read(&file, 4)?.is_none());
    fs::write(&parent, "")?;
    assert!(reader.read(&file, 4).is_err());
    fs::remove_file(&parent)?;
    fs::create_dir(&parent)?;
    assert!(reader.read(&file, 4)?.is_none());
    mode(&parent, 0o777)?;
    assert!(reader.read(&file, 4)?.is_none(), "no file, no requirement");
    mode(&parent, 0o755)?;
    assert!(reader.read(&parent, 4).is_err());
    fs::write(&file, "good")?;
    assert_eq!(reader.read(&file, 4)?.unwrap(), b"good");
    assert!(reader.read(&file, 3).is_err());
    for path in [
        "folder/./file",
        "folder/../folder/file",
        "folder//file",
        "folder/file/",
    ] {
        assert!(reader.read(&root.join(path), 4).is_err(), "{path}");
    }
    assert!(reader.read(Path::new("relative"), 4).is_err());
    Ok(())
}

#[test]
fn checks_ownership_and_permissions_all_the_way_to_the_anchor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut reader = source(root);
    let grandparent = root.join("grandparent");
    let parent = grandparent.join("parent");
    fs::create_dir_all(&parent)?;
    let file = parent.join("file");
    fs::write(&file, "")?;
    for path in [&file, &parent, &grandparent, &reader.anchor] {
        for bits in [0o775, 0o757] {
            mode(path, bits)?;
            let error = reader.read(&file, 4).unwrap_err().to_string();
            assert!(
                error.contains("group or others can write")
                    && error.contains(path.to_str().unwrap()),
                "{error}"
            );
            mode(path, 0o755)?;
        }
        if !Uid::current().is_root() {
            mode(path, 0)?;
            assert!(reader.read(&file, 4).is_err());
            mode(path, 0o755)?;
        }
    }
    reader.owner = u32::from(Uid::current().is_root());
    assert!(
        reader
            .read(&file, 4)
            .unwrap_err()
            .to_string()
            .contains("owned by uid")
    );
    Ok(())
}

#[test]
fn refuses_links_and_non_regular_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let reader = source(root);
    let file = &reader.path;
    fs::write(file, "")?;
    symlink(file, root.join("link"))?;
    symlink(root, root.join("alias"))?;
    symlink("missing", root.join("dangling"))?;
    mkfifo(&root.join("pipe"), nix::sys::stat::Mode::S_IRUSR)?;
    for name in [
        "link",
        "alias/approval-requirement.json",
        "dangling",
        "pipe",
    ] {
        assert!(reader.read(&root.join(name), 4).is_err(), "{name}");
    }
    fs::hard_link(file, root.join("copy"))?;
    assert!(reader.read(file, 4).is_err());
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn system_reader_walks_from_root() -> Result<()> {
    let reader = Source::system();
    #[cfg(target_os = "macos")]
    {
        assert!(reader.read(Path::new("/etc/passwd"), KEYS_LIMIT).is_err());
        assert!(
            reader
                .read(Path::new("/private/etc/passwd"), KEYS_LIMIT)?
                .is_some()
        );
    }
    #[cfg(target_os = "linux")]
    assert!(reader.read(Path::new("/etc/passwd"), KEYS_LIMIT)?.is_some());
    Ok(())
}

fn configure_at(reader: &Source, method: Option<&str>) -> Result<Option<Settings>> {
    let root = &reader.anchor;
    let config = root.join("factory.json");
    fs::write(&config, "{}")?;
    let mut settings = method
        .map(|name| {
            serde_json::from_value(json!({
                "presence":name,"enrolment":"keys","key_file":"blob","helper":root.join("no-helper")
            }))
        })
        .transpose()?;
    reader.configure(&mut settings, &config, &root.join("state"))?;
    Ok(settings)
}

#[test]
fn malformed_policy_blocks_even_without_operator_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = source(dir.path());
    for (body, expected) in [
        ("", "JSON"),
        ("{", "JSON"),
        (r#"[1,"terminal"]"#, "JSON"),
        (
            r#"{"version":1,"presence":"terminal","enrolment":null}"#,
            "invalid type",
        ),
        (
            r#"{"version":1,"presence":"terminal","presence":"touch-id"}"#,
            "duplicate field",
        ),
        (r#"{"version":2,"future":true}"#, "version 2"),
        (
            r#"{"version":1,"presence":"terminal","extra":1}"#,
            "unknown field",
        ),
        (
            r#"{"version":1,"presence":"terminal","enrolment":"relative"}"#,
            "absolute",
        ),
        (r#"{"version":1,"presence":"other"}"#, "unknown variant"),
    ] {
        fs::write(&reader.path, body)?;
        let settings = configure_at(&reader, None)?.unwrap();
        let error = settings.enrol().unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        assert!(settings.files().next().is_none());
        assert!(settings.probe_directories().next().is_none());
        let mut cmd = std::process::Command::new("unused");
        settings.probe_paths(&mut cmd)?;
        assert_eq!(cmd.get_args().count(), 0);
        assert!(settings.keys().is_err());
        let report = presence::status(Some(&settings), &dir.path().join("db"))?;
        assert_eq!(report["requirement"], Value::Null);
        assert_eq!(report["administrator_requirement"]["problem"], error);
        assert_eq!(report["administrator_requirement"]["satisfied"], false);
    }
    Ok(())
}

#[test]
fn minimum_method_and_pin_are_independent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let reader = source(&root);
    let keys = root.join("keys");
    for demand in ["terminal", "touch-id"] {
        for method in [None, Some("terminal"), Some("touch-id")] {
            for pin in [
                "none", "same", "other", "missing", "writable", "bad", "link",
            ] {
                let mut rule = json!({"version":1,"presence":demand});
                if pin != "none" {
                    rule["enrolment"] = json!(if pin == "other" {
                        root.join("other")
                    } else {
                        keys.clone()
                    });
                }
                fs::write(&reader.path, rule.to_string())?;
                let contents = r#"{"format":1,"keys":[]}"#;
                fs::write(root.join("other"), contents)?;
                match pin {
                    "missing" => (),
                    "link" => symlink(root.join("other"), &keys)?,
                    "bad" => fs::write(&keys, "{")?,
                    _ => fs::write(&keys, contents)?,
                }
                if pin == "writable" {
                    mode(&keys, 0o664)?;
                }
                let settings = configure_at(&reader, method)?.unwrap();
                let valid = (method == Some("touch-id") || method == Some(demand))
                    && matches!(pin, "none" | "same");
                let report = presence::status(Some(&settings), &root.join("db"))?;
                let admin = &report["administrator_requirement"];
                assert_eq!(report["requirement"], json!(method));
                assert_eq!(admin["path"], json!(reader.path));
                assert_eq!(admin["presence"], demand);
                assert_eq!(admin["enrolment"], rule["enrolment"]);
                assert_eq!(admin["satisfied"], valid, "{report} {pin}");
                assert_eq!(admin["problem"].is_null(), valid);
                assert_eq!(presence::check_requirement(Some(&settings)).is_ok(), valid);
                if pin != "missing" {
                    fs::remove_file(&keys)?;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn pinned_keys_are_checked_again_before_reading_and_enrolling() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let reader = source(&root);
    let keys = root.join("keys");
    fs::write(&keys, r#"{"format":1,"keys":[]}"#)?;
    fs::write(
        &reader.path,
        json!({"version":1,"presence":"touch-id","enrolment":keys}).to_string(),
    )?;
    let settings = configure_at(&reader, Some("touch-id"))?.unwrap();
    settings.keys()?;
    mode(&keys, 0o666)?;
    assert!(settings.keys().is_err());
    fs::remove_file(&keys)?;
    assert!(
        settings
            .create_entry()
            .unwrap_err()
            .to_string()
            .contains("missing")
    );
    assert!(!keys.exists());
    assert_eq!(
        presence::status(Some(&settings), &root.join("db"))?["administrator_requirement"]["satisfied"],
        false
    );
    Ok(())
}

#[test]
fn no_requirement_preserves_settings_and_status_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = source(dir.path());
    assert!(configure_at(&reader, None)?.is_none());
    let settings = configure_at(&reader, Some("terminal"))?.unwrap();
    assert!(settings.administrator.is_none());
    assert_eq!(settings.enrolment, dir.path().canonicalize()?.join("keys"));
    let actual = presence::status(Some(&settings), &dir.path().join("db"))?;
    let expected = json!({"requirement":"terminal","helper_found":false,"secure_enclave":null,"biometry":null,"keys":[],"enrolment":null});
    assert_eq!(serde_json::to_vec(&actual)?, serde_json::to_vec(&expected)?);
    Ok(())
}

#[test]
fn only_clear_denials_pass_the_acl_check() {
    let paths = [PathBuf::from("/"), PathBuf::from("/folder/file name")];
    let headers = "-r--r--r--@ 1 0 0 32 Jan  2 12:34 /folder/file name\ndrwxr-xr-x  4 0 0 128 Jan  1  2026 /\n";
    acl::parse(headers, &paths).unwrap();
    acl::parse(
        &format!("{headers} 0: group:everyone inherited deny delete\n"),
        &paths,
    )
    .unwrap();
    for entry in [
        " 0: ABCDEFAB-CDEF-ABCD-EFAB-CDEF0000000C allow write",
        " 0: group:everyone inherited allow write",
        " 0: group:everyone allow read",
        " 0: group:deny allow write",
        " 0: group:everyone inherited deny",
        "garbage deny delete",
        "garbage",
        " 0: unknown",
        " 0: unknown deny garbage",
        " 0: group:everyone deny delete allow write",
        "",
    ] {
        assert!(
            acl::parse(&format!("{headers}{entry}\n"), &paths).is_err(),
            "{entry}"
        );
    }
    assert!(acl::parse(headers, &paths[..1]).is_err());
    assert!(acl::parse("", &paths).is_err());
    assert!(acl::parse("garbage /\n", &paths[..1]).is_err());
}

#[cfg(target_os = "macos")]
fn chmod(path: &Path, args: &[&str]) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        std::process::Command::new("/bin/chmod")
            .args(args)
            .arg(path)
            .status()?
            .success(),
        "cannot set test ACL"
    );
    assert_eq!(path.metadata()?.mode() & 0o022, 0);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn pinned_acl_is_checked_at_load_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let reader = source(&root);
    let keys = root.join("keys");
    fs::write(&keys, r#"{"format":1,"keys":[]}"#)?;
    fs::write(
        &reader.path,
        json!({"version":1,"presence":"touch-id","enrolment":keys}).to_string(),
    )?;
    let settings = configure_at(&reader, Some("touch-id"))?.unwrap();
    settings.keys()?;
    chmod(&keys, &["+a", "everyone allow write"])?;
    settings.keys()?;
    let reloaded = configure_at(&reader, Some("touch-id"))?.unwrap();
    let error = presence::check_requirement(Some(&reloaded))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("access control list") && error.contains(keys.to_str().unwrap()),
        "{error}"
    );
    chmod(&keys, &["-N"])
}

#[cfg(target_os = "macos")]
#[test]
fn actual_access_lists_override_clean_modes() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir()?;
    let reader = source(dir.path());
    let folder = dir.path().join("parent");
    let file = folder.join("file");
    fs::create_dir(&folder)?;
    fs::write(&file, "")?;
    for (path, entry) in [
        (&file, "everyone allow write"),
        (&folder, "everyone allow add_file"),
    ] {
        chmod(path, &["+a", entry])?;
        assert!(
            reader
                .read(&file, 4)
                .unwrap_err()
                .to_string()
                .contains("access control list")
        );
        chmod(path, &["-N"])?;
    }
    fs::remove_file(&file)?;
    chmod(&folder, &["+a", "everyone allow write,file_inherit"])?;
    fs::write(&file, "")?;
    chmod(&folder, &["-N"])?;
    assert_eq!(file.metadata()?.mode() & 0o022, 0);
    assert!(reader.read(&file, 4).is_err());
    chmod(&file, &["-N"])?;
    chmod(&file, &["+a", "everyone deny delete"])?;
    assert!(reader.read(&file, 4)?.is_some());
    chmod(&file, &["-N"])?;
    Ok(())
}

pub(crate) struct NoPrompt;

impl presence::Signer for NoPrompt {
    fn sign(&self, _: &[u8], _: &str) -> Result<presence::Signed> {
        panic!("blocked approval reached the signer")
    }
}

pub(crate) fn blocked(root: &Path) -> Result<Settings> {
    let reader = source(root);
    fs::write(&reader.path, r#"{"version":99}"#)?;
    let config = root.join("factory.json");
    if !config.exists() {
        fs::write(&config, "{}")?;
    }
    let mut settings = Some(serde_json::from_value(
        json!({"presence":"touch-id","enrolment":root.join("keys"),"key_file":root.join("blob"),"helper":root.join("no-helper")}),
    )?);
    reader.configure(
        &mut settings,
        &root.join("factory.json"),
        &root.join("state"),
    )?;
    let mut blocked = settings.unwrap();
    blocked.test_signer = Some(std::sync::Arc::new(NoPrompt));
    Ok(blocked)
}

pub(crate) fn refused<T, E: std::fmt::Display>(result: Result<T, E>) {
    let message = result.err().expect("approval succeeded").to_string();
    assert!(message.contains("version 99"), "{message}");
}

#[test]
fn unsafe_system_files_block_instead_of_disabling_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = source(dir.path());
    fs::write(&reader.path, r#"{"version":1,"presence":"terminal"}"#)?;
    mode(&reader.path, 0o666)?;
    let denied = configure_at(&reader, Some("terminal"))?.unwrap();
    let message = presence::check_requirement(Some(&denied))
        .unwrap_err()
        .to_string();
    assert!(message.contains("group or others can write"), "{message}");
    mode(&reader.path, 0o644)?;
    fs::File::create(&reader.path)?.set_len(65_537)?;
    let denied = configure_at(&reader, None)?.unwrap();
    assert!(denied.enrol().unwrap_err().to_string().contains("65536"));
    Ok(())
}

#[test]
fn history_ignores_absent_enrolment_and_signed_settings_still_probe_the_pin() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let reader = source(&root);
    let keys = root.join("keys");
    fs::write(&keys, r#"{"format":1,"keys":[]}"#)?;
    fs::write(
        &reader.path,
        json!({"version":1,"presence":"touch-id","enrolment":keys}).to_string(),
    )?;
    let denied = configure_at(&reader, None)?.unwrap();
    let store = crate::store::Store::open_for_write(&root.join("state/factory.sqlite3"))?;
    let input = crate::history::Configuration::new(&root.join("factory.json"), b"{}");
    crate::history::run_start(
        &store,
        "sample",
        &crate::prompts::digest(b"policy"),
        &input,
        Some(&denied),
    )?;
    assert_eq!(
        store.connection.query_row(
            "SELECT count(*) FROM history_entries WHERE action='enrolment-change'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        0
    );
    let configured = configure_at(&reader, Some("touch-id"))?.unwrap();
    let mut command = std::process::Command::new("unused");
    configured.probe_paths(&mut command)?;
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [std::ffi::OsStr::new("--private"), keys.as_os_str()]
    );
    Ok(())
}

#[test]
fn existing_pin_yields_an_entry_without_modifying_the_keys() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let reader = source(&root);
    let keys = root.join("keys");
    let before = r#"{"format":1,"keys":[]}"#;
    fs::write(&keys, before)?;
    fs::write(
        &reader.path,
        json!({"version":1,"presence":"touch-id","enrolment":keys}).to_string(),
    )?;
    let settings = configure_at(&reader, Some("touch-id"))?.unwrap();
    let helper = root.join("no-helper");
    let public = presence::tests::PUBLIC;
    presence::tests::script(
        &helper,
        &format!(
            r#"test "$1" = enrol || exit 2
echo '{{"format":1,"public_key":"{public}","protection":"biometry-current-set"}}'
"#
        ),
    )?;

    let result = settings.create_entry()?;
    assert_eq!(result["created"], false);
    assert_eq!(result["entry"]["public_key"], public);
    assert!(result["next"].as_str().unwrap().contains("administrator"));
    assert_eq!(fs::read_to_string(&keys)?, before);
    Ok(())
}

#[test]
fn terminal_proof_cannot_outlive_the_minimum_or_a_required_pin() -> Result<()> {
    use crate::presence::Proof;
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let reader = source(&root);
    let keys = root.join("keys");
    fs::write(&keys, r#"{"format":1,"keys":[]}"#)?;
    let save = |method: &str| {
        fs::write(
            &reader.path,
            json!({"version":1,"presence":method,"enrolment":keys}).to_string(),
        )
    };
    save("terminal")?;
    let terminal = configure_at(&reader, Some("terminal"))?.unwrap();
    let statement = r#"{"signed_at":1}"#;
    let proof = Proof::prepare_statement(Some(&terminal), |_| Ok(statement.into()))?;
    proof.verify_statement(statement, Some(&terminal))?;
    save("touch-id")?;
    for method in [None, Some("terminal"), Some("touch-id")] {
        let current = configure_at(&reader, method)?;
        assert!(proof.verify_statement(statement, current.as_ref()).is_err());
    }
    fs::remove_file(&keys)?;
    let error = proof
        .verify_statement(statement, Some(&terminal))
        .unwrap_err();
    assert!(error.is::<crate::history::Refused>());
    Ok(())
}
