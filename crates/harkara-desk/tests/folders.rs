use harkara_desk::folders::{Link, Side};
use harkara_formats::v3;
use harkara_store::{Place, Store};
use serde_json::{json, Value};
use std::path::Path;

struct Case {
    dir: tempfile::TempDir,
    store: Store,
    id: String,
    link: Link,
}

const REQUEST: &str = "$kind: http-request\nurl: http://x\nmethod: GET\n";

impl Case {
    /// A linked collection with the requests `a` and `b`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (name, order) in [("a", 1000), ("b", 2000)] {
            put(
                dir.path(),
                &format!("{name}.request.yaml"),
                &format!("{REQUEST}order: {order}\n"),
            );
        }
        let mut store = Store::in_memory().unwrap();
        let workspace = store.workspaces().unwrap()[0].id.clone();
        let (id, link, _) = Link::open(&mut store, &workspace, dir.path()).unwrap();
        Self {
            dir,
            store,
            id,
            link,
        }
    }
    fn sync(&mut self) -> harkara_desk::folders::Synced {
        self.link.sync(&mut self.store, &self.id, None).unwrap()
    }
    fn row(&self, name: &str) -> String {
        let rows = self.store.tree(&self.id).unwrap();
        rows.into_iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .id
    }
    fn names(&self) -> Vec<String> {
        self.store
            .tree(&self.id)
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect()
    }
    fn set_url(&mut self, name: &str, url: &str) {
        let id = self.row(name);
        let mut item = self.store.item(&id).unwrap();
        item["request"]["url"] = url.into();
        self.store.set_item(&id, &item).unwrap();
    }
    fn url(&self, name: &str) -> Value {
        let item = self.store.item(&self.row(name)).unwrap();
        item["request"]["url"]
            .get("raw")
            .cloned()
            .unwrap_or(item["request"]["url"].clone())
    }
    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap()
    }
}

fn put(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn opening_a_folder_changes_no_file() {
    let mut c = Case::new();
    let before = v3::read_folder(c.dir.path()).unwrap();
    let done = c.sync();
    assert_eq!(
        (done.changed.len(), done.written, done.conflicts.len()),
        (0, 0, 0)
    );
    assert_eq!(v3::read_folder(c.dir.path()).unwrap(), before);
    assert_eq!(c.names(), ["a", "b"]);
}

#[test]
fn a_change_goes_to_the_other_side() {
    let mut c = Case::new();
    let (a, b) = (c.row("a"), c.row("b"));
    c.set_url("a", "http://mine");
    put(
        c.dir.path(),
        "b.request.yaml",
        &format!("# a comment\n{}", REQUEST.replace("//x", "//theirs")),
    );
    put(c.dir.path(), "sub/new.request.yaml", REQUEST);
    let done = c.sync();
    assert_eq!(done.changed, std::slice::from_ref(&b));
    assert_eq!(done.written, 1);
    assert!(c.file("a.request.yaml").contains("url: http://mine\n"));
    assert!(
        c.file("b.request.yaml").starts_with("# a comment"),
        "untouched files keep comments"
    );
    assert_eq!(c.url("b"), "http://theirs");
    // Rows stay the same, so open tabs keep working.
    assert_eq!((c.row("a"), c.row("b")), (a, b));
    assert_eq!(c.names(), ["a", "b", "sub", "new"]);
    let again = c.sync();
    assert_eq!((again.changed.len(), again.written), (0, 0));
}

#[test]
fn new_renamed_and_deleted_requests_reach_the_folder() {
    let mut c = Case::new();
    let id = c.id.clone();
    c.store
        .add_item(
            Place::EndOfCollection(&id),
            &json!({"name": "n", "request": "http://n"}),
        )
        .unwrap();
    let a = c.row("a");
    let mut item = c.store.item(&a).unwrap();
    item["name"] = "z/z".into();
    c.store.set_item(&a, &item).unwrap();
    let b = c.row("b");
    c.store.delete_item(&b).unwrap();
    c.sync();
    let files: Vec<_> = v3::read_folder(c.dir.path()).unwrap().into_keys().collect();
    assert_eq!(files, ["n.request.yaml", "z-z.request.yaml"]);
}

#[test]
fn files_that_disappear_remove_their_requests() {
    let mut c = Case::new();
    std::fs::remove_file(c.dir.path().join("a.request.yaml")).unwrap();
    c.sync();
    assert_eq!(c.names(), ["b"]);
}

#[test]
fn edits_on_both_sides_wait_for_a_decision() {
    for side in [Side::Mine, Side::Folder] {
        let mut c = Case::new();
        c.set_url("a", "http://mine");
        c.set_url("b", "http://b2");
        put(
            c.dir.path(),
            "a.request.yaml",
            &REQUEST.replace("//x", "//theirs"),
        );
        for _ in 0..2 {
            let done = c.sync();
            assert_eq!(done.conflicts, ["a.request.yaml"]);
            // Neither side is lost, and the rest is not held up.
            assert_eq!(c.url("a"), "http://mine");
            assert!(c.file("a.request.yaml").contains("theirs"));
            assert!(c.file("b.request.yaml").contains("b2"));
        }
        let done = c.link.sync(&mut c.store, &c.id, Some(side)).unwrap();
        assert!(done.conflicts.is_empty());
        let expected = if side == Side::Mine {
            "http://mine"
        } else {
            "http://theirs"
        };
        assert_eq!(c.url("a"), expected);
        assert!(c.file("a.request.yaml").contains(expected));
        assert!(c.sync().conflicts.is_empty());
    }
}

#[test]
fn deleting_here_what_changed_there_is_a_conflict() {
    let mut c = Case::new();
    let a = c.row("a");
    c.store.delete_item(&a).unwrap();
    put(
        c.dir.path(),
        "a.request.yaml",
        &REQUEST.replace("//x", "//theirs"),
    );
    assert_eq!(c.sync().conflicts, ["a.request.yaml"]);
    c.link
        .sync(&mut c.store, &c.id, Some(Side::Folder))
        .unwrap();
    assert_eq!(c.url("a"), "http://theirs");
}

#[test]
fn a_missing_or_broken_folder_deletes_nothing() {
    let mut c = Case::new();
    put(
        c.dir.path(),
        "a.request.yaml",
        "<<<<<<< HEAD\nurl: 1\n=======\nurl: 2\n>>>>>>> x\n",
    );
    let e = c
        .link
        .sync(&mut c.store, &c.id, None)
        .unwrap_err()
        .to_string();
    assert!(e.contains("a.request.yaml"), "{e}");
    assert_eq!(c.names(), ["a", "b"]);

    let mut c = Case::new();
    for f in ["a", "b"] {
        std::fs::remove_file(c.dir.path().join(format!("{f}.request.yaml"))).unwrap();
    }
    assert!(c.link.sync(&mut c.store, &c.id, None).is_err());
    std::fs::remove_dir_all(c.dir.path()).unwrap();
    assert!(c.link.sync(&mut c.store, &c.id, None).is_err());
    assert_eq!(c.names(), ["a", "b"]);
}

#[test]
fn a_collection_is_saved_only_to_an_empty_folder() {
    let mut store = Store::in_memory().unwrap();
    let workspace = store.workspaces().unwrap()[0].id.clone();
    let c = json!({"info": {"name": "C"}, "variable": [{"key": "s", "value": "hidden", "type": "secret"}], "item": [{"name": "r", "request": "http://x"}]});
    let c = harkara_model::Collection::from_value(c).unwrap();
    let id = store.add_collection(&workspace, &c).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("new");
    let (mut link, report) = Link::create(&mut store, &id, &target).unwrap();
    assert!(report.warnings.iter().any(|w| w.message.contains("secret")));
    assert!(target.join("r.request.yaml").exists());
    assert!(Link::create(&mut store, &id, &target).is_err());

    // Secrets stay here, also when someone else changes the variables.
    let definition = target.join(".resources/definition.yaml");
    let text = std::fs::read_to_string(&definition).unwrap();
    assert!(!text.contains("hidden"));
    std::fs::write(&definition, text.replace("name: C", "name: D")).unwrap();
    link.sync(&mut store, &id, None).unwrap();
    let fields = store.collection_fields(&id).unwrap();
    assert_eq!(
        (&fields["info"]["name"], &fields["variable"][0]["value"]),
        (&json!("D"), &json!("hidden"))
    );

    // What is stored between runs is enough to go on.
    let mut link = Link::from_value(&link.to_value()).unwrap();
    assert_eq!(link.sync(&mut store, &id, None).unwrap().written, 0);
}
