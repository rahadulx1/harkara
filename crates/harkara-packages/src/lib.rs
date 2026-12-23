//! Packages for `pm.require('npm:...')` and `pm.require('jsr:...')`.
//!
//! A package and what it needs become one script, which the sandbox runs like any other script,
//! without access to files, processes or the network. Results are kept in a folder, so the network
//! is only needed once. Nothing of a package runs while it is installed.

mod bundle;
mod resolve;

use harkara_http::{Client, Payload, Request, Settings};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

/// Where packages come from.
#[derive(Debug, Clone)]
pub struct Registries {
    pub npm: String,
    /// JSR offers its packages in the format of npm there.
    pub jsr: String,
}

impl Default for Registries {
    fn default() -> Self {
        Self {
            npm: "https://registry.npmjs.org".into(),
            jsr: "https://npm.jsr.io".into(),
        }
    }
}

impl Registries {
    /// `HARKARA_NPM_REGISTRY` and `HARKARA_JSR_REGISTRY` replace the public ones.
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let address = |name, default| {
            var(name).map_or(default, |v: String| v.trim_end_matches('/').to_owned())
        };
        let public = Self::default();
        Self {
            npm: address("HARKARA_NPM_REGISTRY", public.npm),
            jsr: address("HARKARA_JSR_REGISTRY", public.jsr),
        }
    }
}

/// Finds packages and remembers them.
#[derive(Clone)]
pub struct Packages(Arc<Shared>);

struct Shared {
    folder: PathBuf,
    registries: Registries,
    /// Finished scripts by specifier.
    ready: Mutex<HashMap<String, Arc<str>>>,
    /// Keeps two requests from building the same package at once.
    building: tokio::sync::Mutex<()>,
}

/// `kind:name@version/path`
#[derive(Debug, Clone, PartialEq)]
struct Specifier {
    is_jsr: bool,
    /// The name in the registry.
    name: String,
    version: Option<String>,
    /// `.` or `./path`
    path: String,
}

impl Specifier {
    fn parse(text: &str) -> Result<Self, String> {
        let bad = || format!("{text} is not a package name");
        let (kind, rest) = text.split_once(':').ok_or_else(bad)?;
        let scoped = usize::from(rest.starts_with('@'));
        let end = rest.match_indices('/').nth(scoped).map(|(i, _)| i);
        let (package, path) = rest.split_at(end.unwrap_or(rest.len()));
        let (name, version) = match package[scoped..].split_once('@') {
            Some((name, version)) => (&package[..scoped + name.len()], Some(version.to_owned())),
            None => (package, None),
        };
        let part = |p: &str| {
            let fine = |c: char| c.is_ascii_alphanumeric() || "-_.~".contains(c);
            !p.is_empty() && !p.starts_with('.') && p.chars().all(fine)
        };
        let valid = match name.strip_prefix('@').map(|n| n.split_once('/')) {
            Some(Some((scope, name))) => part(scope) && part(name),
            Some(None) => false,
            None => part(name),
        };
        let is_jsr = kind == "jsr";
        if !valid || (is_jsr && scoped == 0) || path.split('/').any(|p| p == "..") {
            return Err(bad());
        }
        if let Some(v) = &version {
            let exact = node_semver::Version::parse(v).is_ok_and(|p| p.to_string() == *v);
            if !exact {
                return Err(format!("{text} needs an exact version, such as 1.2.3"));
            }
        }
        Ok(Self {
            is_jsr,
            name: match is_jsr {
                true => format!("@jsr/{}", name[1..].replace('/', "__")),
                false => name.into(),
            },
            version,
            path: format!(".{path}"),
        })
    }
}

/// The packages that a script names, as it names them. Only plain text counts, because they are
/// loaded before the script starts.
pub fn specifiers(script: &str) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    for (at, _) in script.match_indices("require") {
        let before = script[..at].trim_end();
        let Some(object) = before.strip_suffix('.').map(str::trim_end) else {
            continue;
        };
        let is_pm = object.strip_suffix("pm").is_some_and(|b| {
            !b.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))
        });
        let after = script[at + "require".len()..].trim_start();
        let name = after.strip_prefix('(').and_then(bundle::literal);
        if let Some((name, _)) = name.filter(|_| is_pm) {
            let external = name.starts_with("npm:") || name.starts_with("jsr:");
            if external && !found.iter().any(|f| f == name) {
                found.push(name.to_owned());
            }
        }
    }
    found
}

impl Packages {
    pub fn new(folder: &Path, registries: Registries) -> Self {
        Self(Arc::new(Shared {
            folder: folder.to_owned(),
            registries,
            ready: Mutex::default(),
            building: Default::default(),
        }))
    }

    /// What the sandbox needs to know: for each name `{data}` with a script, or `{error}`.
    pub async fn resolve(&self, names: &[String], client: &Client, settings: &Settings) -> Value {
        let mut out = Map::new();
        for name in names {
            let entry = match self.one(name, client, settings).await {
                Ok(script) => json!({"data": &*script}),
                Err(e) => json!({"error": e}),
            };
            out.insert(name.clone(), entry);
        }
        out.into()
    }

    async fn one(
        &self,
        name: &str,
        client: &Client,
        settings: &Settings,
    ) -> Result<Arc<str>, String> {
        let ready = || {
            let ready = self.0.ready.lock().unwrap_or_else(|e| e.into_inner());
            ready.get(name).cloned()
        };
        if let Some(script) = ready() {
            return Ok(script);
        }
        let mut specifier = Specifier::parse(name)?;
        let _building = self.0.building.lock().await;
        if let Some(script) = ready() {
            return Ok(script);
        }
        let registry = match specifier.is_jsr {
            true => &self.0.registries.jsr,
            false => &self.0.registries.npm,
        };
        let registry = resolve::Registry {
            // Packages of JSR may need some from npm, and the other way round.
            address: registry.clone(),
            npm: self.0.registries.npm.clone(),
            jsr: self.0.registries.jsr.clone(),
            client: client.clone(),
            settings: Settings {
                // Code from an unknown server is never worth it.
                verify_tls: true,
                client_certs: vec![],
                unix_sockets: Some(vec![]),
                timeout: Some(settings.timeout.unwrap_or(Duration::from_secs(60))),
                ..settings.clone()
            },
            about: HashMap::new(),
        };
        let mut builder = bundle::Builder::new(registry);
        let pins = self.0.folder.join("versions.json");
        let key = format!(
            "{}{}",
            if specifier.is_jsr { "jsr:" } else { "npm:" },
            specifier.name
        );
        let version = match specifier.version.take() {
            Some(v) => v,
            None => {
                let text = tokio::fs::read_to_string(&pins).await.unwrap_or_default();
                let mut known: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
                match known[&key].as_str() {
                    Some(v) => v.to_owned(),
                    None => {
                        let v = builder.registry.latest(&specifier.name).await?;
                        known[&key] = v.as_str().into();
                        self.keep(&pins, &known.to_string()).await?;
                        v
                    }
                }
            }
        };
        let path = specifier.path.trim_start_matches(['.', '/']);
        let file = format!("{key}@{version}!{path}.js").replace([':', '/'], "+");
        let file = self.0.folder.join(file);
        let script = match tokio::fs::read_to_string(&file).await {
            Ok(script) => script,
            Err(_) => {
                let script = builder
                    .build(&specifier.name, &version, &specifier.path)
                    .await?;
                // A folder that cannot be written only costs time.
                let _ = self.keep(&file, &script).await;
                script
            }
        };
        let script: Arc<str> = script.into();
        let mut all = self.0.ready.lock().unwrap_or_else(|e| e.into_inner());
        all.insert(name.to_owned(), script.clone());
        Ok(script)
    }

    async fn keep(&self, path: &Path, text: &str) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("could not store packages: {e}");
        tokio::fs::create_dir_all(&self.0.folder)
            .await
            .map_err(failed)?;
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(format!(".{}", std::process::id()));
        tokio::fs::write(&temporary, text).await.map_err(failed)?;
        tokio::fs::rename(&temporary, path).await.map_err(failed)
    }
}

async fn download(client: &Client, settings: &Settings, url: &str) -> Result<Vec<u8>, String> {
    let mut request = Request::new("GET", url);
    request.payload = Payload::Empty;
    request.headers = vec![
        // The short form, without descriptions.
        (
            "Accept".into(),
            "application/vnd.npm.install-v1+json, */*;q=0.8".into(),
        ),
        ("User-Agent".into(), "HarkaraRuntime".into()),
    ];
    let response = client
        .send(request, settings, None)
        .await
        .map_err(|e| e.to_string())?;
    match response.last().status {
        200 => Ok(response.body.to_vec()),
        404 => Err("not found".into()),
        status => Err(format!("the registry answered with status {status}")),
    }
}
