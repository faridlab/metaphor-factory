use super::*;

#[test]
fn lines_keep_duplicates_and_final_newlines() -> Result<()> {
    assert_eq!(lines(b"a\na\nb\n", b"a\nb\n")?, lines(b"a\n", b"")?);
    assert_ne!(lines(b"a\na\n", b"")?, lines(b"a\n", b"")?);
    assert_ne!(lines(b"a", b"a\n")?, lines(b"a", b"a")?);
    assert_ne!(lines(b"a\nb\n", b"b\na\n")?, lines(b"", b"")?);
    Ok(())
}

#[test]
fn migration_versions_are_numeric_and_local_to_a_directory() {
    let target = vec!["db/2_10_a.up.sql".into(), "db/2_10_a.down.sql".into()];
    let compare =
        |path: &str| migration_conflict(&[path.to_owned()], &target).map(|(reason, _)| reason);
    assert!(compare("db/2_9_b.sql").unwrap().contains("lower number"));
    assert!(compare("db/02_010_b.sql").unwrap().contains("same number"));
    assert!(compare("db/2_11_b.sql").is_none());
    assert!(compare("db/other/1_b.sql").is_none());
}
