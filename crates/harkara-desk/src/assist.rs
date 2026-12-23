//! Small answers for the editor: suggestions, colors and visible rows.

use crate::backend::CollectionTree;
use harkara_store::Kind;
use std::{collections::HashSet, ops::Range};

/// Start of a `{{` before the cursor that has no end yet.
pub fn open_variable(text: &str, cursor: usize) -> Option<usize> {
    let before = text.get(..cursor)?;
    let start = before.rfind("{{")?;
    let name = &before[start + 2..];
    (!name.contains(['{', '}', '\n'])).then_some(start)
}

/// Names of `{{variables}}`, once each.
pub fn used_variables(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        rest = &rest[start + 2..];
        let end = rest.find(['{', '}']).unwrap_or(rest.len());
        let name = &rest[..end];
        if rest[end..].starts_with("}}") && !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Color {
    Key,
    Text,
    Number,
    /// `true`, `false` and `null`.
    Word,
}

/// Colors for one line of indented JSON.
pub fn json_colors(line: &str) -> Vec<(Range<usize>, Color)> {
    let bytes = line.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                let is_key = line[i..].trim_start().starts_with(':');
                out.push((start..i, if is_key { Color::Key } else { Color::Text }));
            }
            c if c.is_ascii_alphanumeric() || c == b'-' => {
                let word = |b: &&u8| b.is_ascii_alphanumeric() || b"+-.".contains(b);
                i += bytes[i..].iter().take_while(word).count();
                let word = c.is_ascii_alphabetic();
                out.push((start..i, if word { Color::Word } else { Color::Number }));
            }
            _ => i += 1,
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SideRow {
    Collection(usize),
    /// Index of the collection and of the row in it.
    Item(usize, usize),
}

/// Rows to draw. Collections start open and folders start closed.
pub fn visible_rows(
    trees: &[CollectionTree],
    closed: &HashSet<String>,
    open: &HashSet<String>,
) -> Vec<SideRow> {
    let mut out = vec![];
    for (c, tree) in trees.iter().enumerate() {
        out.push(SideRow::Collection(c));
        if closed.contains(&tree.id) {
            continue;
        }
        // Rows deeper than this are inside a closed folder.
        let mut limit = usize::MAX;
        for (i, row) in tree.rows.iter().enumerate() {
            if row.depth > limit {
                continue;
            }
            limit = usize::MAX;
            if row.kind == Kind::Folder && !open.contains(&row.id) {
                limit = row.depth;
            }
            out.push(SideRow::Item(c, i));
        }
    }
    out
}

/// A suggestion for the script editor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScriptWord {
    pub label: &'static str,
    pub text: &'static str,
}

const fn word(text: &'static str) -> ScriptWord {
    ScriptWord { label: text, text }
}

pub const SNIPPETS: &[ScriptWord] = &[
    ScriptWord {
        label: "test: status code is 200",
        text: "pm.test(\"Status code is 200\", function () {\n    pm.response.to.have.status(200);\n});",
    },
    ScriptWord {
        label: "test: JSON value",
        text: "pm.test(\"Value is correct\", function () {\n    const data = pm.response.json();\n    pm.expect(data.value).to.eql(100);\n});",
    },
    ScriptWord {
        label: "test: body contains text",
        text: "pm.test(\"Body contains text\", function () {\n    pm.expect(pm.response.text()).to.include(\"text\");\n});",
    },
    ScriptWord {
        label: "test: response time",
        text: "pm.test(\"Response is fast\", function () {\n    pm.expect(pm.response.responseTime).to.be.below(200);\n});",
    },
    ScriptWord {
        label: "test: header is present",
        text: "pm.test(\"Content-Type is present\", function () {\n    pm.response.to.have.header(\"Content-Type\");\n});",
    },
    ScriptWord {
        label: "save a value to the environment",
        text: "pm.environment.set(\"token\", pm.response.json().token);",
    },
    ScriptWord {
        label: "send a request",
        text: "pm.sendRequest(\"https://postman-echo.com/get\", function (error, response) {\n    console.log(error || response.json());\n});",
    },
];

const SCRIPT_API: &[ScriptWord] = &[
    word("pm.test(\"\", function () {\n    \n});"),
    word("pm.require(\"npm:\")"),
    word("pm.expect()"),
    word("pm.response.json()"),
    word("pm.response.text()"),
    word("pm.response.code"),
    word("pm.response.status"),
    word("pm.response.headers.get(\"\")"),
    word("pm.response.responseTime"),
    word("pm.response.to.have.status(200)"),
    word("pm.response.to.be.ok"),
    word("pm.request.url"),
    word("pm.request.method"),
    word("pm.request.body"),
    word("pm.request.headers.add({key: \"\", value: \"\"})"),
    word("pm.request.headers.upsert({key: \"\", value: \"\"})"),
    word("pm.environment.get(\"\")"),
    word("pm.environment.set(\"\", \"\")"),
    word("pm.environment.unset(\"\")"),
    word("pm.collectionVariables.get(\"\")"),
    word("pm.collectionVariables.set(\"\", \"\")"),
    word("pm.globals.get(\"\")"),
    word("pm.globals.set(\"\", \"\")"),
    word("pm.variables.get(\"\")"),
    word("pm.variables.set(\"\", \"\")"),
    word("pm.variables.replaceIn(\"\")"),
    word("pm.iterationData.get(\"\")"),
    word("pm.cookies.get(\"\")"),
    word("pm.sendRequest(\"\", function (error, response) {\n    \n});"),
    word("pm.execution.setNextRequest(\"\")"),
    word("pm.execution.skipRequest()"),
    word("pm.info.requestName"),
    word("pm.info.iteration"),
    word("console.log()"),
];

/// Suggestions for the word before the cursor, and where that word starts.
pub fn script_words(text: &str, cursor: usize) -> (usize, Vec<ScriptWord>) {
    let before = text.get(..cursor).unwrap_or_default();
    let part = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '$');
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| part(*c))
        .last()
        .map_or(cursor, |(i, _)| i);
    let typed = before.get(start..).unwrap_or_default();
    if typed.len() < 2 {
        return (start, vec![]);
    }
    let api = SCRIPT_API.iter().filter(|w| w.text.starts_with(typed));
    let snippets = SNIPPETS.iter().filter(|w| w.label.starts_with(typed));
    (start, api.chain(snippets).copied().collect())
}
