//! Compares URL handling with vectors produced by Postman's own libraries.
use harkara_model::url::{resolve_relative, Url};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../tests/golden/postman-vectors.json")).unwrap()
}

#[test]
fn urls_match_postman() {
    let mut bad = vec![];
    for v in vectors()["urls"].as_array().unwrap() {
        let url = Url::from_value(&v["input"]);
        let got = (
            url.to_string(),
            url.to_wire(false).href,
            url.to_wire(false).path_and_query,
            url.to_wire(true).path_and_query,
        );
        let want = ["string", "href", "path", "unencodedPath"].map(|k| v[k].as_str().unwrap());
        if (
            got.0.as_str(),
            got.1.as_str(),
            got.2.as_str(),
            got.3.as_str(),
        ) != (want[0], want[1], want[2], want[3])
        {
            bad.push(format!("{}\n  got  {got:?}\n  want {want:?}", v["input"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn relative_redirects_match_postman() {
    for v in vectors()["resolve"].as_array().unwrap() {
        let (base, rel) = (v["base"].as_str().unwrap(), v["relative"].as_str().unwrap());
        assert_eq!(
            resolve_relative(base, rel),
            v["result"].as_str().unwrap(),
            "relative {rel:?}"
        );
    }
}
