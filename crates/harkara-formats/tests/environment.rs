use harkara_formats::Environment;
use serde_json::json;

#[test]
fn environment_round_trips_with_unknown_fields() {
    let v = json!({"id": "1", "name": "dev", "values": [
        {"key": "a", "value": "1", "type": "default", "enabled": true, "future": 1},
        {"key": "b", "value": "2", "enabled": false}],
        "_postman_variable_scope": "environment", "_postman_exported_at": "x"});
    let e = Environment::from_json(&v.to_string()).unwrap();
    assert_eq!(e.name(), "dev");
    assert_eq!(e.to_value(), v);
}

#[test]
fn disabled_variables_are_not_visible() {
    let e = Environment::from_json(
        &json!({"name": "d", "values": [{"key": "a", "value": "1"}, {"key": "b", "value": "2", "enabled": false}]}).to_string(),
    ).unwrap();
    assert_eq!(e.scope().get("a"), Some(&json!("1")));
    assert_eq!(e.scope().get("b"), None);
}

#[test]
fn local_values_win_locally_but_are_never_exported() {
    let v = json!({"name": "d", "values": [{"key": "a", "value": "shared"}, {"key": "s", "value": "x", "type": "secret"}]});
    let mut e = Environment::from_json(&v.to_string()).unwrap();
    e.set_local("a", json!("mine"));
    assert_eq!(e.scope().get("a"), Some(&json!("mine")));
    assert_eq!(e.to_value(), v);
    assert_eq!(e.secret_keys(), ["s"]);
}
