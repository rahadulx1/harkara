use harkara_formats::{import, Import};
use serde_json::{json, Value};

fn read(text: &str) -> (Value, Vec<String>) {
    let Import {
        mut collections, ..
    } = import(text).unwrap();
    let (c, report) = collections.remove(0);
    (
        c.to_value(),
        report.warnings.into_iter().map(|w| w.message).collect(),
    )
}
fn names(v: &Value) -> Vec<&str> {
    v["item"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect()
}

const PETS: &str = r##"
openapi: 3.0.3
info: {title: Pets, version: "1"}
servers:
  - url: https://{region}.pets.test/v1
    variables: {region: {default: eu}}
security: [{key: []}]
paths:
  /pets/{petId}:
    parameters:
      - {name: petId, in: path, required: true, description: Which pet, schema: {type: integer, example: 7}}
    get:
      tags: [pets]
      summary: Get a pet
      parameters:
        - {name: verbose, in: query, schema: {type: boolean}}
        - {name: fields, in: query, required: true, example: name, schema: {type: string}}
        - {name: X-Trace, in: header, schema: {type: string}}
      responses:
        "200":
          description: The pet
          content: {application/json: {schema: {$ref: "#/components/schemas/Pet"}}}
  /pets:
    post:
      tags: [pets]
      operationId: createPet
      security: [{token: []}]
      requestBody:
        content: {application/json: {schema: {$ref: "#/components/schemas/Pet"}}}
      responses: {}
  /login:
    post:
      summary: Log in
      security: []
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema: {type: object, properties: {user: {type: string, example: ann}}}
components:
  securitySchemes:
    key: {type: apiKey, in: header, name: X-Key}
    token: {type: http, scheme: bearer}
  schemas:
    Pet:
      type: object
      properties:
        name: {type: string, example: Rex}
        kind: {type: string, enum: [dog, cat]}
        born: {type: string, format: date}
        parent: {$ref: "#/components/schemas/Pet"}
        tags: {type: array, items: {type: string}}
"##;

#[test]
fn openapi_becomes_folders_requests_and_examples() {
    let (c, _) = read(PETS);
    assert_eq!(c["info"]["name"], "Pets");
    assert_eq!(
        c["variable"],
        json!([{"key": "baseUrl", "value": "https://eu.pets.test/v1"}])
    );
    assert_eq!(c["auth"]["type"], "apikey");
    assert_eq!(names(&c), ["pets", "Log in"]);
    let pets = &c["item"][0];
    assert_eq!(names(pets), ["Get a pet", "createPet"]);
    let get = &pets["item"][0]["request"];
    assert_eq!(get["url"]["raw"], "{{baseUrl}}/pets/:petId?fields=name");
    assert_eq!(
        get["url"]["variable"],
        json!([{"key": "petId", "value": "7", "description": "Which pet"}])
    );
    assert_eq!(
        get["url"]["query"][0],
        json!({"key": "verbose", "value": "true", "disabled": true})
    );
    assert_eq!(get["header"][0]["key"], "X-Trace");
    let example = &pets["item"][0]["response"][0];
    assert_eq!(
        (example["name"].as_str(), example["code"].as_u64()),
        (Some("The pet"), Some(200))
    );
    let body: Value = serde_json::from_str(example["body"].as_str().unwrap()).unwrap();
    // A type that contains itself stops instead of going on forever.
    assert_eq!(
        body,
        json!({"name": "Rex", "kind": "dog", "born": "2024-01-01", "parent": {}, "tags": ["string"]})
    );
    let create = &pets["item"][1]["request"];
    assert_eq!(create["auth"]["type"], "bearer");
    assert_eq!(create["body"]["options"]["raw"]["language"], "json");
    let login = &c["item"][1]["request"];
    assert_eq!(login["auth"]["type"], "noauth");
    assert_eq!(
        login["body"]["urlencoded"],
        json!([{"key": "user", "value": "ann"}])
    );
}

#[test]
fn swagger_2_uses_its_own_fields() {
    let (c, warnings) = read(&json!({"swagger": "2.0", "info": {"title": "Old"}, "host": "old.test", "basePath": "/api", "schemes": ["https"],
        "definitions": {"A": {"type": "object", "properties": {"n": {"type": "integer"}}}},
        "paths": {"/things": {"put": {"parameters": [{"in": "body", "name": "b", "schema": {"$ref": "#/definitions/A"}}]},
            "post": {"consumes": ["multipart/form-data"], "parameters": [{"in": "formData", "name": "f", "type": "file"}]},
            "get": {"parameters": [{"$ref": "other.yaml#/x"}]}}}}).to_string());
    assert_eq!(c["variable"][0]["value"], "https://old.test/api");
    // Without tags the first part of the path makes the folder.
    assert_eq!(names(&c), ["things"]);
    let r = |i: usize| &c["item"][0]["item"][i]["request"];
    assert_eq!(
        serde_json::from_str::<Value>(r(1)["body"]["raw"].as_str().unwrap()).unwrap(),
        json!({"n": 0})
    );
    assert_eq!(
        r(2)["body"]["formdata"],
        json!([{"key": "f", "type": "file", "src": null}])
    );
    assert!(
        warnings.iter().any(|w| w.contains("other.yaml")),
        "{warnings:?}"
    );
}

#[test]
fn a_schema_that_multiplies_itself_stays_small() {
    let mut schemas = json!({"L0": {"type": "string"}});
    for i in 1..30 {
        let r = json!({"$ref": format!("#/components/schemas/L{}", i - 1)});
        schemas[format!("L{i}")] =
            json!({"type": "object", "properties": {"a": r, "b": r, "c": r, "d": r}});
    }
    let (c, _) = read(&json!({"openapi": "3.1.0", "info": {"title": "x"}, "components": {"schemas": schemas}, "paths": {"/a": {"post":
        {"requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/L29"}}}}}}}}).to_string());
    assert!(c.to_string().len() < 1_000_000);
}

#[test]
fn har_entries_become_requests() {
    let (c, _) = read(&json!({"log": {"version": "1.2", "entries": [
        {"request": {"method": "GET", "url": "https://a.test/x?q=1", "headers": [{"name": ":authority", "value": "a.test"}, {"name": "Host", "value": "a.test"}, {"name": "Accept", "value": "*/*"}]}},
        {"request": {"method": "POST", "url": "https://a.test/f", "headers": [{"name": "content-length", "value": "3"}], "postData": {"mimeType": "application/x-www-form-urlencoded", "params": [{"name": "a", "value": "b%20c"}]}}},
        {"request": {"method": "POST", "url": "https://a.test/j", "headers": [], "postData": {"mimeType": "application/json", "text": "{\"a\":1}"}}}]}}).to_string());
    assert_eq!(names(&c), ["GET /x", "POST /f", "POST /j"]);
    let r = |i: usize| &c["item"][i]["request"];
    assert_eq!(r(0)["url"]["raw"], "https://a.test/x?q=1");
    assert_eq!(r(0)["header"], json!([{"key": "Accept", "value": "*/*"}]));
    assert_eq!(r(1)["header"], json!([]));
    assert_eq!(
        r(1)["body"]["urlencoded"],
        json!([{"key": "a", "value": "b c"}])
    );
    assert_eq!(r(2)["body"]["raw"], "{\"a\":1}");
}

#[test]
fn insomnia_4_exports() {
    let text = json!({"_type": "export", "__export_format": 4, "resources": [
        {"_id": "w", "_type": "workspace", "name": "Shop"},
        {"_id": "f", "_type": "request_group", "parentId": "w", "name": "Folder"},
        {"_id": "r", "_type": "request", "parentId": "f", "name": "List", "method": "GET", "url": "{{ _.host }}/list", "parameters": [{"name": "p", "value": "{{ page }}", "disabled": true}],
            "headers": [{"name": "X", "value": "{% uuid 'v4' %}"}], "authentication": {"type": "bearer", "token": "{{ _.t }}"}},
        {"_id": "g", "_type": "request", "parentId": "w", "name": "Graph", "method": "POST", "url": "h/g", "body": {"mimeType": "application/graphql", "text": "{\"query\":\"{a}\",\"variables\":{\"x\":1}}"}},
        {"_id": "e", "_type": "environment", "parentId": "w", "name": "Base", "data": {"host": "h", "deep": {"a": 1}}},
        {"_id": "s", "_type": "environment", "parentId": "e", "name": "Staging", "data": {"host": "s"}}]}).to_string();
    let found = import(&text).unwrap();
    assert_eq!(found.environments[0].name(), "Staging");
    let (c, warnings) = read(&text);
    assert_eq!(names(&c), ["Folder", "Graph"]);
    let list = &c["item"][0]["item"][0]["request"];
    assert_eq!(list["url"]["raw"], "{{host}}/list");
    assert_eq!(
        list["url"]["query"],
        json!([{"key": "p", "value": "{{page}}", "disabled": true}])
    );
    assert_eq!(list["auth"]["bearer"][0]["value"], "{{t}}");
    assert_eq!(c["item"][1]["request"]["body"]["graphql"]["query"], "{a}");
    assert_eq!(
        c["variable"],
        json!([{"key": "host", "value": "h"}, {"key": "deep.a", "value": "1"}])
    );
    assert!(warnings.iter().any(|w| w.contains("uuid")), "{warnings:?}");
}

#[test]
fn insomnia_5_exports() {
    let (c, _) = read("type: collection.insomnia.rest/5.0\nname: Five\ncollection:\n  - name: F\n    children:\n      - {name: R, url: \"{{ _.h }}/x\", method: PUT, body: {mimeType: application/json, text: '{}'}}\nenvironments:\n  name: Base\n  data: {h: host}\n");
    assert_eq!(
        (
            c["info"]["name"].as_str(),
            c["item"][0]["item"][0]["request"]["method"].as_str()
        ),
        (Some("Five"), Some("PUT"))
    );
    assert_eq!(c["variable"][0], json!({"key": "h", "value": "host"}));
}

#[test]
fn wsdl_operations_become_soap_requests() {
    let (c, _) = read(
        r#"<?xml version="1.0"?>
<w:definitions name="Calc" targetNamespace="urn:calc" xmlns:t="urn:calc" xmlns:w="http://schemas.xmlsoap.org/wsdl/" xmlns:s="http://schemas.xmlsoap.org/wsdl/soap/" xmlns:x="http://www.w3.org/2001/XMLSchema">
 <w:types><x:schema targetNamespace="urn:calc"><x:element name="Add"><x:complexType><x:sequence><x:element name="a" type="x:int"/><x:element name="b" type="x:int"/></x:sequence></x:complexType></x:element></x:schema></w:types>
 <w:message name="AddIn"><w:part name="p" element="t:Add"/></w:message>
 <w:portType name="P"><w:operation name="Add"><w:input message="t:AddIn"/></w:operation></w:portType>
 <w:binding name="B" type="t:P"><s:binding transport="http://schemas.xmlsoap.org/soap/http"/><w:operation name="Add"><s:operation soapAction="urn:calc#Add"/></w:operation></w:binding>
 <w:service name="S"><w:port name="X" binding="t:B"><s:address location="http://calc.test/soap"/></w:port></w:service>
</w:definitions>"#,
    );
    assert_eq!(
        (c["info"]["name"].as_str(), names(&c)),
        (Some("Calc"), vec!["Add"])
    );
    let r = &c["item"][0]["request"];
    assert_eq!(
        (r["method"].as_str(), r["url"]["raw"].as_str()),
        (Some("POST"), Some("http://calc.test/soap"))
    );
    assert_eq!(
        r["header"],
        json!([{"key": "Content-Type", "value": "text/xml; charset=utf-8"}, {"key": "SOAPAction", "value": "\"urn:calc#Add\""}])
    );
    let body = r["body"]["raw"].as_str().unwrap();
    assert!(
        body.contains("<Add xmlns=\"urn:calc\">")
            && body.contains("<a>0</a>")
            && body.contains("http://schemas.xmlsoap.org/soap/envelope/"),
        "{body}"
    );
}

#[test]
fn a_postman_dump_brings_everything() {
    let c = |n: &str| json!({"info": {"name": n}, "item": []});
    let found = import(&json!({"version": 1, "collections": [c("A"), c("B")], "environments": [{"name": "E", "values": []}], "globals": [{"key": "g", "value": "1"}]}).to_string()).unwrap();
    assert_eq!(found.collections.len(), 2);
    assert_eq!(
        found
            .environments
            .iter()
            .map(|e| e.name().to_owned())
            .collect::<Vec<_>>(),
        ["E", "Globals"]
    );
}

#[test]
fn other_text_is_refused() {
    for text in ["nonsense", "{}", "a: 1", "<html/>", ""] {
        assert!(import(text).is_err(), "{text}");
    }
}

#[test]
fn yaml_words_are_not_booleans() {
    let text = "openapi: 3.0.0\ninfo: {title: n}\nservers: [{url: http://h}]\npaths:\n  /x:\n    get:\n      summary: yes\n      parameters: [{name: n, in: query, required: true, example: no}]\n";
    let found = harkara_formats::import(text).unwrap();
    let v = harkara_formats::export_v21(&found.collections[0].0);
    assert_eq!(v["info"]["name"], "n");
    assert_eq!(v["item"][0]["name"], "yes");
    assert_eq!(v["item"][0]["request"]["url"]["query"][0]["key"], "n");
}
