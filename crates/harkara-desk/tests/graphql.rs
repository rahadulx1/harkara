use harkara_desk::graphql::{Row, Schema};
use serde_json::{json, Value};
use std::collections::HashSet;

fn named(kind: &str, name: &str) -> Value {
    json!({"kind": kind, "name": name, "ofType": null})
}
fn required(t: Value) -> Value {
    json!({"kind": "NON_NULL", "name": null, "ofType": t})
}
fn field(name: &str, t: Value, args: Value) -> Value {
    json!({"name": name, "description": format!("The {name}"), "args": args, "type": t})
}

fn schema() -> Schema {
    let user = || named("OBJECT", "User");
    let text = || named("SCALAR", "String");
    let id = json!({"name": "id", "type": required(named("SCALAR", "ID"))});
    let answer = json!({"data": {"__schema": {
    "queryType": {"name": "Query"}, "mutationType": {"name": "Mutation"}, "subscriptionType": null,
    "types": [
        {"kind": "OBJECT", "name": "Query", "fields": [
            field("user", user(), json!([id, {"name": "role", "type": named("ENUM", "Role")}])),
            field("users", required(json!({"kind": "LIST", "name": null, "ofType": user()})), json!([])),
            field("search", named("UNION", "Hit"), json!([{"name": "filter", "type": named("INPUT_OBJECT", "Filter")}])),
        ]},
        {"kind": "OBJECT", "name": "Mutation", "fields": [
            field("rename", user(), json!([{"name": "input", "type": required(named("INPUT_OBJECT", "Filter"))}])),
        ]},
        {"kind": "OBJECT", "name": "User", "fields": [
            field("name", text(), json!([])), field("friend", user(), json!([])),
        ]},
        {"kind": "UNION", "name": "Hit", "possibleTypes": [user()]},
        {"kind": "ENUM", "name": "Role", "enumValues": [{"name": "ADMIN"}, {"name": "GUEST"}]},
        {"kind": "INPUT_OBJECT", "name": "Filter", "inputFields": [
            {"name": "text", "type": required(text())}, {"name": "exact", "type": named("SCALAR", "Boolean")}]},
        {"kind": "SCALAR", "name": "ID"}, {"kind": "SCALAR", "name": "String"}, {"kind": "SCALAR", "name": "Boolean"},
    ]}}});
    Schema::from_response(answer.to_string().as_bytes()).unwrap()
}

/// Suggestions at `|`.
fn at(text: &str) -> Vec<String> {
    let cursor = text.find('|').unwrap();
    let (_, found) = schema().complete(&text.replace('|', ""), cursor);
    found.into_iter().map(|w| w.text).collect()
}

#[test]
fn fields_follow_the_types() {
    assert_eq!(at("{ |"), ["user", "users", "search", "__typename"]);
    assert_eq!(at("query Q($a: ID!) { u|"), ["user", "users"]);
    assert_eq!(at("{ user(id: \"} {\") { name # }\n fr|"), ["friend"]);
    assert_eq!(
        at("{ x: user { friend { |"),
        ["name", "friend", "__typename"]
    );
    assert_eq!(at("{ user { friend { name } f|"), ["friend"]);
    assert_eq!(at("{ user { friend @include(if: true) { n|"), ["name"]);
    assert_eq!(at("mutation { r|"), ["rename"]);
    assert_eq!(at("fragment F on User { n|"), ["name"]);
    assert_eq!(at("{ search { ... on User { n|"), ["name"]);
    assert_eq!(at("{ search { ... on U|"), ["User"]);
    assert_eq!(at("{ search { |"), ["__typename"]);
    assert_eq!(at("{ unknown { |"), [""; 0]);
    assert_eq!(at("mu|"), ["mutation"]);
    // Broken text must not matter.
    assert_eq!(at("}}))) { us|"), ["user", "users"]);
}

#[test]
fn arguments_and_values_are_suggested() {
    assert_eq!(at("{ user(|"), ["id: ", "role: "]);
    assert_eq!(at("query($me: ID!) { user(id: $m|"), ["$me"]);
    assert_eq!(at("{ user(role: |"), ["ADMIN", "GUEST"]);
    assert_eq!(at("{ user(role: ADMIN, i|"), ["id: "]);
    assert_eq!(at("{ search(filter: { e|"), ["exact: "]);
    assert_eq!(at("{ search(filter: { exact: t|"), ["true"]);
    assert_eq!(at("query($f: F|"), ["Filter"]);
    assert_eq!(at("{ user(id: \"n|"), [""; 0]);
}

#[test]
fn an_operation_is_written_for_a_field() {
    let (query, variables) = schema().operation("Mutation.rename").unwrap();
    assert_eq!(
        query,
        "mutation Rename($input: Filter!) {\n  rename(input: $input) {\n    name\n  }\n}\n"
    );
    assert_eq!(variables, json!({"input": {"text": "", "exact": false}}));
    let (query, variables) = schema().operation("Query.search").unwrap();
    assert_eq!(
        query,
        "query Search($filter: Filter) {\n  search(filter: $filter) {\n    __typename\n  }\n}\n"
    );
    assert!(variables["filter"].is_object());
    assert!(schema().operation("Query").is_none());
}

#[test]
fn the_explorer_opens_types_step_by_step() {
    let names = |rows: &[Row]| {
        rows.iter()
            .map(|r| format!("{}{} {}", " ".repeat(r.depth), r.name, r.kind))
            .collect::<Vec<_>>()
    };
    let mut open = HashSet::new();
    assert_eq!(names(&schema().rows(&open, "")), ["Query ", "Mutation "]);
    open.insert("Query".to_owned());
    open.insert("Query.user".to_owned());
    let rows = schema().rows(&open, "");
    assert_eq!(
        names(&rows),
        [
            "Query ",
            " user User",
            "  name String",
            "  friend User",
            " users [User]!",
            " search Hit",
            "Mutation "
        ]
    );
    assert_eq!(
        (rows[1].path.as_str(), rows[1].opens, rows[2].opens),
        ("Query.user", true, false)
    );
    assert_eq!(rows[1].details, "user(id: ID!, role: Role): User\nThe user");
    // A search looks at the operations, also in closed groups.
    assert_eq!(
        names(&schema().rows(&HashSet::new(), "NAM")),
        ["Mutation ", " rename User"]
    );
}

#[test]
fn an_answer_without_a_schema_is_explained() {
    let of = |v: Value| Schema::from_response(v.to_string().as_bytes()).unwrap_err();
    assert!(of(json!({"errors": [{"message": "introspection is off"}]}))
        .contains("introspection is off"));
    assert!(of(json!({"data": null})).contains("no schema"));
    assert!(Schema::from_response(b"<html>")
        .unwrap_err()
        .contains("no schema"));
}
