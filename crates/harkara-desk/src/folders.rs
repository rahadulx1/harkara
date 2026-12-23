//! Collections that live in a folder of YAML files, for example in a Git repository.
//!
//! The database stays what the window works with. After every change on either side, both are
//! compared file by file with how they were after the last time. What only one side changed goes
//! to the other one. Files that both changed wait for the user.

use harkara_formats::{
    v3::{self, Files},
    Report,
};
use harkara_model::Collection;
use harkara_store::{Store, Wanted};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    error::Error,
    path::{Path, PathBuf},
};

type Failure = Box<dyn Error + Send + Sync>;
type Hash = Option<String>;

/// Whose version of the files in a conflict to keep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Side {
    Mine,
    Folder,
}

/// One file as it was after the last sync. Both are kept, because a file written by hand or by
/// Postman looks different from what Harkara would write for the same request.
#[derive(Debug, Clone, Default, PartialEq)]
struct Seen {
    disk: Hash,
    mine: Hash,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub path: PathBuf,
    files: BTreeMap<String, Seen>,
}

#[derive(Debug, Default)]
pub struct Synced {
    /// Items whose content came from the folder.
    pub changed: Vec<String>,
    /// Name, variables, auth or scripts of the collection came from the folder.
    pub fields_changed: bool,
    /// The sidebar has to be drawn again.
    pub reloaded: bool,
    /// Files written or removed.
    pub written: usize,
    pub conflicts: Vec<String>,
}

fn hash(text: Option<&String>) -> Hash {
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    text.map(|t| hex(&Sha256::digest(t)[..16]))
}

/// The folders of a repository that hold a collection each, or the folder itself.
pub fn find_collections(path: &Path) -> Vec<PathBuf> {
    for parent in [path.join("postman/collections"), path.to_owned()] {
        if parent == path && v3::read_folder(path).is_ok_and(|f| v3::is_collection(&f)) {
            return vec![path.to_owned()];
        }
        let inside = std::fs::read_dir(&parent).into_iter().flatten().flatten();
        let folders = inside.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
        let mut found: Vec<_> = folders
            .map(|e| e.path())
            .filter(|p| v3::read_folder(p).is_ok_and(|f| v3::is_collection(&f)))
            .collect();
        if parent != path && !found.is_empty() {
            found.sort();
            return found;
        }
    }
    vec![]
}

/// Whether Git is just now changing files around here.
pub fn is_busy(path: &Path) -> bool {
    path.ancestors().any(|p| p.join(".git/index.lock").exists())
}

fn folder_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

impl Link {
    /// Adds the collection of a folder.
    pub fn open(
        store: &mut Store,
        workspace: &str,
        path: &Path,
    ) -> Result<(String, Self, Report), Failure> {
        let disk = v3::read_folder(path)?;
        if !v3::is_collection(&disk) {
            return Err(format!("{} holds no collection", path.display()).into());
        }
        let (value, report) = v3::read(&folder_name(path), &disk)?;
        let collection =
            Collection::from_value(value.clone()).ok_or("the collection is damaged")?;
        let id = store.add_collection(workspace, &collection)?;
        let mut link = Self {
            path: path.to_owned(),
            files: BTreeMap::new(),
        };
        link.remember(&disk, &v3::write(&value).files, &HashSet::new());
        Ok((id, link, report))
    }

    /// Writes a collection to a new folder.
    pub fn create(store: &mut Store, id: &str, path: &Path) -> Result<(Self, Report), Failure> {
        if std::fs::read_dir(path).is_ok_and(|mut d| d.next().is_some()) {
            return Err(format!("{} is not empty", path.display()).into());
        }
        std::fs::create_dir_all(path)?;
        let written = v3::write(&store.collection(id)?.to_value());
        for (name, text) in &written.files {
            v3::write_file(path, name, Some(text))?;
        }
        let mut link = Self {
            path: path.to_owned(),
            files: BTreeMap::new(),
        };
        link.remember(&written.files, &written.files, &HashSet::new());
        Ok((link, written.report))
    }

    pub fn to_value(&self) -> Value {
        let file = |(name, s): (&String, &Seen)| (name.clone(), json!([s.disk, s.mine]));
        let files: serde_json::Map<_, _> = self.files.iter().map(file).collect();
        json!({"path": self.path.to_string_lossy(), "files": files})
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let text = |v: &Value| v.as_str().map(str::to_owned);
        let file = |(name, v): (&String, &Value)| {
            let seen = Seen {
                disk: text(&v[0]),
                mine: text(&v[1]),
            };
            (name.clone(), seen)
        };
        Some(Self {
            path: v["path"].as_str()?.into(),
            files: v["files"].as_object()?.iter().map(file).collect(),
        })
    }

    /// Notes how both sides look now, except for files that still wait for a decision.
    fn remember(&mut self, disk: &Files, mine: &Files, waiting: &HashSet<String>) {
        let names: BTreeSet<_> = disk.keys().chain(mine.keys()).collect();
        let mut files = BTreeMap::new();
        for name in names.into_iter().filter(|n| !waiting.contains(*n)) {
            let seen = Seen {
                disk: hash(disk.get(name)),
                mine: hash(mine.get(name)),
            };
            files.insert(name.clone(), seen);
        }
        for name in waiting {
            if let Some(seen) = self.files.remove(name) {
                files.insert(name.clone(), seen);
            }
        }
        self.files = files;
    }

    /// Brings both sides together. `decision` settles the files that both changed.
    pub fn sync(
        &mut self,
        store: &mut Store,
        id: &str,
        decision: Option<Side>,
    ) -> Result<Synced, Failure> {
        let place = self.path.display().to_string();
        let mut disk = v3::read_folder(&self.path)
            .map_err(|e| format!("The folder {place} cannot be read: {e}"))?;
        if self.files.values().any(|s| s.disk.is_some()) && !v3::is_collection(&disk) {
            // More likely moved or not checked out than emptied on purpose.
            return Err(format!("The folder {place} is empty, so nothing was changed").into());
        }
        let stored = store.collection(id)?.to_value();
        let mine = v3::write(&stored);

        let none = Seen::default();
        let (mut take, mut put, mut waiting) = (HashSet::new(), vec![], HashSet::new());
        let names = self
            .files
            .keys()
            .chain(disk.keys())
            .chain(mine.files.keys());
        for name in names.collect::<BTreeSet<_>>() {
            let seen = self.files.get(name).unwrap_or(&none);
            let (theirs, ours) = (disk.get(name), mine.files.get(name));
            let there = hash(theirs) != seen.disk;
            let here = hash(ours) != seen.mine;
            match (there, here) {
                (false, false) => {}
                (true, true) if theirs == ours => {}
                (true, true) => match decision {
                    Some(Side::Mine) => put.push(name.clone()),
                    Some(Side::Folder) => _ = take.insert(name.clone()),
                    None => _ = waiting.insert(name.clone()),
                },
                (true, false) => _ = take.insert(name.clone()),
                (false, true) => put.push(name.clone()),
            }
        }

        let mut out = Synced::default();
        let mut now = mine.files.clone();
        if !take.is_empty() {
            let mut merged = mine.files.clone();
            for name in &take {
                match disk.get(name) {
                    Some(text) => merged.insert(name.clone(), text.clone()),
                    None => merged.remove(name),
                };
            }
            // Checked before anything is written, so a broken file stops everything.
            let name = folder_name(&self.path);
            let (new, _) = v3::read(&name, &merged)?;
            let (old, _) = v3::read(&name, &mine.files)?;
            take_over(store, id, &stored, (&old, &mine.paths), &new, &mut out)?;
            let after = v3::write(&store.collection(id)?.to_value()).files;
            // Files that nobody touched keep their old state, so that a difference that this
            // caused is written the next time.
            let all: BTreeSet<_> = now.keys().chain(after.keys()).cloned().collect();
            for name in all
                .iter()
                .filter(|n| take.contains(*n) || !mine.files.contains_key(*n))
            {
                match after.get(name) {
                    Some(text) => now.insert(name.clone(), text.clone()),
                    None => now.remove(name),
                };
            }
        }
        for name in &put {
            let text = mine.files.get(name);
            v3::write_file(&self.path, name, text.map(String::as_str))?;
            match text {
                Some(text) => disk.insert(name.clone(), text.clone()),
                None => disk.remove(name),
            };
            out.written += 1;
        }
        self.remember(&disk, &now, &waiting);
        out.conflicts = waiting.into_iter().collect();
        out.conflicts.sort();
        Ok(out)
    }
}

/// Puts what the folder says into the database, touching only what differs from before. The
/// format cannot hold everything, so an item that looks the same there keeps its stored content.
fn take_over(
    store: &mut Store,
    id: &str,
    stored: &Value,
    (old, old_paths): (&Value, &[String]),
    new: &Value,
    out: &mut Synced,
) -> Result<(), Failure> {
    fn flatten<'a>(items: &'a Value, all: &mut Vec<&'a Value>) {
        for item in items.as_array().into_iter().flatten() {
            all.push(item);
            flatten(&item["item"], all);
        }
    }
    fn content(item: &Value) -> Value {
        let mut own = item.clone();
        if own["item"].is_array() {
            own["item"] = json!([]);
        }
        own
    }
    struct Rows<'a> {
        by_path: HashMap<&'a str, usize>,
        by_id: HashMap<&'a str, usize>,
        /// Row and earlier view. Taken when a new item uses it.
        rows: Vec<Option<(String, &'a Value)>>,
        paths: std::vec::IntoIter<String>,
        changed: Vec<String>,
    }
    fn wanted(items: &Value, r: &mut Rows) -> Vec<Wanted> {
        let mut all = vec![];
        for item in items.as_array().into_iter().flatten() {
            let path = r.paths.next().unwrap_or_default();
            let is_folder = item["item"].is_array();
            let by_id = item["id"].as_str().and_then(|i| r.by_id.get(i));
            let candidates = [by_id.copied(), r.by_path.get(path.as_str()).copied()];
            let fits = |i: &usize| {
                let row = r.rows[*i].as_ref();
                row.is_some_and(|(_, old)| old["item"].is_array() == is_folder)
            };
            let found = candidates.into_iter().flatten().find(fits);
            let found = found.and_then(|i| r.rows[i].take());
            let own = content(item);
            let content = match &found {
                Some((_, old)) if content(old) == own => None,
                _ => Some(own),
            };
            if let (Some((id, _)), Some(_)) = (&found, &content) {
                r.changed.push(id.clone());
            }
            all.push(Wanted {
                id: found.map(|(id, _)| id),
                content,
                items: wanted(&item["item"], r),
            });
        }
        all
    }

    let mut views = vec![];
    flatten(&old["item"], &mut views);
    let rows = store.tree(id)?;
    if rows.len() != views.len() || rows.len() != old_paths.len() {
        return Err("the collection cannot be compared with its folder".into());
    }
    let mut r = Rows {
        by_path: HashMap::new(),
        by_id: HashMap::new(),
        rows: vec![],
        paths: v3::write(new).paths.into_iter(),
        changed: vec![],
    };
    for (i, ((row, view), path)) in rows.into_iter().zip(&views).zip(old_paths).enumerate() {
        r.by_path.insert(path, i);
        if let Some(item) = view["id"].as_str() {
            r.by_id.entry(item).or_insert(i);
        }
        r.rows.push(Some((row.id, view)));
    }
    let items = wanted(&new["item"], &mut r);
    store.replace_items(id, &items)?;
    out.changed = r.changed;
    out.reloaded = true;

    let keys = ["auth", "event", "variable", "_v3"];
    let same = |key: &str| old.get(key) == new.get(key);
    if !(keys.iter().all(|k| same(k)) && old["info"] == new["info"]) {
        let mut fields = store.collection_fields(id)?;
        for key in keys.iter().filter(|k| !same(k)) {
            match new.get(*key) {
                Some(v) => _ = fields.insert(key.to_string(), v.clone()),
                None => _ = fields.shift_remove(*key),
            }
        }
        for key in ["name", "description"] {
            if old["info"][key] != new["info"][key] {
                if let Some(info) = fields.get_mut("info") {
                    info[key] = new["info"][key].clone();
                }
            }
        }
        // The folder never holds the values of secrets.
        let known = stored["variable"].as_array().into_iter().flatten();
        let known: HashMap<_, _> = known.map(|v| (v["key"].to_string(), &v["value"])).collect();
        let variables = fields.get_mut("variable").and_then(Value::as_array_mut);
        for v in variables.into_iter().flatten() {
            let value = known.get(&v["key"].to_string());
            if let Some(value) = value.filter(|_| v["type"] == "secret" && v["value"] == "") {
                v["value"] = (*value).clone();
            }
        }
        store.set_collection_fields(id, &fields)?;
        out.fields_changed = true;
    }
    Ok(())
}
