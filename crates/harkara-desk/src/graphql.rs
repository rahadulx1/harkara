//! What the window knows about a GraphQL server: suggestions, the explorer and new operations.

use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

/// Asks a server for its schema.
pub const INTROSPECTION: &str = "query IntrospectionQuery {
  __schema {
    queryType { name }
    mutationType { name }
    subscriptionType { name }
    types {
      kind name description
      fields(includeDeprecated: true) { name description args { ...Input } type { ...Type } }
      inputFields { ...Input }
      enumValues(includeDeprecated: true) { name }
      possibleTypes { name }
    }
  }
}
fragment Input on __InputValue { name type { ...Type } }
fragment Type on __Type {
  kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType {
  kind name ofType { kind name ofType { kind name } } } } } } }
}";

#[derive(Debug, Clone, Default)]
struct Field {
    name: String,
    description: String,
    /// As in the schema, such as `[User!]`.
    kind: String,
    /// The type without lists.
    base: String,
    args: Vec<Field>,
}

#[derive(Debug, Default)]
struct Type {
    kind: String,
    fields: Vec<Field>,
    inputs: Vec<Field>,
    values: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Schema {
    /// `query`, `mutation` and `subscription`, with their types.
    roots: Vec<(&'static str, String)>,
    types: HashMap<String, Type>,
    /// In the order of the server.
    names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub detail: String,
}

/// A line of the explorer.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub details: String,
    pub depth: usize,
    /// Whether there is something inside.
    pub opens: bool,
}

impl Field {
    fn from_value(v: &Value) -> Self {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        let (kind, base) = type_names(&v["type"]);
        let list = v["args"].as_array().into_iter().flatten();
        Self {
            name: text("name"),
            description: text("description"),
            kind,
            base,
            args: list.map(Self::from_value).collect(),
        }
    }

    fn signature(&self) -> String {
        let args: Vec<_> = self.args.iter().map(Self::signature).collect();
        let args = match args.is_empty() {
            true => String::new(),
            false => format!("({})", args.join(", ")),
        };
        format!("{}{args}: {}", self.name, self.kind)
    }
}

fn type_names(t: &Value) -> (String, String) {
    let inner = || type_names(&t["ofType"]);
    match t["kind"].as_str() {
        Some("NON_NULL") => {
            let (kind, base) = inner();
            (kind + "!", base)
        }
        Some("LIST") => {
            let (kind, base) = inner();
            (format!("[{kind}]"), base)
        }
        _ => {
            let name = t["name"].as_str().unwrap_or("?").to_owned();
            (name.clone(), name)
        }
    }
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Token<'a> {
    Name(&'a str),
    Variable(&'a str),
    Spread,
    /// Anything that is only a value.
    Value,
    Sign(char),
}

/// The tokens with their start, and whether the text ends inside a string or comment.
fn tokens(text: &str) -> (Vec<(usize, Token<'_>)>, bool) {
    let (mut out, mut i) = (vec![], 0);
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    while let Some(c) = text[i..].chars().next() {
        let rest = &text[i..];
        let word = |s: &str| s.find(|c| !part(c)).unwrap_or(s.len());
        let mut length = c.len_utf8();
        let mut token = None;
        if c == '#' {
            match rest.find('\n') {
                Some(end) => length = end,
                None => return (out, true),
            }
        } else if c == '"' {
            let long = rest.starts_with("\"\"\"");
            let quote = if long { "\"\"\"" } else { "\"" };
            let mut end = quote.len();
            loop {
                let Some(next) = rest[end..].chars().next() else {
                    return (out, true);
                };
                if rest[end..].starts_with(quote) {
                    break;
                }
                end += next.len_utf8();
                if next == '\\' {
                    end += rest[end..].chars().next().map_or(0, char::len_utf8);
                }
            }
            length = end + quote.len();
            token = Some(Token::Value);
        } else if c == '$' {
            length = 1 + word(&rest[1..]);
            token = Some(Token::Variable(&rest[1..length]));
        } else if c.is_ascii_digit() || c == '-' {
            length = 1 + rest[1..]
                .find(|c| !part(c) && !"+-.".contains(c))
                .unwrap_or(rest.len() - 1);
            token = Some(Token::Value);
        } else if part(c) {
            length = word(rest);
            token = Some(Token::Name(&rest[..length]));
        } else if rest.starts_with("...") {
            length = 3;
            token = Some(Token::Spread);
        } else if !c.is_whitespace() && c != ',' && c != '\u{feff}' {
            token = Some(Token::Sign(c));
        }
        out.extend(token.map(|t| (i, t)));
        i += length;
    }
    (out, false)
}

enum Frame<'a> {
    /// `{ fields }` of a type.
    Fields(Option<&'a str>),
    /// `(name: value)` or `{name: value}`, with the name whose value comes next.
    Values(&'a [Field], Option<&'a Field>),
    /// `($name: Type)`
    Variables,
}

impl Schema {
    /// Reads the answer to [`INTROSPECTION`].
    pub fn from_response(body: &[u8]) -> Result<Self, String> {
        let answer: Value = serde_json::from_slice(body).unwrap_or_default();
        let schema = &answer["data"]["__schema"];
        if !schema["types"].is_array() {
            let reason = answer["errors"][0]["message"].as_str();
            return Err(match reason {
                Some(reason) => format!("the server sent no schema: {reason}"),
                None => "the server sent no schema".into(),
            });
        }
        let mut out = Self::default();
        for (word, key) in [
            ("query", "queryType"),
            ("mutation", "mutationType"),
            ("subscription", "subscriptionType"),
        ] {
            let name = schema[key]["name"].as_str();
            out.roots.extend(name.map(|n| (word, n.to_owned())));
        }
        for t in schema["types"].as_array().into_iter().flatten() {
            let name = t["name"].as_str().unwrap_or_default().to_owned();
            let list = |k: &str| {
                let list = t[k].as_array().into_iter().flatten();
                list.map(Field::from_value).collect::<Vec<_>>()
            };
            let found = Type {
                kind: t["kind"].as_str().unwrap_or_default().into(),
                fields: list("fields"),
                inputs: list("inputFields"),
                values: list("enumValues").into_iter().map(|v| v.name).collect(),
            };
            out.names.push(name.clone());
            out.types.insert(name, found);
        }
        Ok(out)
    }

    fn root(&self, word: &str) -> Option<&str> {
        let mut roots = self.roots.iter();
        roots.find(|(w, _)| *w == word).map(|(_, t)| t.as_str())
    }

    fn fields(&self, name: &str) -> &[Field] {
        self.types.get(name).map_or(&[], |t| &t.fields)
    }

    fn inputs(&self, name: &str) -> &[Field] {
        self.types.get(name).map_or(&[], |t| &t.inputs)
    }

    /// Whether a selection of a type needs `{}`.
    fn has_fields(&self, name: &str) -> bool {
        let kind = self.types.get(name).map(|t| t.kind.as_str());
        matches!(kind, Some("OBJECT" | "INTERFACE" | "UNION"))
    }

    /// Suggestions for the word at the cursor, and where that word starts.
    pub fn complete(&self, text: &str, cursor: usize) -> (usize, Vec<Word>) {
        let before = text.get(..cursor).unwrap_or_default();
        let (mut list, inside) = tokens(before);
        if inside {
            return (cursor, vec![]);
        }
        let mut start = cursor;
        let mut typed = "";
        let mut wants_variable = false;
        if let Some(&(at, token)) = list.last() {
            let (length, word, variable) = match token {
                Token::Name(n) => (n.len(), n, false),
                Token::Variable(n) => (n.len() + 1, n, true),
                _ => (0, "", false),
            };
            if (length > 0) && at + length == cursor {
                (start, typed, wants_variable) = (at, word, variable);
                list.pop();
            }
        }
        let mut stack: Vec<Frame> = vec![];
        // The type of the next `{` and the arguments of the next `(`.
        let mut pending: Option<&str> = self.root("query");
        let mut args: &[Field] = &[];
        let mut previous = [Token::Value; 2];
        for (_, token) in &list {
            let after_on = previous == [Token::Spread, Token::Name("on")];
            match (*token, stack.last_mut()) {
                (Token::Name(name), None) => {
                    if let Some((word, _)) = self.roots.iter().find(|(w, _)| *w == name) {
                        pending = self.root(word);
                    } else if previous[1] == Token::Name("on") {
                        pending = self.types.get_key_value(name).map(|(k, _)| k.as_str());
                    }
                }
                (Token::Name(name), Some(Frame::Fields(of))) => {
                    if after_on {
                        pending = self.types.get_key_value(name).map(|(k, _)| k.as_str());
                    } else if previous[1] == Token::Sign('@') {
                        args = &[];
                    } else if previous[1] != Token::Spread {
                        let mut fields = self.fields(of.unwrap_or_default()).iter();
                        let field = fields.find(|f| f.name == name);
                        pending = field.map(|f| f.base.as_str());
                        args = field.map_or(&[], |f| &f.args);
                    }
                }
                (Token::Spread, Some(Frame::Fields(of))) => pending = *of,
                (Token::Name(name), Some(Frame::Values(known, current))) => {
                    if previous[1] != Token::Sign(':') {
                        *current = known.iter().find(|f| f.name == name);
                    }
                }
                (Token::Sign('('), None) => stack.push(Frame::Variables),
                (Token::Sign('('), Some(_)) => stack.push(Frame::Values(args, None)),
                (Token::Sign('{'), Some(Frame::Values(_, current))) => {
                    let base = current.map_or("", |f| f.base.as_str());
                    stack.push(Frame::Values(self.inputs(base), None));
                }
                (Token::Sign('{'), _) => stack.push(Frame::Fields(pending)),
                (Token::Sign('}' | ')'), _) => {
                    stack.pop();
                    if stack.is_empty() && *token == Token::Sign('}') {
                        pending = self.root("query");
                    }
                }
                _ => {}
            }
            previous = [previous[1], *token];
        }
        let word = |text: &str, detail: &str| Word {
            text: text.into(),
            detail: detail.into(),
        };
        let after_colon = previous[1] == Token::Sign(':');
        let mut found = vec![];
        match stack.last() {
            _ if wants_variable => {
                let (all, _) = tokens(text);
                for pair in all.windows(2) {
                    if let [(at, Token::Variable(name)), (_, Token::Sign(':'))] = pair {
                        if *at != start && !name.is_empty() {
                            found.push(word(&format!("${name}"), "variable"));
                        }
                    }
                }
            }
            None if previous[1] == Token::Name("on") => found = self.output_types(),
            None => {
                let words = self.roots.iter().map(|(w, _)| *w).chain(["fragment"]);
                found.extend(words.map(|w| word(w, "")));
            }
            Some(Frame::Variables) if after_colon || previous[1] == Token::Sign('[') => {
                let is_input = |n: &&String| {
                    let kind = self.types[*n].kind.as_str();
                    matches!(kind, "SCALAR" | "ENUM" | "INPUT_OBJECT")
                };
                let names = self.names.iter().filter(is_input);
                found.extend(names.map(|n| word(n, "type")));
            }
            Some(Frame::Variables) => {}
            Some(Frame::Fields(_)) if previous == [Token::Spread, Token::Name("on")] => {
                found = self.output_types();
            }
            Some(Frame::Fields(_)) if previous[1] == Token::Spread => found.push(word("on", "")),
            Some(Frame::Fields(of)) => {
                let fields = self.fields(of.unwrap_or_default()).iter();
                found.extend(fields.map(|f| word(&f.name, &f.kind)));
                found.extend(of.map(|_| word("__typename", "String!")));
            }
            Some(Frame::Values(_, Some(field))) if after_colon => {
                if field.base == "Boolean" {
                    found.extend(["true", "false"].map(|w| word(w, "Boolean")));
                }
                let values = self.types.get(&field.base).map_or(&[][..], |t| &t.values);
                found.extend(values.iter().map(|v| word(v, &field.base)));
            }
            Some(Frame::Values(..)) if after_colon => {}
            Some(Frame::Values(known, _)) => {
                let name = |f: &Field| word(&format!("{}: ", f.name), &f.kind);
                found.extend(known.iter().map(name));
            }
        }
        let wanted = typed.to_lowercase();
        found.retain(|w| {
            let text = w.text.trim_start_matches('$').to_lowercase();
            text.starts_with(&wanted)
        });
        (start, found)
    }

    fn output_types(&self) -> Vec<Word> {
        let names = self.names.iter();
        let names = names.filter(|n| self.has_fields(n) && !n.starts_with("__"));
        let word = |n: &String| Word {
            text: n.clone(),
            detail: "type".into(),
        };
        let is_root = |n: &&String| self.roots.iter().any(|(_, r)| r == *n);
        names.filter(|n| !is_root(n)).map(word).collect()
    }

    /// The lines of the explorer. With a search, only operations with that text.
    pub fn rows(&self, open: &HashSet<String>, search: &str) -> Vec<Row> {
        let search = search.trim().to_lowercase();
        let mut out = vec![];
        for (_, root) in &self.roots {
            let at = out.len();
            out.push(Row {
                path: root.clone(),
                name: root.clone(),
                kind: String::new(),
                details: String::new(),
                depth: 0,
                opens: true,
            });
            if !search.is_empty() || open.contains(root) {
                self.add_rows(&mut out, root, root, 1, open, &search);
            }
            if !search.is_empty() && out.len() == at + 1 {
                out.pop();
            }
        }
        out
    }

    fn add_rows(
        &self,
        out: &mut Vec<Row>,
        name: &str,
        path: &str,
        depth: usize,
        open: &HashSet<String>,
        search: &str,
    ) {
        for f in self.fields(name) {
            if !f.name.to_lowercase().contains(search) {
                continue;
            }
            let path = format!("{path}.{}", f.name);
            let is_open = open.contains(&path);
            let details = format!("{}\n{}", f.signature(), f.description);
            out.push(Row {
                name: f.name.clone(),
                kind: f.kind.clone(),
                details: details.trim_end().to_owned(),
                depth,
                opens: !self.fields(&f.base).is_empty(),
                path: path.clone(),
            });
            if is_open {
                self.add_rows(out, &f.base, &path, depth + 1, open, "");
            }
        }
    }

    /// A query with variables for `Root.field`, the path of a row.
    pub fn operation(&self, path: &str) -> Option<(String, Value)> {
        let (root, name) = path.split_once('.')?;
        let (word, _) = self.roots.iter().find(|(_, t)| t == root)?;
        let field = self.fields(root).iter().find(|f| f.name == name)?;
        let join = |f: &dyn Fn(&Field) -> String| {
            let all: Vec<_> = field.args.iter().map(f).collect();
            match all.is_empty() {
                true => String::new(),
                false => format!("({})", all.join(", ")),
            }
        };
        let declared = join(&|a| format!("${}: {}", a.name, a.kind));
        let passed = join(&|a| format!("{}: ${}", a.name, a.name));
        let mut letters = name.chars();
        let first = letters.next()?.to_uppercase();
        let title = first.chain(letters).collect::<String>();
        let mut out = format!("{word} {title}{declared} {{\n  {name}{passed}");
        if self.has_fields(&field.base) {
            out.push_str(" {\n");
            let simple = self.fields(&field.base).iter();
            let needs = |f: &&Field| f.args.iter().any(|a| a.kind.ends_with('!'));
            let simple = simple.filter(|f| !self.has_fields(&f.base) && !needs(f));
            let mut names: Vec<_> = simple.map(|f| f.name.as_str()).collect();
            if names.is_empty() {
                names.push("__typename");
            }
            names
                .iter()
                .for_each(|n| out.push_str(&format!("    {n}\n")));
            out.push_str("  }");
        }
        out.push_str("\n}\n");
        let args = field.args.iter();
        let values: Map<_, _> = args.map(|a| (a.name.clone(), self.sample(a, 0))).collect();
        Some((out, values.into()))
    }

    fn sample(&self, field: &Field, depth: usize) -> Value {
        if field.kind.starts_with('[') {
            return json!([]);
        }
        match field.base.as_str() {
            "Int" | "Float" => return json!(0),
            "Boolean" => return json!(false),
            _ => {}
        }
        let Some(t) = self.types.get(&field.base) else {
            return json!("");
        };
        match t.kind.as_str() {
            "ENUM" => t.values.first().map_or(Value::Null, |v| json!(v)),
            // Input types may contain themselves.
            "INPUT_OBJECT" if depth > 3 => Value::Null,
            "INPUT_OBJECT" => {
                let inputs = t.inputs.iter();
                let fields = inputs.map(|f| (f.name.clone(), self.sample(f, depth + 1)));
                fields.collect::<Map<_, _>>().into()
            }
            _ => json!(""),
        }
    }
}
