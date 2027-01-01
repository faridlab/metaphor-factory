use super::*;
use serde_json::json;

#[test]
fn evidence_covers_the_exact_set_once() -> anyhow::Result<()> {
    let criteria = Criteria::from([("a".into(), "first".into()), ("b".into(), "second".into())]);
    let check = |ids: &[&str]| {
        let rows = ids
            .iter()
            .map(|id| CriterionRow {
                id: (*id).to_owned(),
                evidence: Proof::NotProven {},
            })
            .collect();
        validate(
            &criteria,
            &BTreeMap::new(),
            rows,
            &BTreeSet::new(),
            |_, _| Ok(false),
        )
    };
    check(&["b", "a"])?;
    for invalid in [&["a"][..], &["a", "a"], &["a", "z"], &["a", "b", "b"]] {
        assert!(check(invalid).is_err());
    }
    Ok(())
}

#[test]
fn a_gate_must_pass_and_code_must_have_a_reviewed_location() -> anyhow::Result<()> {
    let criteria = Criteria::from([("a".into(), "first".into())]);
    let check = |evidence| {
        validate(
            &criteria,
            &BTreeMap::new(),
            vec![CriterionRow {
                id: "a".into(),
                evidence,
            }],
            &BTreeSet::from(["passed"]),
            |file, line| Ok(file == "src/lib.rs" && line == 1),
        )
    };
    check(Proof::Gate {
        gate: "passed".into(),
    })?;
    assert!(
        check(Proof::Gate {
            gate: "claimed".into()
        })
        .is_err()
    );
    check(Proof::Code {
        file: "src/lib.rs".into(),
        line: 1,
    })?;
    assert!(
        check(Proof::Code {
            file: "elsewhere".into(),
            line: 1
        })
        .is_err()
    );
    assert!(
        check(Proof::Code {
            file: "src/lib.rs".into(),
            line: 0
        })
        .is_err()
    );
    for bad in [
        json!({"kind":"gate"}),
        json!({"kind":"code","line":1}),
        json!({"kind":"not_proven","gate":"x"}),
    ] {
        assert!(serde_json::from_value::<Proof>(bad).is_err());
    }
    Ok(())
}

#[test]
fn checklist_and_context_share_ids_and_ignore_examples() {
    let original = extract(
        "# Acceptance criteria\n- [ ] First\n* [x] Second\n```md\n- [ ] Example\n```\n## Tests\n- [ ] Ignore",
        &["First".into(), "Third".into()],
    );
    assert_eq!(original.len(), 3);
    assert_eq!(
        original,
        extract(
            "## Acceptance criteria\n- [ ] Third\n- [X] First",
            &["Second".into()]
        )
    );
    assert_ne!(criterion_id("First"), criterion_id("first"));
    assert_ne!(criterion_id("A B"), criterion_id("A  B"));
    assert_eq!(criterion_id(" First "), criterion_id("First"));
}

#[test]
fn code_evidence_must_be_in_the_supplied_patch() {
    let patch = "--- a/a\n+++ b/a\n@@ -2,2 +2,3 @@\n-old\n+new\n+\n context\n@@ -50 +51 @@\n-last\n+final\n";
    assert_eq!(patch_lines(patch), BTreeSet::from([2, 4, 51]));
}

#[test]
fn an_indented_continuation_is_part_of_the_criterion() {
    let criteria = |extra| {
        extract(
            &format!("## Acceptance criteria\n- [ ] Return rows\n  {extra}"),
            &[],
        )
    };
    assert_ne!(criteria("in order"), criteria("in reverse order"));
}

#[test]
fn combining_passes_is_independent_of_which_proof_arrived_first() -> anyhow::Result<()> {
    let pass = |proof| {
        validate(
            &Criteria::from([("a".to_owned(), "Return rows".to_owned())]),
            &BTreeMap::new(),
            vec![CriterionRow {
                id: "a".to_owned(),
                evidence: proof,
            }],
            &BTreeSet::from(["checks"]),
            |_, _| Ok(true),
        )
    };
    let code = || {
        pass(Proof::Code {
            file: "src/lib.rs".into(),
            line: 1,
        })
    };
    let gate = || {
        pass(Proof::Gate {
            gate: "checks".into(),
        })
    };
    for (first, second) in [(code()?, gate()?), (gate()?, code()?)] {
        let groups = GroupEvidence::from([(group_label(1, 2), first), (group_label(2, 2), second)]);
        let result = combine_evidence(groups, pass(Proof::NotProven {})?)?;
        assert!(matches!(&result["a"].evidence, Proof::Gate { gate } if gate == "checks"));
        assert_eq!(result["a"].passes.len(), 3);
        assert!(
            result["a"]
                .passes
                .values()
                .any(|proof| matches!(proof, Proof::Code { .. }))
        );
    }
    let missing = GroupEvidence::from([(group_label(1, 2), gate()?)]);
    assert!(combine_evidence(missing, gate()?).is_err());
    let incomplete = GroupEvidence::from([
        (group_label(1, 2), PassEvidence::new()),
        (group_label(2, 2), gate()?),
    ]);
    assert!(combine_evidence(incomplete, gate()?).is_err());
    Ok(())
}
