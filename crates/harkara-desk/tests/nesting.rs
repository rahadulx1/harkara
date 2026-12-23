use harkara_desk::document::pretty_json;

#[test]
fn deeply_nested_json_stays_as_it_is() {
    let deep = "[".repeat(100_000) + &"]".repeat(100_000);
    assert_eq!(pretty_json(deep.as_bytes()), None);
    let usual = "[".repeat(100) + "1" + &"]".repeat(100);
    assert!(pretty_json(usual.as_bytes()).is_some());
}
