use harkara_formats::v3::{self, Files, Written};
use serde_json::{json, Value};
use std::path::PathBuf;

fn golden() -> PathBuf {
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/golden/v3").into()
}

fn probe() -> Value {
    let text = std::fs::read_to_string(golden().join("probe.postman_collection.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn files(list: &[(&str, &str)]) -> Files {
    list.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn find<'a>(c: &'a Value, name: &str) -> &'a Value {
    let items = c["item"].as_array().unwrap();
    items
        .iter()
        .find(|i| i["name"] == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

/// Without what only says where something was stored.
fn plain(mut c: Value) -> Value {
    fn strip(v: &mut Value) {
        match v {
            Value::Object(m) => {
                m.shift_remove("_v3");
                m.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut c);
    c
}

/// The files that Postman's own CLI 1.104.0 wrote for the same collection.
#[test]
fn postmans_files_and_ours_mean_the_same() {
    let (mut theirs, report) =
        v3::read("probe", &v3::read_folder(&golden().join("probe")).unwrap()).unwrap();
    assert!(
        report
            .warnings
            .iter()
            .all(|w| w.message.contains("only one script")),
        "{report:?}"
    );
    let Written { files: written, .. } = v3::write(&probe());
    let (mut ours, _) = v3::read("probe", &written).unwrap();
    // Postman turns disabled scripts on, and names the reserved file `CON` just `-`.
    for c in [&mut theirs, &mut ours] {
        for i in c["item"].as_array_mut().unwrap() {
            if i["name"] == "Url parts" {
                // Postman's linter refuses its own address here, because it lists a disabled entry.
                i["request"]["url"]["raw"] = Value::Null;
            }
            // Credentials have no order.
            if let Some(list) = i
                .pointer_mut("/request/auth/oauth2")
                .and_then(Value::as_array_mut)
            {
                list.sort_by_key(|c| c["key"].to_string());
            }
            // Postman also loses a space at the end.
            i["name"] = i["name"].as_str().unwrap().trim_end().into();
            // Several scripts of one kind, which its linter refuses, become one here.
            if i["name"] == "disabled script" || i["name"] == "scripts" {
                i.as_object_mut().unwrap().shift_remove("event");
            }
        }
    }
    let (theirs, ours) = (plain(theirs), plain(ours));
    let names = |c: &Value| {
        c["item"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&theirs), names(&ours));
    for (a, b) in theirs["item"]
        .as_array()
        .unwrap()
        .iter()
        .zip(ours["item"].as_array().unwrap())
    {
        assert_eq!(a, b);
    }
    assert_eq!(theirs["auth"], ours["auth"]);
    assert_eq!(theirs["event"], ours["event"]);
    let paths: Vec<_> = v3::read_folder(&golden().join("probe"))
        .unwrap()
        .into_keys()
        .filter(|p| p != "-.request.yaml")
        .collect();
    for p in paths {
        assert!(
            written.contains_key(&p),
            "{p} is missing in {:?}",
            written.keys()
        );
    }
}

#[test]
fn a_collection_survives_the_way_to_files_and_back() {
    let Written { files, .. } = v3::write(&probe());
    let (c, _) = v3::read("x", &files).unwrap();
    assert_eq!(v3::write(&c).files, files);
    assert_eq!(c["info"]["name"], "Probe / one");
    let url = find(&c, "Url parts");
    assert_eq!(url["request"]["description"], "Desc **x**");
    assert_eq!(
        url["request"]["header"][1],
        json!({"key": "B", "value": "2", "disabled": true, "description": "hd"})
    );
    let query = &url["request"]["url"]["query"];
    assert_eq!(
        query[1],
        json!({"key": "d", "value": "2", "disabled": true})
    );
    assert_eq!(
        url["request"]["url"]["raw"],
        "https://a.test:8/:id/b?q=1&n#frag"
    );
    assert_eq!(
        find(&c, "raw ws")["request"]["body"]["raw"],
        "  a\n\nb  \n\n"
    );
    let example = &find(&c, "examples")["response"][0];
    assert_eq!(
        (&example["code"], &example["body"]),
        (&json!(200), &json!("{\"ok\":true}"))
    );
    assert_eq!(example["originalRequest"]["url"]["raw"], "http://a.test/o");
    let settings = &find(&c, "settings")["protocolProfileBehavior"];
    assert_eq!(
        settings["disabledSystemHeaders"],
        json!({"user-agent": true})
    );
}

#[test]
fn what_the_format_cannot_hold_is_reported() {
    let Written { files, report, .. } = v3::write(&probe());
    let all: Vec<_> = report
        .warnings
        .iter()
        .map(|w| format!("{}: {}", w.path, w.message))
        .collect();
    for expected in [
        "disabled script",
        "disabled body",
        "disableBodyPruning",
        "description of the variable desc",
        "value of the secret sec",
    ] {
        assert!(
            all.iter().any(|w| w.contains(expected)),
            "{expected}: {all:?}"
        );
    }
    assert!(!files[".resources/definition.yaml"].contains("value: s\n"));
    assert!(!files["disabled script.request.yaml"].contains("scripts"));
}

#[test]
fn hand_written_files_are_read() {
    let (c, report) = v3::read("shop", &files(&[
        (".resources/definition.yaml", "$kind: collection\nvariables: {base: http://x, n: 5}\nauth: [{id: a, name: a, type: basic, credentials: {username: u}}]\n"),
        ("get-book.request.yaml", "$kind: http-request\nname: 'get book by :id'\nmethod: GET\nurl: '{{base}}/books/:id'\norder: 2000\nheaders: {Accept: text/html}\npathVariables:\n  - {key: id, value: '1'}\nfuture: {a: 1}\n"),
        ("first.request.yaml", "$kind: http-request\nurl: http://x/?a=b\norder: 500\nauth: {type: inherit}\n"),
        ("last.request.yaml", "$kind: http-request\nurl: x\n"),
        ("gq.request.yaml", "$kind: graphql-request\nurl: http://g\nquery: '{a}'\nvariables: '{}'\norder: 3000\n"),
        ("ws.request.yaml", "$kind: websocket-request\nurl: ws://x\n"),
        ("sub/deep/in.request.yaml", "$kind: http-request\nurl: x\n"),
        ("notes.yaml", "whatever: 1\n"),
    ])).unwrap();
    let names: Vec<_> = c["item"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["first", "get book by :id", "gq", "last", "sub"]);
    assert_eq!(c["info"]["name"], "shop");
    assert_eq!(c["variable"][1], json!({"key": "n", "value": "5"}));
    assert_eq!(
        c["auth"],
        json!({"type": "basic", "basic": [{"key": "username", "value": "u", "type": "string"}]})
    );
    assert!(c["item"][0]["request"].get("auth").is_none());
    assert_eq!(c["item"][0]["request"]["url"]["query"][0]["key"], "a");
    assert_eq!(c["item"][2]["request"]["body"]["graphql"]["query"], "{a}");
    assert_eq!(c["item"][4]["item"][0]["item"][0]["name"], "in");
    assert!(report.warnings.iter().any(|w| w.path == "ws.request.yaml"));

    // Files keep their names, order and unknown fields.
    let Written { files: written, .. } = v3::write(&c);
    let book = &written["get-book.request.yaml"];
    assert!(
        book.contains("order: 2000\n")
            && book.contains("future:")
            && book.contains("name: get book by :id"),
        "{book}"
    );
    assert!(written["first.request.yaml"].contains("order: 500\n"));
}

#[test]
fn a_new_request_goes_between_without_renumbering() {
    let (mut c, _) = v3::read(
        "x",
        &files(&[
            (
                "a.request.yaml",
                "$kind: http-request\nurl: x\norder: 1000\n",
            ),
            (
                "b.request.yaml",
                "$kind: http-request\nurl: x\norder: 2000\n",
            ),
        ]),
    )
    .unwrap();
    c["item"]
        .as_array_mut()
        .unwrap()
        .insert(1, json!({"name": "new", "request": {"url": "x"}}));
    let Written { files: written, .. } = v3::write(&c);
    assert!(written["new.request.yaml"].contains("order: 1500\n"));
    assert!(written["b.request.yaml"].contains("order: 2000\n"));
}

#[test]
fn unreadable_files_name_the_file() {
    let e = v3::read(
        "x",
        &files(&[("a/b.request.yaml", "<<<<<<< HEAD\nurl: x\n=======\n")]),
    )
    .unwrap_err();
    assert!(e.to_string().contains("a/b.request.yaml"), "{e}");
}

#[test]
fn text_keeps_its_exact_form() {
    for text in [
        "",
        " ",
        "a",
        "true",
        "null",
        "1",
        "1e3",
        "0x1f",
        "2020-01-01",
        "~",
        "- a",
        "a: b",
        "a #b",
        "#",
        "'",
        "\"",
        "\t",
        "a\n",
        "a\n\n",
        "\na",
        " a\nb",
        "a \nb",
        "a\r\nb",
        "é\u{1F600}",
        "\u{7f}\u{85}\u{2028}",
        "{{x}}",
        "[1]",
        "@a",
        "%a",
        "yes",
        "No",
        "=",
        "<<",
        "a:",
        "---",
        "...",
        "a\n---\nb",
        "?",
        "\\",
        "\u{feff}x",
        "\n",
        "x\n \n",
        "=\n",
        "\u{0}",
    ] {
        let c = json!({"info": {"name": "c"}, "item": [{"name": "r", "request": {"url": "x", "body": {"mode": "raw", "raw": text}}}]});
        let Written { files: written, .. } = v3::write(&c);
        let (back, _) = v3::read("c", &written).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        assert_eq!(
            back["item"][0]["request"]["body"]["raw"], text,
            "{}",
            written["r.request.yaml"]
        );
    }
}

#[test]
fn names_cannot_leave_the_folder() {
    let item =
        |name: &str| json!({"name": name, "item": [{"name": name, "request": {"url": "x"}}]});
    let c = json!({"info": {"name": "c"}, "item": [item(".."), item("../../x"), item("/etc"), item(".resources"), item("a\\..\\b"), item("a\u{0}b"), item("NUL")]});
    for path in v3::write(&c).files.keys() {
        let parts: Vec<_> = path.split('/').collect();
        assert!(
            !path.starts_with('/')
                && !path.contains(['\\', '\0'])
                && !parts.contains(&"..")
                && !parts.contains(&""),
            "{path}"
        );
    }
    let (back, _) = v3::read("c", &v3::write(&c).files).unwrap();
    assert_eq!(back["item"].as_array().unwrap().len(), 7);
    assert_eq!(back["item"][3]["name"], ".resources");
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let (root, outside) = (dir.path().join("c"), dir.path().join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        outside.join("s.request.yaml"),
        "$kind: http-request\nurl: secret\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    assert!(v3::read_folder(&root).unwrap().is_empty());
    assert!(v3::write_file(&root, "link/x.request.yaml", Some("a")).is_err());
    assert!(!outside.join("x.request.yaml").exists());
    v3::write_file(&root, "a/b/x.request.yaml", Some("text")).unwrap();
    assert_eq!(
        v3::read_folder(&root).unwrap()["a/b/x.request.yaml"],
        "text"
    );
    // Removing the last file also removes the folders it needed.
    v3::write_file(&root, "a/b/x.request.yaml", None).unwrap();
    assert!(!root.join("a").exists() && root.exists());
}

#[test]
fn every_item_has_a_path_in_the_order_of_the_sidebar() {
    let item = |name: &str| json!({"name": name, "request": "x"});
    let c = json!({"info": {"name": "c"}, "item": [item("b"), {"name": "f", "item": [item("x"), {"name": "g", "item": []}]}, item("a")]});
    assert_eq!(
        v3::write(&c).paths,
        [
            "b.request.yaml",
            "f/",
            "f/x.request.yaml",
            "f/g/",
            "a.request.yaml"
        ]
    );
}

#[test]
fn environments_are_read() {
    let e = v3::read_environment("dev", "name: Dev\nvalues:\n  - key: a\n    value: 'n'\n  - {key: s, secret: true}\n  - {key: off, value: x, disabled: true}\n").unwrap();
    assert_eq!(e["name"], "Dev");
    assert_eq!(
        e["values"][0],
        json!({"key": "a", "value": "n", "enabled": true, "type": "default"})
    );
    assert_eq!(
        e["values"][1],
        json!({"key": "s", "value": "", "enabled": true, "type": "secret"})
    );
    assert_eq!(e["values"][2]["enabled"], false);
    assert_eq!(
        v3::read_environment("dev", "values: []").unwrap()["name"],
        "dev"
    );
    assert!(v3::read_environment("dev", "a: 1").is_err());
}
