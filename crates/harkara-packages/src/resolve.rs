//! Versions, downloads and the rules for finding a file in a package.

use crate::download;
use base64::{prelude::BASE64_STANDARD, Engine};
use harkara_http::{Client, Settings};
use node_semver::{Range, Version};
use serde_json::Value;
use sha2::Digest;
use std::{
    collections::HashMap,
    io::Read,
    path::{Component, Path},
};

/// Postman has the same limit.
const MAX_SIZE: u64 = 50 * 1024 * 1024;

pub(crate) struct Registry {
    pub address: String,
    pub npm: String,
    pub jsr: String,
    pub client: Client,
    pub settings: Settings,
    /// Registry entries that were read already.
    pub about: HashMap<String, Value>,
}

/// An unpacked package.
pub(crate) struct Package {
    pub name: String,
    pub manifest: Value,
    pub files: HashMap<String, Vec<u8>>,
}

impl Registry {
    fn address_of(&self, name: &str) -> &str {
        match name.starts_with("@jsr/") {
            true => &self.jsr,
            false if self.address == self.jsr => &self.npm,
            false => &self.address,
        }
    }

    async fn about(&mut self, name: &str) -> Result<&Value, String> {
        if !self.about.contains_key(name) {
            let url = format!("{}/{}", self.address_of(name), name.replace('/', "%2f"));
            let found = download(&self.client, &self.settings, &url).await;
            let bytes = found.map_err(|e| format!("package {name}: {e}"))?;
            let about = serde_json::from_slice(&bytes);
            let about = about.map_err(|e| format!("package {name}: {e}"))?;
            self.about.insert(name.into(), about);
        }
        Ok(&self.about[name])
    }

    pub async fn latest(&mut self, name: &str) -> Result<String, String> {
        let about = self.about(name).await?;
        let latest = about["dist-tags"]["latest"].as_str();
        let latest = latest.filter(|v| Version::parse(v).is_ok());
        latest
            .map(str::to_owned)
            .ok_or_else(|| format!("package {name} has no version"))
    }

    /// The newest version that fits, preferring the one that new users get, as npm does.
    pub async fn best(&mut self, name: &str, wanted: &str) -> Result<String, String> {
        let about = self.about(name).await?;
        if let Some(tagged) = about["dist-tags"][wanted].as_str() {
            return Ok(tagged.to_owned());
        }
        let none = || format!("package {name} has no version {wanted}");
        let range = Range::parse(wanted).map_err(|_| none())?;
        let fits = |v: &str| Version::parse(v).ok().filter(|v| range.satisfies(v));
        if let Some(latest) = about["dist-tags"]["latest"].as_str() {
            if fits(latest).is_some() {
                return Ok(latest.to_owned());
            }
        }
        let versions = about["versions"].as_object().into_iter().flatten();
        let best = versions
            .filter_map(|(v, _)| Some((fits(v)?, v)))
            .max_by(|a, b| a.0.cmp(&b.0));
        best.map(|(_, v)| v.clone()).ok_or_else(none)
    }

    pub async fn package(&mut self, name: &str, version: &str) -> Result<Package, String> {
        let about = &self.about(name).await?["versions"][version];
        let dist = about["dist"].clone();
        let url = dist["tarball"].as_str();
        let url = url.ok_or_else(|| format!("package {name} has no version {version}"))?;
        let failed = |e: String| format!("package {name}@{version}: {e}");
        if !url.starts_with("https://") && !self.address_of(name).starts_with("http://") {
            return Err(failed("its address is not secure".into()));
        }
        let bytes = download(&self.client, &self.settings, url)
            .await
            .map_err(failed)?;
        check(&bytes, &dist).map_err(failed)?;
        let files = unpack(&bytes).map_err(failed)?;
        let manifest = files.get("package.json").map(|b| serde_json::from_slice(b));
        let manifest = manifest.ok_or_else(|| failed("it has no package.json".into()))?;
        Ok(Package {
            name: name.into(),
            manifest: manifest.map_err(|e| failed(e.to_string()))?,
            files,
        })
    }
}

/// Compares the download with what the registry promised.
fn check(bytes: &[u8], dist: &Value) -> Result<(), String> {
    let wrong = || "its checksum is wrong".to_owned();
    let integrity = dist["integrity"].as_str().unwrap_or_default();
    let strong = integrity
        .split_whitespace()
        .find_map(|i| i.strip_prefix("sha512-"));
    if let Some(expected) = strong {
        let expected = expected.split('?').next().unwrap_or_default();
        let found = BASE64_STANDARD.encode(sha2::Sha512::digest(bytes));
        return (found == expected).then_some(()).ok_or_else(wrong);
    }
    // Packages from before 2017 have nothing better.
    let expected = dist["shasum"].as_str().ok_or("it has no checksum")?;
    let digest = sha1::Sha1::digest(bytes);
    let found: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    (found == expected).then_some(()).ok_or_else(wrong)
}

fn unpack(bytes: &[u8]) -> Result<HashMap<String, Vec<u8>>, String> {
    let limited = flate2::read::GzDecoder::new(bytes).take(MAX_SIZE + 1);
    let mut archive = tar::Archive::new(limited);
    let mut files = HashMap::new();
    let mut size = 0;
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        size += entry.size();
        if size > MAX_SIZE {
            return Err("it is larger than 50 MB".into());
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        // The first folder has any name.
        let inner = normal(&path.components().skip(1).collect::<std::path::PathBuf>());
        let mut content = vec![];
        entry.read_to_end(&mut content).map_err(|e| e.to_string())?;
        if let Some(inner) = inner {
            files.insert(inner, content);
        }
    }
    Ok(files)
}

/// A path without `.` and `..`, or `None` if it leaves the package.
fn normal(path: &Path) -> Option<String> {
    let mut parts: Vec<&str> = vec![];
    for part in path.components() {
        match part {
            Component::Normal(p) => parts.push(p.to_str()?),
            Component::ParentDir => _ = parts.pop()?,
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// What a name inside a package stands for.
#[derive(Debug, PartialEq)]
pub(crate) enum Target {
    File(String),
    /// The package says that it needs nothing in place of this one.
    Empty,
}

impl Package {
    /// The file for `.` or `./path`, seen from outside.
    pub fn entry(&self, path: &str) -> Option<Target> {
        let exports = &self.manifest["exports"];
        if !exports.is_null() {
            let sets: [&[&str]; 2] = [
                &["browser", "require", "default"],
                &["browser", "import", "module", "default"],
            ];
            let found = sets.iter().find_map(|set| export(exports, path, set))?;
            return self.file(&found);
        }
        if path != "." {
            return self.file(path);
        }
        let named = ["browser", "main"]
            .iter()
            .find_map(|k| self.manifest[k].as_str());
        let main = named.and_then(|main| self.file(main));
        main.or_else(|| self.file("index")).or_else(|| {
            let module = self.manifest["module"].as_str();
            module.and_then(|m| self.file(m))
        })
    }

    /// The file for a name that is relative to `from`.
    pub fn relative(&self, from: &str, name: &str) -> Option<Target> {
        let folder = Path::new(from).parent().unwrap_or(Path::new(""));
        self.file(folder.join(name).to_str()?)
    }

    /// `#name` of a package's own `imports`.
    pub fn internal(&self, name: &str) -> Option<String> {
        let set = ["browser", "require", "import", "default"];
        export(&self.manifest["imports"], name, &set)
    }

    fn file(&self, path: &str) -> Option<Target> {
        let path = normal(Path::new(path))?;
        let endings = [
            "",
            ".js",
            ".json",
            ".cjs",
            ".mjs",
            "/index.js",
            "/index.json",
            "/index.cjs",
        ];
        let named = |e: &&str| match path.is_empty() {
            true => e.trim_start_matches('/').to_owned(),
            false => format!("{path}{e}"),
        };
        let mut found = endings
            .iter()
            .map(named)
            .find(|p| self.files.contains_key(p));
        if found.is_none() {
            // A folder with its own package.json.
            let inner = self.files.get(&format!("{path}/package.json"));
            let inner = inner.and_then(|b| serde_json::from_slice::<Value>(b).ok());
            let main = inner.as_ref().and_then(|v| v["main"].as_str());
            if let Some(main) = main {
                return self.file(&format!("{path}/{main}"));
            }
        }
        let mut found = found.take()?;
        match &self.manifest["browser"][format!("./{found}")] {
            Value::Bool(false) => return Some(Target::Empty),
            Value::String(other) => found = normal(Path::new(other))?,
            _ => {}
        }
        self.files
            .contains_key(&found)
            .then_some(Target::File(found))
    }
}

/// Looks up `exports` or `imports` of a package.json.
fn export(map: &Value, path: &str, set: &[&str]) -> Option<String> {
    fn pick(v: &Value, star: Option<&str>, set: &[&str]) -> Option<String> {
        match v {
            Value::String(s) => Some(star.map_or(s.clone(), |star| s.replace('*', star))),
            Value::Array(list) => list.iter().find_map(|v| pick(v, star, set)),
            Value::Object(m) => {
                let mut fitting = m.iter().filter(|(k, _)| set.contains(&k.as_str()));
                fitting.find_map(|(_, v)| pick(v, star, set))
            }
            _ => None,
        }
    }
    let has_paths =
        |m: &serde_json::Map<String, Value>| m.keys().any(|k| k.starts_with(['.', '#']));
    let Some(paths) = map.as_object().filter(|m| has_paths(m)) else {
        return pick(map, None, set).filter(|_| path == ".");
    };
    if let Some(v) = paths.get(path) {
        return pick(v, None, set);
    }
    let fits = |(pattern, v): (&String, &Value)| {
        let (start, end) = pattern.split_once('*')?;
        let star = path.strip_prefix(start)?.strip_suffix(end)?;
        Some((start.len(), pick(v, Some(star), set)))
    };
    let best = paths
        .iter()
        .filter_map(fits)
        .max_by_key(|(length, _)| *length);
    best?.1
}
