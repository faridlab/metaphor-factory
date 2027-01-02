use super::{Kind, correction};

fn preserves(language: Kind, before: &str, after: &str) -> bool {
    correction(language, before, after).is_some()
}

#[test]
fn counts_active_code_and_keeps_names_and_modules() {
    let original = "#[test] fn check() { assert!(ok); assert_eq!(a,b); }";
    for substitute in [
        "",
        "/* assert_eq!(a,b); */",
        "// assert_eq!(a,b);\n",
        "let msg = \"assert_eq!(a,b);\";",
        "let msg = r#\"assert_eq!(a,b);\"#;",
        "/* /* nested */ assert_eq!(a,b); */",
    ] {
        assert!(
            !preserves(
                Kind::Rust,
                original,
                &original.replace("assert_eq!(a,b);", substitute)
            ),
            "{substitute}"
        );
    }
    for (before, after) in [
        ("mod x;", "mod y;"),
        ("#[test] fn one() {}", "#[test] fn two() {}"),
        ("#[test] fn one() {}", "/* #[test] */ fn one() {}"),
        (
            "#[tokio::test] async fn one() {}",
            "#[tokio::test] async fn two() {}",
        ),
        ("#[test] fn one() {}", "/* unterminated"),
    ] {
        assert!(!preserves(Kind::Rust, before, after), "{after}");
    }
    assert!(preserves(
        Kind::Rust,
        original,
        "#[test]\nfn check() { assert_eq!(ok,true); /* // */ assert!(a == b); }"
    ));
}

#[test]
fn rejects_new_ways_to_bypass_checks() {
    let original = "#[test] fn check() { assert!(ok); }";
    for extra in [
        "#[cfg(any())]",
        "#[cfg_attr(test, ignore)]",
        "#![allow(unused)]",
        "macro_rules! check {}",
        "#[should_panic]",
        "# [ ignore ]",
        "if /* reason */ false {}",
        "return;",
        "std::process::exit(0);",
        "assert! (true);",
        "assert_eq!(42, 42);",
        "assert!(1 == 1);",
    ] {
        assert!(
            !preserves(Kind::Rust, original, &format!("{extra}\n{original}")),
            "{extra}"
        );
    }
    let script = "it('works', () => { expect(actual).toBe(42); });";
    for after in [
        "it('works', () => { /* expect(actual).toBe(42); */ });",
        "it('works', () => { expect(true).toBe(true); });",
        "it.only('works', () => { expect(actual).toBe(42); });",
        "it('different', () => { expect(actual).toBe(42); });",
        "it(name, () => { expect(actual).toBe(42); });",
    ] {
        assert!(!preserves(Kind::TypeScript, script, after), "{after}");
    }
    assert!(preserves(
        Kind::TypeScript,
        script,
        &script.replace("actual", "actual()")
    ));
    let php = "function testAnswer() { $this->assertTrue($ok); }";
    for after in [
        php.replace("$ok", "true"),
        php.replace("testAnswer", "testOther"),
        php.replace("$this", "/* $this").replace(';', "; */"),
        php.replace("$this", "exit(0); $this"),
    ] {
        assert!(!preserves(Kind::Php, php, &after), "{after}");
    }
    assert!(preserves(
        Kind::Php,
        php,
        &php.replace("$ok", "$this->ok()")
    ));
}

#[test]
fn exact_comparisons_cannot_be_replaced_with_partial_checks() {
    for operator in ["assert_eq", "assert_ne"] {
        let before = format!(r#"#[test] fn text() {{ {operator}!(value(), "a b"); }}"#);
        assert!(!preserves(
            Kind::Rust,
            &before,
            r#"#[test] fn text() { assert!(value().contains("a")); }"#
        ));
        assert!(preserves(
            Kind::Rust,
            &before,
            &before.replace("a b", "b c")
        ));
    }
    for method in ["toBe", "toEqual", "toStrictEqual"] {
        let before = format!("it('text', () => expect(text).{method}('a b'));");
        assert!(!preserves(
            Kind::TypeScript,
            &before,
            &before.replace(method, "toContain")
        ));
    }
    for method in ["assertSame", "assertEquals"] {
        let before = format!("function testText() {{ self::{method}('a b', $text); }}");
        assert!(!preserves(
            Kind::Php,
            &before,
            &before.replace(method, "assertStringContainsString")
        ));
    }
}
