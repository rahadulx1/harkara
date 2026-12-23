use harkara_formats::import_collection;
use harkara_store::{HistoryEntry, Kind, MemoryKey, Place, Store, StoreError, Vault, Wanted};
use serde_json::{json, Value};

const EDGE: &str = include_str!("../../../tests/corpus/edge-cases.postman_collection.json");

fn store() -> (Store, String) {
    let s = Store::in_memory().unwrap();
    let w = s.workspaces().unwrap()[0].id.clone();
    (s, w)
}
fn small() -> harkara_model::Collection {
    let r = |n: &str| json!({"name": n, "request": {"method": "POST", "url": format!("https://api.test/{n}")}});
    harkara_model::Collection::from_value(json!({"info": {"name": "C"}, "item": [r("a"), {"name": "F", "item": [r("b"), r("c")]}, r("d")]})).unwrap()
}
fn names(s: &Store, c: &str) -> Vec<String> {
    s.tree(c)
        .unwrap()
        .iter()
        .map(|r| format!("{}{}", "-".repeat(r.depth), r.name))
        .collect()
}
fn id(s: &Store, c: &str, name: &str) -> String {
    s.tree(c)
        .unwrap()
        .into_iter()
        .find(|r| r.name == name)
        .unwrap()
        .id
}

#[test]
fn a_collection_survives_storage_unchanged() {
    let (mut s, w) = store();
    let original: Value = serde_json::from_str(EDGE).unwrap();
    let id = s
        .add_collection(&w, &import_collection(EDGE).unwrap().0)
        .unwrap();
    assert_eq!(s.collection(&id).unwrap().to_value(), original);
}

#[test]
fn the_tree_lists_rows_in_order_without_contents() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    assert_eq!(names(&s, &c), ["a", "F", "-b", "-c", "d"]);
    let rows = s.tree(&c).unwrap();
    assert_eq!(
        (rows[0].kind, rows[0].method.as_str(), rows[1].kind),
        (Kind::Request, "POST", Kind::Folder)
    );
}

#[test]
fn items_move_within_and_between_folders() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    let i = |s: &Store, n: &str| id(s, &c, n);
    s.move_item(&i(&s, "d"), Place::Before(&i(&s, "a")))
        .unwrap();
    assert_eq!(names(&s, &c), ["d", "a", "F", "-b", "-c"]);
    s.move_item(&i(&s, "a"), Place::After(&i(&s, "b"))).unwrap();
    assert_eq!(names(&s, &c), ["d", "F", "-b", "-a", "-c"]);
    s.move_item(&i(&s, "c"), Place::EndOfCollection(&c))
        .unwrap();
    s.move_item(&i(&s, "d"), Place::EndOfFolder(&i(&s, "F")))
        .unwrap();
    assert_eq!(names(&s, &c), ["F", "-b", "-a", "-d", "c"]);
    // Halving the gap this often would run out of precision without renumbering.
    for _ in 0..200 {
        s.move_item(&i(&s, "d"), Place::After(&i(&s, "b"))).unwrap();
        s.move_item(&i(&s, "a"), Place::After(&i(&s, "b"))).unwrap();
    }
    assert_eq!(names(&s, &c), ["F", "-b", "-a", "-d", "c"]);
}

#[test]
fn a_folder_cannot_move_into_itself() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    let (f, b) = (id(&s, &c, "F"), id(&s, &c, "b"));
    assert!(matches!(
        s.move_item(&f, Place::After(&b)),
        Err(StoreError::IntoItself)
    ));
    assert!(matches!(
        s.move_item(&f, Place::EndOfFolder(&f)),
        Err(StoreError::IntoItself)
    ));
    assert_eq!(names(&s, &c), ["a", "F", "-b", "-c", "d"]);
}

#[test]
fn items_can_be_added_changed_and_deleted() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    let f = id(&s, &c, "F");
    let new = s
        .add_item(
            Place::EndOfFolder(&f),
            &json!({"name": "new", "request": {"method": "PUT", "url": "x"}}),
        )
        .unwrap();
    s.set_item(
        &new,
        &json!({"name": "renamed", "request": {"method": "PATCH", "url": "y"}, "future": 1}),
    )
    .unwrap();
    assert_eq!(s.item(&new).unwrap()["future"], 1);
    assert_eq!(s.tree(&c).unwrap()[4].method, "PATCH");
    s.delete_item(&f).unwrap();
    assert_eq!(names(&s, &c), ["a", "d"]);
    assert!(matches!(s.item(&new), Err(StoreError::NotFound)));
    s.delete_collection(&c).unwrap();
    assert!(s.collections(&w).unwrap().is_empty());
    assert!(s.search("renamed", 10).unwrap().is_empty());
}

#[test]
fn duplicating_a_folder_copies_its_contents() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    s.duplicate_item(&id(&s, &c, "F")).unwrap();
    assert_eq!(
        names(&s, &c),
        ["a", "F", "-b", "-c", "F Copy", "-b", "-c", "d"]
    );
}

#[test]
fn search_finds_names_urls_and_bodies() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    s.set_item(&id(&s, &c, "b"), &json!({"name": "b", "request": {"url": "https://x.test/Users", "body": {"mode": "raw", "raw": "needle"}}})).unwrap();
    let found = |q: &str| {
        s.search(q, 10)
            .unwrap()
            .into_iter()
            .map(|h| h.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(found("needle"), ["b"]);
    assert_eq!(found("users"), ["b"]);
    assert_eq!(found("api.test/a"), ["a"]);
    assert_eq!(found("d"), ["d"], "short queries work too");
    assert!(found("\" OR *").is_empty(), "query syntax is plain text");
    assert!(found("%").is_empty());
}

#[test]
fn environments_keep_local_values_apart() {
    let (mut s, w) = store();
    let file = json!({"name": "E", "values": [{"key": "k", "value": "shared"}], "future": true});
    let e = s.add_environment(&w, &file).unwrap();
    s.set_local_values(&e, &json!({"k": "mine"})).unwrap();
    let env = s.environment(&e).unwrap();
    assert_eq!(env.scope().get("k"), Some(&json!("mine")));
    assert_eq!(env.to_value(), file);
    assert_eq!(s.environments(&w).unwrap()[0].name, "E");
    s.delete_environment(&e).unwrap();
    assert!(s.environments(&w).unwrap().is_empty());
}

#[test]
fn history_is_newest_first_and_limited() {
    let (mut s, w) = store();
    for i in 0..5 {
        let entry = HistoryEntry {
            method: "GET".into(),
            url: format!("u{i}"),
            status: Some(200),
            at: 1000 + i,
            request: json!({"n": i}),
            ..Default::default()
        };
        s.add_history(&w, &entry).unwrap();
    }
    s.prune_history(3, 1003).unwrap();
    let urls: Vec<_> = s
        .history(&w, 10)
        .unwrap()
        .into_iter()
        .map(|h| h.url)
        .collect();
    assert_eq!(urls, ["u4", "u3"]);
}

#[test]
fn tabs_settings_and_cookies_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("harkara.db");
    let mut s = Store::open(&path).unwrap();
    let w = s.workspaces().unwrap()[0].id.clone();
    s.save_tabs(&w, &[json!({"draft": 1}), json!({"draft": 2})])
        .unwrap();
    s.save_tabs(&w, &[json!({"draft": 2})]).unwrap();
    s.set_setting("theme", &json!("dark")).unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.tabs(&w).unwrap(), [json!({"draft": 2})]);
    assert_eq!(s.setting("theme").unwrap(), Some(json!("dark")));
    assert_eq!(s.setting("nope").unwrap(), None);
}

#[test]
fn a_newer_database_is_refused_and_upgrades_are_backed_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.db");
    drop(Store::open(&path).unwrap());
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.pragma_update(None, "user_version", 999).unwrap();
    assert!(matches!(Store::open(&path), Err(StoreError::Newer(999))));
    raw.execute_batch(
        "DROP TABLE vault; ALTER TABLE collections DROP COLUMN local; PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(raw);
    drop(Store::open(&path).unwrap());
    assert!(dir.path().join("h.db.v1.bak").exists());
}

#[test]
fn vault_secrets_are_encrypted_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.db");
    let mut s = Store::open(&path).unwrap();
    let key = MemoryKey::default();
    let mut vault = Vault::open(&mut s, &key).unwrap();
    vault.set("api", "hunter2-secret").unwrap();
    vault.set("api", "hunter3-secret").unwrap();
    assert_eq!(
        vault.get("api").unwrap().as_deref().map(|s| s.as_str()),
        Some("hunter3-secret")
    );
    assert_eq!(vault.names().unwrap(), ["api"]);
    drop(s);
    let files = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|f| std::fs::read(f.unwrap().path()).unwrap());
    for bytes in files {
        assert!(!bytes.windows(6).any(|w| w == b"hunter"));
    }
    let mut s = Store::open(&path).unwrap();
    assert!(
        Vault::open(&mut s, &MemoryKey::default())
            .unwrap()
            .get("api")
            .is_err(),
        "another key must fail"
    );
    let mut vault = Vault::open(&mut s, &key).unwrap();
    vault.remove("api").unwrap();
    assert!(vault.get("api").unwrap().is_none());
}

#[test]
fn five_thousand_requests_import_quickly() {
    let (mut s, w) = store();
    let items: Vec<_> = (0..5000).map(|i| json!({"name": format!("r{i}"), "request": {"method": "GET", "url": format!("https://h/{i}"), "body": {"mode": "raw", "raw": "x".repeat(500)}}})).collect();
    let text = json!({"info": {"name": "big", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"}, "item": items}).to_string();
    let start = std::time::Instant::now();
    let c = s
        .add_collection(&w, &import_collection(&text).unwrap().0)
        .unwrap();
    assert_eq!(s.tree(&c).unwrap().len(), 5000);
    assert!(
        start.elapsed().as_secs_f32() < 2.0 * if cfg!(debug_assertions) { 3.0 } else { 1.0 },
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn an_item_can_be_loaded_with_only_its_parents() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    let edited = json!({"name": "edited", "request": "http://x"});
    let context = s.context_of(&id(&s, &c, "c"), &edited).unwrap();
    assert_eq!(
        context.to_value(),
        json!({"info": {"name": "C"}, "item": [{"name": "F", "item": [edited]}]})
    );
}

#[test]
fn collections_keep_local_values_out_of_the_export() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    assert!(s.collection_local(&c).unwrap().is_empty());
    let local = json!({"k": 1}).as_object().unwrap().clone();
    s.set_collection_local(&c, &local).unwrap();
    assert_eq!(s.collection_local(&c).unwrap(), local);
    assert_eq!(s.collection(&c).unwrap().to_value(), small().to_value());
}

#[test]
fn local_values_of_an_environment_can_be_read_back() {
    let (mut s, w) = store();
    let e = s
        .add_environment(&w, &json!({"name": "E", "values": []}))
        .unwrap();
    s.set_local_values(&e, &json!({"k": "mine"})).unwrap();
    assert_eq!(s.environment_local(&e).unwrap()["k"], "mine");
}

#[test]
fn contents_can_be_replaced_without_losing_rows() {
    let (mut s, w) = store();
    let c = s.add_collection(&w, &small()).unwrap();
    let (a, b, f) = (id(&s, &c, "a"), id(&s, &c, "b"), id(&s, &c, "F"));
    let new = |id: Option<&String>, content: Option<Value>, items: Vec<Wanted>| Wanted {
        id: id.cloned(),
        content,
        items,
    };
    let request = |name: &str| Some(json!({"name": name, "request": "https://new.test"}));
    // `b` leaves its folder, `c` and `d` disappear, `a` changes and `e` is new.
    let wanted = vec![
        new(Some(&b), None, vec![]),
        new(Some(&f), None, vec![new(None, request("e"), vec![])]),
        new(Some(&a), request("a2"), vec![]),
    ];
    s.replace_items(&c, &wanted).unwrap();
    assert_eq!(names(&s, &c), ["b", "F", "-e", "a2"]);
    assert_eq!((id(&s, &c, "b"), id(&s, &c, "a2")), (b, a));
    assert_eq!(s.search("new.test", 9).unwrap().len(), 2);
    assert!(s.search("api.test/d", 9).unwrap().is_empty());
    // A row of another collection is refused.
    let other = s.add_collection(&w, &small()).unwrap();
    let foreign = id(&s, &other, "a");
    assert!(s
        .replace_items(&c, &[new(Some(&foreign), None, vec![])])
        .is_err());
    assert_eq!(names(&s, &c).len(), 4);
}
