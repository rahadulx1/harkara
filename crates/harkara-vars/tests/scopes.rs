use harkara_vars::{Scope, ScopeKind, Variables};
use serde_json::{json, Value};

#[test]
fn substitution_matches_postman() {
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/golden/postman-vectors.json")).unwrap();
    let mut vars = Variables::default();
    *vars.scope_mut(ScopeKind::Environment) = Scope::from_values(&v["variables"]);
    for s in v["substitutions"].as_array().unwrap() {
        let input = s["input"].as_str().unwrap();
        assert_eq!(
            vars.resolve(input),
            s["output"].as_str().unwrap(),
            "input {input:?}"
        );
    }
}

#[test]
fn precedence_is_local_data_environment_collection_global() {
    use ScopeKind::*;
    let mut vars = Variables::default();
    for (kind, value) in [
        (Global, "g"),
        (Collection, "c"),
        (Environment, "e"),
        (Data, "d"),
        (Local, "l"),
    ] {
        vars.scope_mut(kind).set("k", json!(value));
        assert_eq!(vars.resolve("{{k}}"), value);
        assert_eq!(vars.lookup("k").unwrap().1, kind);
    }
}

#[test]
fn resolve_value_walks_nested_json_but_not_keys() {
    let mut vars = Variables::default();
    vars.scope_mut(ScopeKind::Local).set("a", json!("1"));
    assert_eq!(
        vars.resolve_value(&json!({"{{a}}": ["{{a}}", 3, {"b": "x{{a}}"}]})),
        json!({"{{a}}": ["1", 3, {"b": "x1"}]})
    );
}

#[test]
fn dynamic_variables_generate_fresh_values() {
    let vars = Variables::default();
    let guid = vars.resolve("{{$guid}}");
    assert_eq!(guid.len(), 36);
    assert_eq!(guid.as_bytes()[14], b'4');
    assert_ne!(guid, vars.resolve("{{$guid}}"));
    assert!(vars.resolve("{{$timestamp}}").parse::<u64>().unwrap() > 1_700_000_000);
    assert!(vars.resolve("{{$randomInt}}").parse::<u64>().unwrap() <= 1000);
    assert!(vars.resolve("{{$isoTimestamp}}").ends_with('Z'));
    assert_eq!(vars.resolve("{{$notAThing}}"), "{{$notAThing}}");
}

#[test]
fn every_documented_dynamic_variable_resolves() {
    let vars = Variables::default();
    for name in include_str!("../../../tests/golden/dynamic-names.txt").lines() {
        let token = format!("{{{{{name}}}}}");
        let got = vars.resolve(&token);
        assert!(got != token && !got.is_empty(), "{name} did not resolve");
    }
}

#[test]
fn user_variables_override_dynamic_ones() {
    let mut vars = Variables::default();
    vars.scope_mut(ScopeKind::Global)
        .set("$guid", json!("fixed"));
    assert_eq!(vars.resolve("{{$guid}}"), "fixed");
}

#[test]
fn dates_have_the_shape_of_postman() {
    let vars = Variables::default();
    // Letters and digits stand for themselves, so only the shape counts.
    let shape = |name: &str| -> String {
        let text = vars.resolve(&format!("{{{{${name}}}}}"));
        let kind = |c: char| match c {
            c if c.is_ascii_digit() => '0',
            '+' | '-' if name.starts_with("randomDate") => '+',
            c => c,
        };
        text.chars().map(kind).collect()
    };
    assert_eq!(shape("isoTimestamp"), "0000-00-00T00:00:00.000Z");
    assert_eq!(shape("timestamp"), "0000000000");
    for name in ["randomDatePast", "randomDateFuture", "randomDateRecent"] {
        let text = shape(name);
        // Such as "Tue Mar 03 2026 10:20:30 GMT+0600".
        assert_eq!(&text[7..], " 00 0000 00:00:00 GMT+0000", "{text}");
        assert!(text[..3].chars().all(char::is_alphabetic), "{text}");
    }
}
