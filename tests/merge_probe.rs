#[test]
fn merge_protection_probe() {
    assert_eq!(1, 2, "deliberate failure: this pull request must not be mergeable");
}
