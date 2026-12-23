//! Puts the files that a package really uses into one script.

use crate::resolve::{Package, Registry, Target};
use harkara_script::Converter;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Modules of Node that the sandbox has.
const BUILT_IN: &[&str] = &[
    "path",
    "assert",
    "buffer",
    "util",
    "url",
    "punycode",
    "querystring",
    "string_decoder",
    "stream",
    "timers",
    "events",
];
/// Modules of Node that it does not have. A package may cope without them.
const MISSING: &[&str] = &[
    "async_hooks",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "dns",
    "domain",
    "fs",
    "http",
    "http2",
    "https",
    "inspector",
    "module",
    "net",
    "os",
    "perf_hooks",
    "process",
    "readline",
    "repl",
    "sys",
    "tls",
    "tty",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
];
/// What a package finds on `globalThis`. The object is its own, so it cannot change the sandbox.
const GLOBALS: &[&str] = &[
    "Object",
    "Function",
    "Array",
    "Number",
    "Boolean",
    "String",
    "Symbol",
    "BigInt",
    "Math",
    "JSON",
    "Date",
    "RegExp",
    "Promise",
    "Proxy",
    "Reflect",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "WeakRef",
    "FinalizationRegistry",
    "Error",
    "AggregateError",
    "EvalError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "TypeError",
    "URIError",
    "ArrayBuffer",
    "SharedArrayBuffer",
    "DataView",
    "Atomics",
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURI",
    "encodeURIComponent",
    "decodeURI",
    "decodeURIComponent",
    "escape",
    "unescape",
    "NaN",
    "Infinity",
    "setTimeout",
    "clearTimeout",
    "setInterval",
    "clearInterval",
    "setImmediate",
    "clearImmediate",
    "queueMicrotask",
    "structuredClone",
    "console",
    "crypto",
    "TextEncoder",
    "TextDecoder",
    "URL",
    "URLSearchParams",
    "Buffer",
    "Blob",
    "File",
    "atob",
    "btoa",
    "AbortController",
    "AbortSignal",
    "Event",
    "EventTarget",
    "ReadableStream",
    "WritableStream",
    "TransformStream",
];
const MAX_FILES: usize = 5000;

/// Runs the files. `!name` stands for a module of the sandbox and `?text` for an error.
const LOADER: &str = "var cache = {}, own = Object.prototype.hasOwnProperty;
var process = {env: {NODE_ENV: 'production'}, browser: true, platform: 'browser', version: '', versions: {}, argv: [], cwd: function () { return '/'; }, nextTick: function (f) { var a = [].slice.call(arguments, 1); Promise.resolve().then(function () { f.apply(null, a); }); }};
function load(id) {
  if (id === 0) return {};
  if (id[0] === '?') { var e = new Error(id.slice(1)); e.code = 'MODULE_NOT_FOUND'; throw e; }
  if (id[0] === '!') return require(id.slice(1));
  if (cache[id]) return cache[id].exports;
  var m = cache[id] = {exports: {}, id: id, loaded: false}, map = files[id][0];
  function find(name) { return load(own.call(map, name) ? map[name] : \"?Cannot find module '\" + name + \"'\"); }
  try { files[id][1].call(m.exports, m, m.exports, find, process, world, world, world, '/' + id, '/'); }
  catch (e) { delete cache[id]; throw e; }
  m.loaded = true;
  return m.exports;
}
";

/// The text in quotes at the start, and what follows it.
pub(crate) fn literal(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let quote = text.chars().next().filter(|c| "'\"`".contains(*c))?;
    let (name, rest) = text[1..].split_once(quote)?;
    let rest = rest.trim_start();
    let plain = !name.contains(['\n', '\\', '$']);
    (plain && (rest.starts_with(')') || rest.starts_with(','))).then_some((name, rest))
}

/// Names in `require('...')`. One in a comment does no harm.
fn required(code: &str) -> Vec<&str> {
    let mut found = vec![];
    for (at, _) in code.match_indices("require") {
        let member = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.');
        if code[..at].ends_with(member) {
            continue;
        }
        let after = code[at + "require".len()..].trim_start();
        found.extend(
            after
                .strip_prefix('(')
                .and_then(literal)
                .map(|(name, _)| name),
        );
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Whether a file is an ES module although nothing else says so.
fn looks_like_module(code: &str) -> bool {
    let start = |line: &str| {
        let line = line.trim_start();
        let follows = |word: &str| {
            let rest = line.strip_prefix(word);
            rest.is_some_and(|r| r.starts_with([' ', '{', '*', '"', '\'']))
        };
        follows("import") || follows("export")
    };
    code.lines().any(start)
}

pub(crate) struct Builder {
    pub registry: Registry,
    converter: Converter,
    packages: HashMap<String, Package>,
}

impl Builder {
    pub fn new(registry: Registry) -> Self {
        Self {
            registry,
            converter: Converter::default(),
            packages: HashMap::new(),
        }
    }

    async fn package(&mut self, name: &str, version: &str) -> Result<String, String> {
        let id = format!("{name}@{version}");
        if !self.packages.contains_key(&id) {
            let package = self.registry.package(name, version).await?;
            self.packages.insert(id.clone(), package);
        }
        Ok(id)
    }

    /// One script that sets `module.exports` to what `path` of the package exports.
    pub async fn build(&mut self, name: &str, version: &str, path: &str) -> Result<String, String> {
        let id = self.package(name, version).await?;
        let first = match self.packages[&id].entry(path) {
            Some(Target::File(file)) => file,
            _ => return Err(format!("package {id} has no file for {path}")),
        };
        let start = format!("{id}/{first}");
        let mut waiting = VecDeque::from([(id, first)]);
        // Files by name, with what their names stand for.
        let mut done: BTreeMap<String, (Map<String, Value>, String)> = BTreeMap::new();
        while let Some((id, file)) = waiting.pop_front() {
            let key = format!("{id}/{file}");
            if done.contains_key(&key) {
                continue;
            }
            if done.len() == MAX_FILES {
                return Err(format!("package {name} needs more than {MAX_FILES} files"));
            }
            let (code, names) = self.code(&id, &file).await?;
            let mut map = Map::new();
            for name in names {
                let target = match self.find(&id, &file, &name).await? {
                    Found::File(package, file) => {
                        let target = format!("{package}/{file}");
                        waiting.push_back((package, file));
                        target.into()
                    }
                    Found::Empty => json!(0),
                    Found::Other(text) => text.into(),
                };
                map.insert(name, target);
            }
            done.insert(key, (map, code));
        }
        let mut out = String::from("module.exports = (function () {\nvar files = {\n");
        for (key, (map, code)) in done {
            out.push_str(&format!(
                "{}: [{}, function (module, exports, require, process, global, globalThis, self, __filename, __dirname) {{\n{code}\n}}],\n",
                Value::from(key),
                Value::from(map),
            ));
        }
        out.push_str("};\nvar world = {};\n");
        for name in GLOBALS {
            out.push_str(&format!(
                "if (typeof {name} !== 'undefined') world.{name} = {name};\n"
            ));
        }
        out.push_str("world.globalThis = world.global = world.self = world;\n");
        out.push_str(LOADER);
        out.push_str(&format!("return load({});\n}})();\n", Value::from(start)));
        Ok(out)
    }

    /// A file as CommonJS, and the names it requires.
    async fn code(&mut self, id: &str, file: &str) -> Result<(String, Vec<String>), String> {
        let package = &self.packages[id];
        let failed = |e: String| format!("package {id}, file {file}: {e}");
        let bytes = package.files.get(file).cloned().unwrap_or_default();
        let text = String::from_utf8(bytes).map_err(|_| failed("it is not text".into()))?;
        if file.ends_with(".json") {
            let v: Value = serde_json::from_str(&text).map_err(|e| failed(e.to_string()))?;
            return Ok((format!("module.exports = {v};"), vec![]));
        }
        let text = text.trim_start_matches('\u{feff}');
        let mut text = match text.starts_with("#!") {
            true => text.split_once('\n').map_or("", |(_, rest)| rest),
            false => text,
        }
        .to_owned();
        let ending = file.rsplit('.').next().unwrap_or_default();
        let is_module = match ending {
            "mjs" => true,
            "cjs" => false,
            _ => package.manifest["type"] == "module" || looks_like_module(&text),
        };
        if is_module {
            text = self.converter.convert(text).await.map_err(failed)?;
            // CommonJS has no such thing. Packages use it to find files next to them.
            text = text.replace("import.meta", "({url: 'file:///' + __filename})");
        }
        // The next line must not become part of a comment.
        text.push('\n');
        let names = required(&text).into_iter().map(str::to_owned).collect();
        Ok((text, names))
    }

    async fn find(&mut self, id: &str, file: &str, name: &str) -> Result<Found, String> {
        let package = &self.packages[id];
        let missing = || Found::Other(format!("?Cannot find module '{name}'"));
        let here = |target: Option<Target>| match target {
            Some(Target::File(f)) => Found::File(id.to_owned(), f),
            Some(Target::Empty) => Found::Empty,
            None => missing(),
        };
        let mut wanted = name.to_owned();
        if name.starts_with('#') {
            match package.internal(name) {
                Some(target) if target.starts_with('.') => {
                    return Ok(here(package.relative("", &target)))
                }
                Some(target) => wanted = target,
                None => return Ok(missing()),
            }
        }
        if wanted.starts_with(['.', '/']) {
            return Ok(here(package.relative(file, &wanted)));
        }
        match &package.manifest["browser"][&wanted] {
            Value::Bool(false) => return Ok(Found::Empty),
            Value::String(s) if s.starts_with('.') => return Ok(here(package.relative("", s))),
            Value::String(s) => wanted = s.clone(),
            _ => {}
        }
        let scoped = usize::from(wanted.starts_with('@'));
        let end = wanted.match_indices('/').nth(scoped).map(|(i, _)| i);
        let (dependency, path) = wanted.split_at(end.unwrap_or(wanted.len()));
        let path = format!(".{path}");
        if dependency == package.name {
            return Ok(here(package.entry(&path)));
        }
        let lists = ["dependencies", "peerDependencies", "optionalDependencies"];
        let range = lists
            .iter()
            .find_map(|l| package.manifest[l][dependency].as_str());
        let Some(range) = range.filter(|_| !wanted.starts_with("node:")) else {
            let module = wanted.trim_start_matches("node:").trim_end_matches('/');
            let first = module.split('/').next().unwrap_or_default();
            return Ok(match first {
                _ if BUILT_IN.contains(&module) => Found::Other(format!("!{module}")),
                m if MISSING.contains(&m) || wanted.starts_with("node:") => Found::Other(format!(
                    "?Package {id} needs the Node module {module}, which scripts do not have"
                )),
                _ => missing(),
            });
        };
        // `npm:other@range` gives a package another name.
        let (dependency, range) = match range.strip_prefix("npm:") {
            Some(alias) => {
                let split = alias.rfind('@').filter(|i| *i > 0).unwrap_or(alias.len());
                (&alias[..split], alias[split..].trim_start_matches('@'))
            }
            None => (dependency, range),
        };
        let (dependency, range) = (dependency.to_owned(), range.to_owned());
        let version = self.registry.best(&dependency, &range).await?;
        let other = self.package(&dependency, &version).await?;
        Ok(match self.packages[&other].entry(&path) {
            Some(Target::File(f)) => Found::File(other, f),
            Some(Target::Empty) => Found::Empty,
            None => missing(),
        })
    }
}

enum Found {
    /// A package and a file in it.
    File(String, String),
    Empty,
    /// Something that the loader understands.
    Other(String),
}
