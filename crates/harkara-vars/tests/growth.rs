use harkara_vars::{ScopeKind, Variables};
use serde_json::json;

#[test]
fn variables_that_contain_themselves_do_not_fill_the_memory() {
    let mut v = Variables::default();
    v.scope_mut(ScopeKind::Global)
        .set("a", json!("{{a}}".repeat(100)));
    v.scope_mut(ScopeKind::Global).set("b", json!("x{{c}}"));
    v.scope_mut(ScopeKind::Global).set("c", json!("y"));
    assert!(v.resolve("{{a}}").len() < 100 << 20);
    assert_eq!(v.resolve("{{b}}"), "xy");
}
