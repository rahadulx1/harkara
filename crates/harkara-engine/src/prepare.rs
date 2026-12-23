use harkara_model::{Auth, Collection, Node, RequestItem, Script};
use serde_json::{Map, Value};

/// A request with everything it inherits from its folders and collection.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub name: String,
    /// Collection, folder and request names.
    pub path: Vec<String>,
    /// The request as JSON, in the form scripts see it.
    pub request: Value,
    pub auth: Option<Auth>,
    pub behavior: Value,
    /// Scripts in running order, each with the name of its owner.
    pub before: Vec<(String, Script)>,
    pub after: Vec<(String, Script)>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SelectError {
    #[error("no folder or request is named \"{0}\"")]
    NotFound(String),
}

#[derive(Clone, Default)]
struct Inherited {
    path: Vec<String>,
    auth: Option<Auth>,
    behavior: Map<String, Value>,
    before: Vec<(String, Script)>,
    after: Vec<(String, Script)>,
}

impl Inherited {
    fn child(
        &self,
        name: &str,
        auth: Option<Auth>,
        behavior: Option<&Value>,
        scripts: impl Fn(&str) -> Vec<Script>,
    ) -> Self {
        let mut next = self.clone();
        next.path.push(name.to_owned());
        next.auth = auth.or(next.auth);
        for (k, v) in behavior.and_then(Value::as_object).into_iter().flatten() {
            next.behavior.insert(k.clone(), v.clone());
        }
        let owned = |s: Vec<Script>| {
            s.into_iter()
                .map(|s| (name.to_owned(), s))
                .collect::<Vec<_>>()
        };
        next.before.extend(owned(scripts("prerequest")));
        next.after.extend(owned(scripts("test")));
        next
    }
}

const BEHAVIOR: &str = "protocolProfileBehavior";

/// Lists requests in running order. `selected` holds folder or request names or paths.
pub fn items(collection: &Collection, selected: &[String]) -> Result<Vec<Item>, SelectError> {
    let root = Inherited::default().child(
        collection.name(),
        collection.auth(),
        collection.fields.get(BEHAVIOR),
        |l| collection.scripts(l),
    );
    let mut out = vec![];
    if selected.is_empty() {
        walk(&collection.items, &root, &mut out);
        return Ok(out);
    }
    for name in selected {
        let parts: Vec<_> = name
            .split('/')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        let found = select(&collection.items, &root, &|path, id| {
            let below = &path[1..];
            id == name
                || below.last() == Some(name)
                || below.iter().map(String::as_str).eq(parts.iter().copied())
        });
        match found {
            Some((node, parent)) => walk(std::slice::from_ref(node), &parent, &mut out),
            None => return Err(SelectError::NotFound(name.clone())),
        }
    }
    Ok(out)
}

fn enter(node: &Node, parent: &Inherited) -> Inherited {
    match node {
        Node::Folder(f) => parent.child(&f.name(), f.auth(), f.fields.get(BEHAVIOR), |l| {
            f.scripts(l)
        }),
        Node::Request(r) => parent.child(&r.name(), r.request().auth, Some(r.behavior()), |l| {
            r.scripts(l)
        }),
    }
}

fn select<'a>(
    nodes: &'a [Node],
    parent: &Inherited,
    matches: &dyn Fn(&[String], &str) -> bool,
) -> Option<(&'a Node, Inherited)> {
    for node in nodes {
        let here = enter(node, parent);
        let id = node
            .fields()
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if matches(&here.path, id) {
            return Some((node, parent.clone()));
        }
        if let Node::Folder(f) = node {
            if let Some(found) = select(&f.items, &here, matches) {
                return Some(found);
            }
        }
    }
    None
}

fn walk(nodes: &[Node], parent: &Inherited, out: &mut Vec<Item>) {
    for node in nodes {
        let here = enter(node, parent);
        match node {
            Node::Folder(f) => walk(&f.items, &here, out),
            Node::Request(r) => out.push(item(r, here)),
        }
    }
}

fn item(r: &RequestItem, inherited: Inherited) -> Item {
    let id = Some(r.id())
        .filter(|i| !i.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut request = r.fields.get("request").cloned().unwrap_or_default();
    if request.is_string() {
        request = serde_json::json!({"method": "GET", "url": request});
    }
    Item {
        id,
        name: r.name(),
        path: inherited.path,
        request,
        auth: inherited.auth,
        behavior: Value::Object(inherited.behavior),
        before: inherited.before,
        after: inherited.after,
    }
}
