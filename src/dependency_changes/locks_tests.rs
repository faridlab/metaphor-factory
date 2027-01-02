use super::*;

#[test]
fn cargo_facts_keep_dependencies_sources_and_checksums() {
    let read = |deps: &str, source: &str, sum: &str| {
        Lock::parse("Cargo.lock",format!("[[package]]\nname='app'\nversion='1'\nsource='{source}'\nchecksum='{sum}'\ndependencies=[{deps}]").as_bytes()).unwrap()
    };
    let base = read("'a'", "local", "abc");
    let approved = read("'a','b'", "local", "abc");
    let target = read("'a','c'", "local", "abc");
    let good = read("'c','b','a'", "local", "abc");
    assert_eq!(
        base.differences(&approved, &target, &good),
        Vec::<String>::new()
    );
    for wrong in [
        read("'a','b'", "local", "abc"),
        read("'a','b','c'", "other", "abc"),
        read("'a','b','c'", "local", "def"),
    ] {
        assert_ne!(
            base.differences(&approved, &target, &wrong),
            Vec::<String>::new()
        );
    }
    assert!(
        Lock::parse(
            "Cargo.lock",
            b"[[package]]\nname='a'\nversion='1'\n[[package]]\nname='a'\nversion='1'"
        )
        .is_none()
    );
}

#[test]
fn composer_expansion_handles_removals_no_change_and_option_injection() -> anyhow::Result<()> {
    let one = |name: &str, version: &str| {
        Lock::parse(
            "composer.lock",
            &serde_json::to_vec(&serde_json::json!({"packages":[{"name":name,"version":version}]}))
                .unwrap(),
        )
        .unwrap()
    };
    let empty = Lock::parse("composer.lock", br#"{"packages":[]}"#).unwrap();
    let base = one("fx/demo", "1");
    assert_eq!(base.arguments(&base)?, ["--lock"]);
    assert_eq!(base.arguments(&empty)?, ["fx/demo"]);
    assert_eq!(base.arguments(&one("fx/demo", "2"))?, ["fx/demo:2"]);
    for (name, version) in [
        ("-flag", "1"),
        ("fx/demo", "-v"),
        ("fx/x", "1;echo"),
        ("fx/x y", "1"),
    ] {
        assert!(empty.arguments(&one(name, version)).is_err());
    }
    Ok(())
}
