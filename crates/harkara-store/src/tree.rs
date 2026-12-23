use crate::{found, new_id, Named, Result, Store, StoreError};
use harkara_model::{url::Url, Collection, Fields, Folder, Node, RequestItem};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Folder,
    Request,
}

/// A sidebar row.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeRow {
    pub id: String,
    pub parent: Option<String>,
    pub depth: usize,
    pub kind: Kind,
    pub name: String,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub id: String,
    pub collection: String,
    pub kind: Kind,
    pub name: String,
    pub method: String,
}

/// How an item should look after [`Store::replace_items`].
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    /// An item that exists already, or `None` for a new one.
    pub id: Option<String>,
    /// `None` keeps the content as it is. New items need one.
    pub content: Option<Value>,
    pub items: Vec<Wanted>,
}

/// Where to put an item.
#[derive(Debug, Clone, Copy)]
pub enum Place<'a> {
    Before(&'a str),
    After(&'a str),
    EndOfFolder(&'a str),
    EndOfCollection(&'a str),
}

/// Neighbours closer than this are renumbered.
const SMALLEST_GAP: f64 = 1e-6;

impl Store {
    pub fn collections(&self, workspace: &str) -> Result<Vec<Named>> {
        let mut q = self.db.prepare_cached(
            "SELECT id, name FROM collections WHERE workspace_id = ?1 ORDER BY name, rowid",
        )?;
        let rows = q.query_map([workspace], |r| {
            Ok(Named {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_collection(&mut self, workspace: &str, c: &Collection) -> Result<String> {
        let id = new_id();
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO collections (id, workspace_id, name, fields) VALUES (?1, ?2, ?3, ?4)",
            params![id, workspace, c.name(), json(&c.fields)?],
        )?;
        insert_all(&tx, &id, None, &c.items)?;
        tx.commit()?;
        Ok(id)
    }

    /// The whole collection, as it was imported plus later changes.
    pub fn collection(&self, id: &str) -> Result<Collection> {
        let fields = self.collection_fields(id)?;
        let mut q =
            self.db.prepare_cached("SELECT id, parent_id, is_folder, content FROM items WHERE collection_id = ?1 ORDER BY sort_key, rowid")?;
        let mut rows = q.query([id])?;
        let mut children: HashMap<Option<String>, Vec<(String, bool, Fields)>> = HashMap::new();
        while let Some(r) = rows.next()? {
            let fields = serde_json::from_str(&r.get::<_, String>(3)?)?;
            children
                .entry(r.get(1)?)
                .or_default()
                .push((r.get(0)?, r.get(2)?, fields));
        }
        fn build(
            children: &mut HashMap<Option<String>, Vec<(String, bool, Fields)>>,
            parent: Option<String>,
        ) -> Vec<Node> {
            let own = children.remove(&parent).unwrap_or_default();
            own.into_iter()
                .map(|(id, is_folder, fields)| match is_folder {
                    true => Node::Folder(Folder {
                        fields,
                        items: build(children, Some(id)),
                    }),
                    false => Node::Request(RequestItem { fields }),
                })
                .collect()
        }
        Ok(Collection {
            fields,
            items: build(&mut children, None),
        })
    }

    /// Name, variables, auth and scripts of a collection, without its items.
    pub fn collection_fields(&self, id: &str) -> Result<Fields> {
        let sql = "SELECT fields FROM collections WHERE id = ?1";
        let text: Option<String> = self.db.query_row(sql, [id], |r| r.get(0)).optional()?;
        Ok(serde_json::from_str(&text.ok_or(StoreError::NotFound)?)?)
    }

    pub fn set_collection_fields(&mut self, id: &str, fields: &Fields) -> Result<()> {
        let name = fields
            .get("info")
            .and_then(|i| i["name"].as_str())
            .unwrap_or_default();
        let sql = "UPDATE collections SET name = ?2, fields = ?3 WHERE id = ?1";
        found(self.db.execute(sql, params![id, name, json(fields)?])?)
    }

    pub fn delete_collection(&mut self, id: &str) -> Result<()> {
        found(
            self.db
                .execute("DELETE FROM collections WHERE id = ?1", [id])?,
        )
    }

    /// All rows of a collection, each folder followed by its contents.
    pub fn tree(&self, collection: &str) -> Result<Vec<TreeRow>> {
        let mut q = self.db.prepare_cached(
            "SELECT id, parent_id, is_folder, name, method FROM items WHERE collection_id = ?1 ORDER BY sort_key, rowid",
        )?;
        let rows = q.query_map([collection], |r| {
            Ok(TreeRow {
                id: r.get(0)?,
                parent: r.get(1)?,
                depth: 0,
                kind: kind(r, 2)?,
                name: r.get(3)?,
                method: r.get(4)?,
            })
        })?;
        let mut children: HashMap<Option<String>, Vec<TreeRow>> = HashMap::new();
        for row in rows {
            let row = row?;
            children.entry(row.parent.clone()).or_default().push(row);
        }
        let mut out = vec![];
        let mut stack: Vec<TreeRow> = children
            .remove(&None)
            .unwrap_or_default()
            .into_iter()
            .rev()
            .collect();
        while let Some(row) = stack.pop() {
            let below = children.remove(&Some(row.id.clone())).unwrap_or_default();
            stack.extend(below.into_iter().rev().map(|c| TreeRow {
                depth: row.depth + 1,
                ..c
            }));
            out.push(row);
        }
        Ok(out)
    }

    /// The JSON of a request, or of a folder without its contents.
    pub fn item(&self, id: &str) -> Result<Value> {
        let text: Option<String> = self
            .db
            .query_row("SELECT content FROM items WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(serde_json::from_str(&text.ok_or(StoreError::NotFound)?)?)
    }

    /// A collection with only this item and the folders around it, using `content` for the item.
    pub fn context_of(&self, id: &str, content: &Value) -> Result<Collection> {
        let mut node = Node::from_value(content.clone());
        let mut next = id.to_owned();
        loop {
            let sql = "SELECT collection_id, parent_id FROM items WHERE id = ?1";
            let row: Option<(String, Option<String>)> = self
                .db
                .query_row(sql, [&next], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (collection, parent) = row.ok_or(StoreError::NotFound)?;
            let Some(parent) = parent else {
                return Ok(Collection {
                    fields: self.collection_fields(&collection)?,
                    items: vec![node],
                });
            };
            let fields = match self.item(&parent)? {
                Value::Object(m) => m,
                _ => Fields::new(),
            };
            node = Node::Folder(Folder {
                fields,
                items: vec![node],
            });
            next = parent;
        }
    }

    /// The collection that holds an item.
    pub fn collection_of(&self, id: &str) -> Result<String> {
        let sql = "SELECT collection_id FROM items WHERE id = ?1";
        let row = self.db.query_row(sql, [id], |r| r.get(0)).optional()?;
        row.ok_or(StoreError::NotFound)
    }

    pub fn set_item(&mut self, id: &str, content: &Value) -> Result<()> {
        let tx = self.db.transaction()?;
        store_content(&tx, id, content)?;
        Ok(tx.commit()?)
    }

    /// Adds a request, or a folder with everything in it.
    pub fn add_item(&mut self, place: Place, content: &Value) -> Result<String> {
        let tx = self.db.transaction()?;
        let (collection, parent, key) = resolve(&tx, place, None)?;
        let id = insert(
            &tx,
            &collection,
            parent.as_deref(),
            key,
            &Node::from_value(content.clone()),
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Moves an item, also to another collection.
    pub fn move_item(&mut self, id: &str, place: Place) -> Result<()> {
        let tx = self.db.transaction()?;
        let (collection, parent, key) = resolve(&tx, place, Some(id))?;
        let sql = "WITH RECURSIVE up (id) AS (SELECT ?1 UNION SELECT parent_id FROM items JOIN up USING (id))
                   SELECT EXISTS (SELECT 1 FROM up WHERE id = ?2)";
        if parent.is_some() && tx.query_row(sql, params![parent, id], |r| r.get(0))? {
            return Err(StoreError::IntoItself);
        }
        let sql = "UPDATE items SET parent_id = ?2, sort_key = ?3 WHERE id = ?1";
        found(tx.execute(sql, params![id, parent, key])?)?;
        tx.execute(
            "WITH RECURSIVE down (id) AS (SELECT ?1 UNION SELECT items.id FROM items JOIN down ON parent_id = down.id)
             UPDATE items SET collection_id = ?2 WHERE id IN down",
            [id, &collection],
        )?;
        Ok(tx.commit()?)
    }

    /// The JSON of a request, or of a folder with everything in it.
    pub fn item_with_contents(&self, id: &str) -> Result<Value> {
        let sql = "SELECT collection_id FROM items WHERE id = ?1";
        let collection: Option<String> = self.db.query_row(sql, [id], |r| r.get(0)).optional()?;
        let rows = self.tree(&collection.ok_or(StoreError::NotFound)?)?;
        let start = rows
            .iter()
            .position(|r| r.id == id)
            .ok_or(StoreError::NotFound)?;
        fn copy(s: &Store, rows: &[TreeRow], at: usize) -> Result<Value> {
            let mut content = s.item(&rows[at].id)?;
            if rows[at].kind == Kind::Folder {
                let below = rows[at + 1..]
                    .iter()
                    .take_while(|r| r.depth > rows[at].depth)
                    .count();
                let own = (at + 1..=at + below).filter(|i| rows[*i].depth == rows[at].depth + 1);
                content["item"] = own.map(|i| copy(s, rows, i)).collect::<Result<_>>()?;
            }
            Ok(content)
        }
        copy(self, &rows, start)
    }

    /// Copies an item to just after itself.
    pub fn duplicate_item(&mut self, id: &str) -> Result<String> {
        let mut content = self.item_with_contents(id)?;
        let name = content["name"].as_str().unwrap_or_default();
        content["name"] = format!("{name} Copy").into();
        self.add_item(Place::After(id), &content)
    }

    /// Makes the items of a collection exactly these. The ones that are not named are deleted.
    pub fn replace_items(&mut self, collection: &str, items: &[Wanted]) -> Result<()> {
        fn place(
            db: &Connection,
            collection: &str,
            parent: Option<&str>,
            items: &[Wanted],
            kept: &mut HashSet<String>,
        ) -> Result<()> {
            for (i, item) in items.iter().enumerate() {
                let key = (i + 1) as f64;
                let id = match &item.id {
                    Some(id) => {
                        let sql = "UPDATE items SET parent_id = ?3, sort_key = ?4
                                   WHERE id = ?1 AND collection_id = ?2";
                        found(
                            db.prepare_cached(sql)?
                                .execute(params![id, collection, parent, key])?,
                        )?;
                        if let Some(content) = &item.content {
                            store_content(db, id, content)?;
                        }
                        id.clone()
                    }
                    None => {
                        let content = item.content.clone().ok_or(StoreError::NotFound)?;
                        insert(db, collection, parent, key, &Node::from_value(content))?
                    }
                };
                place(db, collection, Some(&id), &item.items, kept)?;
                kept.insert(id);
            }
            Ok(())
        }
        let tx = self.db.transaction()?;
        let mut kept = HashSet::new();
        place(&tx, collection, None, items, &mut kept)?;
        let all: Vec<String> = tx
            .prepare_cached("SELECT id FROM items WHERE collection_id = ?1")?
            .query_map([collection], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in all.iter().filter(|id| !kept.contains(*id)) {
            tx.prepare_cached("DELETE FROM items WHERE id = ?1")?
                .execute([id])?;
        }
        Ok(tx.commit()?)
    }

    pub fn delete_item(&mut self, id: &str) -> Result<()> {
        found(self.db.execute("DELETE FROM items WHERE id = ?1", [id])?)
    }

    /// Finds text anywhere in names, URLs and bodies. Matches in names come first.
    pub fn search(&self, text: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(vec![]);
        }
        // The index holds groups of three characters, so shorter text needs a scan.
        let (filter, pattern) = if text.chars().count() >= 3 {
            (
                "item_search MATCH ?1 ORDER BY bm25(item_search, 10, 3, 1)",
                format!("\"{}\"", text.replace('"', "\"\"")),
            )
        } else {
            let escaped = text
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            (
                "item_search.name LIKE ?1 ESCAPE '\\' ORDER BY length(item_search.name)",
                format!("%{escaped}%"),
            )
        };
        let mut q = self.db.prepare_cached(&format!(
            "SELECT items.id, collection_id, is_folder, items.name, method
             FROM item_search JOIN items ON items.rowid = item_search.rowid WHERE {filter} LIMIT ?2"
        ))?;
        let rows = q.query_map(params![pattern, limit as i64], |r| {
            Ok(SearchHit {
                id: r.get(0)?,
                collection: r.get(1)?,
                kind: kind(r, 2)?,
                name: r.get(3)?,
                method: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn store_content(db: &Connection, id: &str, content: &Value) -> Result<()> {
    let sql = "SELECT rowid, is_folder FROM items WHERE id = ?1";
    let row: Option<(i64, bool)> = db
        .query_row(sql, [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (rowid, is_folder) = row.ok_or(StoreError::NotFound)?;
    let mut content = content.clone();
    if let Some(fields) = content.as_object_mut().filter(|_| is_folder) {
        // Children live in their own rows.
        fields.insert("item".into(), Value::Null);
    }
    let (name, method) = summary(&content, is_folder);
    let sql = "UPDATE items SET name = ?2, method = ?3, content = ?4 WHERE rowid = ?1";
    db.execute(sql, params![rowid, name, method, content.to_string()])?;
    index(db, rowid, &name, &content)
}

fn json(fields: &Fields) -> Result<String> {
    Ok(serde_json::to_string(fields)?)
}

fn kind(r: &Row, column: usize) -> rusqlite::Result<Kind> {
    Ok(if r.get(column)? {
        Kind::Folder
    } else {
        Kind::Request
    })
}

/// Name and method for the sidebar.
fn summary(content: &Value, is_folder: bool) -> (String, String) {
    let name = content["name"].as_str().unwrap_or_default().to_owned();
    let method = if is_folder {
        ""
    } else {
        content["request"]["method"].as_str().unwrap_or("GET")
    };
    (name, method.to_owned())
}

fn insert_all(
    db: &Connection,
    collection: &str,
    parent: Option<&str>,
    nodes: &[Node],
) -> Result<()> {
    for (i, node) in nodes.iter().enumerate() {
        insert(db, collection, parent, (i + 1) as f64, node)?;
    }
    Ok(())
}

fn insert(
    db: &Connection,
    collection: &str,
    parent: Option<&str>,
    key: f64,
    node: &Node,
) -> Result<String> {
    let id = new_id();
    let (is_folder, content) = match node {
        Node::Folder(f) => (true, Value::Object(f.fields.clone())),
        Node::Request(r) => (false, Value::Object(r.fields.clone())),
    };
    let (name, method) = summary(&content, is_folder);
    db.prepare_cached(
        "INSERT INTO items (id, collection_id, parent_id, sort_key, is_folder, name, method, content)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(params![id, collection, parent, key, is_folder, name, method, content.to_string()])?;
    index(db, db.last_insert_rowid(), &name, &content)?;
    if let Node::Folder(f) = node {
        insert_all(db, collection, Some(&id), &f.items)?;
    }
    Ok(id)
}

fn index(db: &Connection, rowid: i64, name: &str, content: &Value) -> Result<()> {
    let request = &content["request"];
    let url = if request.is_string() {
        request
    } else {
        &request["url"]
    };
    let url = if url.is_null() {
        String::new()
    } else {
        Url::from_value(url).to_string()
    };
    let body = match &request["body"] {
        Value::Null => String::new(),
        b => b["raw"]
            .as_str()
            .map_or_else(|| b.to_string(), str::to_owned),
    };
    db.prepare_cached(
        "INSERT OR REPLACE INTO item_search (rowid, name, url, body) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![rowid, name, url, body])?;
    Ok(())
}

/// Finds the collection, parent and sort key of a place. `moving` is ignored as a neighbour.
fn resolve(
    db: &Connection,
    place: Place,
    moving: Option<&str>,
) -> Result<(String, Option<String>, f64)> {
    let (anchor, after) = match place {
        Place::Before(id) => (id, false),
        Place::After(id) => (id, true),
        Place::EndOfFolder(folder) => {
            let sql = "SELECT collection_id FROM items WHERE id = ?1 AND is_folder";
            let collection: Option<String> =
                db.query_row(sql, [folder], |r| r.get(0)).optional()?;
            let sql = "SELECT max(sort_key) FROM items WHERE parent_id = ?1";
            let last: Option<f64> = db.query_row(sql, [folder], |r| r.get(0))?;
            return Ok((
                collection.ok_or(StoreError::NotFound)?,
                Some(folder.into()),
                last.unwrap_or(0.0) + 1.0,
            ));
        }
        Place::EndOfCollection(collection) => {
            let sql =
                "SELECT max(sort_key) FROM items WHERE collection_id = ?1 AND parent_id IS NULL";
            let last: Option<f64> = db.query_row(sql, [collection], |r| r.get(0))?;
            return Ok((collection.into(), None, last.unwrap_or(0.0) + 1.0));
        }
    };
    let find = |db: &Connection| -> Result<(String, Option<String>, f64)> {
        let sql = "SELECT collection_id, parent_id, sort_key FROM items WHERE id = ?1";
        let row = db
            .query_row(sql, [anchor], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        row.ok_or(StoreError::NotFound)
    };
    let (collection, parent, at) = find(db)?;
    let neighbour = |at: f64| -> Result<Option<f64>> {
        let (test, pick) = if after { (">", "min") } else { ("<", "max") };
        let sql = format!(
            "SELECT {pick}(sort_key) FROM items
             WHERE collection_id = ?1 AND parent_id IS ?2 AND sort_key {test} ?3 AND id IS NOT ?4"
        );
        Ok(db.query_row(&sql, params![collection, parent, at, moving], |r| r.get(0))?)
    };
    let edge = |at: f64| if after { at + 1.0 } else { at - 1.0 };
    match neighbour(at)? {
        None => Ok((collection, parent, edge(at))),
        Some(next) if (next - at).abs() > SMALLEST_GAP => {
            Ok((collection, parent, (at + next) / 2.0))
        }
        Some(_) => {
            db.execute(
                "UPDATE items SET sort_key = o.n FROM (
                     SELECT rowid AS r, row_number() OVER (ORDER BY sort_key, rowid) AS n FROM items
                     WHERE collection_id = ?1 AND parent_id IS ?2) AS o
                 WHERE items.rowid = o.r",
                params![collection, parent],
            )?;
            let at = find(db)?.2;
            let next = neighbour(at)?.unwrap_or_else(|| edge(at));
            Ok((collection, parent, (at + next) / 2.0))
        }
    }
}
