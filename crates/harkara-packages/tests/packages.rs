use base64::{prelude::BASE64_STANDARD, Engine};
use harkara_packages::{specifiers, Packages, Registries};
use serde_json::{json, Value};
use sha2::Digest;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Answers = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// A registry on this computer.
struct Registry {
    address: String,
    answers: Answers,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Registry {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (answers, asked) = (Answers::default(), Arc::new(Mutex::new(vec![])));
        let (a, b) = (answers.clone(), asked.clone());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = vec![0; 8192];
                let n = stream.read(&mut buffer).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buffer[..n]).into_owned();
                let path = text.split(' ').nth(1).unwrap_or_default().to_owned();
                b.lock().unwrap().push(path.clone());
                let found = a.lock().unwrap().get(&path).cloned();
                let (status, body) = match found {
                    Some(body) => ("200 OK", body),
                    None => ("404 Not Found", b"{}".to_vec()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            }
        });
        Self {
            address,
            answers,
            asked,
        }
    }

    fn publish(&self, name: &str, version: &str, manifest: Value, files: &[(&str, &str)]) {
        let mut manifest = manifest;
        manifest["name"] = name.into();
        manifest["version"] = version.into();
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            vec![],
            flate2::Compression::fast(),
        ));
        let mut add = |path: &str, text: &str| {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, format!("package/{path}"), text.as_bytes())
                .unwrap();
        };
        add("package.json", &manifest.to_string());
        files.iter().for_each(|(p, t)| add(p, t));
        let bytes = tar.into_inner().unwrap().finish().unwrap();
        let file = format!("/{name}/-/{version}.tgz");
        manifest["dist"] = json!({"tarball": format!("{}{file}", self.address),
            "integrity": format!("sha512-{}", BASE64_STANDARD.encode(sha2::Sha512::digest(&bytes)))});
        let mut all = self.answers.lock().unwrap();
        all.insert(file, bytes);
        let entry = all
            .entry(format!("/{}", name.replace('/', "%2f")))
            .or_insert_with(|| b"{}".to_vec());
        let mut about: Value = serde_json::from_slice(entry).unwrap();
        about["versions"][version] = manifest;
        about["dist-tags"]["latest"] = version.into();
        *entry = about.to_string().into_bytes();
    }

    fn packages(&self, folder: &Path) -> Packages {
        let registries = Registries {
            npm: self.address.clone(),
            jsr: self.address.clone(),
        };
        Packages::new(folder, registries)
    }
}

/// Runs a script with its packages and returns what `pm.test` said.
async fn run(packages: &Packages, script: &str) -> Vec<String> {
    let found = packages
        .resolve(
            &specifiers(script),
            &Default::default(),
            &Default::default(),
        )
        .await;
    let sandbox = harkara_script::Sandbox::new(Default::default());
    let mut events = sandbox.execute(harkara_script::Execution {
        id: "1".into(),
        event: json!({"listen": "test", "script": {"exec": [script]}}),
        context: json!({}),
        cursor: json!({}),
        legacy: json!({}),
        timeout: None,
        bodies: vec![],
        packages: Some(found),
    });
    let mut out = vec![];
    while let Some(e) = events.recv().await {
        match e {
            harkara_script::Event::Console { args, .. } => out.push(
                args.iter()
                    .map(|a| a.as_str().map_or(a.to_string(), str::to_owned))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            harkara_script::Event::Error(e) => out.push(format!(
                "error {}",
                e["message"].as_str().unwrap_or_default()
            )),
            _ => {}
        }
    }
    out
}

#[test]
fn package_names_are_found_in_scripts() {
    let text = "const a = pm.require('npm:a@1.0.0'); pm . require ( \"jsr:@s/b\" ); pm.require(`npm:@x/y@2`); require('lodash'); xpm.require('npm:no'); pm.require('team-package'); pm.require('npm:a@1.0.0')";
    assert_eq!(specifiers(text), ["npm:a@1.0.0", "jsr:@s/b", "npm:@x/y@2"]);
}

#[tokio::test]
async fn packages_load_with_their_dependencies() {
    let r = Registry::start().await;
    r.publish(
        "dep",
        "1.4.0",
        json!({}),
        &[("index.js", "module.exports = '1.4'")],
    );
    r.publish(
        "dep",
        "1.9.0",
        json!({}),
        &[
            ("index.js", "module.exports = '1.9'"),
            ("sub/x.json", "{\"j\": 1}"),
        ],
    );
    r.publish(
        "dep",
        "2.0.0",
        json!({}),
        &[("index.js", "module.exports = '2.0'")],
    );
    r.publish("main", "1.0.0", json!({"main": "lib", "dependencies": {"dep": "^1.2.0", "unused": "*"}}), &[
        ("lib/index.js", "#!/usr/bin/env node\nvar d = require('dep'); exports.dep = d; exports.json = require('dep/sub/x').j; exports.near = require('./near'); exports.env = process.env.NODE_ENV; exports.path = require('path').join('a', 'b')"),
        ("lib/near.js", "exports.a = 1; exports.main = Object.keys(require('.'))"),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let script = "const m = pm.require('npm:main@1.0.0'); console.log(m.dep, m.json, m.near.a, m.near.main.join(), m.env, m.path)";
    let packages = r.packages(dir.path());
    assert_eq!(
        run(&packages, script).await,
        ["1.9 1 1 dep,json production a/b"]
    );
    let asked = r.asked.lock().unwrap().len();
    // Later runs need no network, also after a restart.
    assert_eq!(run(&packages, script).await.len(), 1);
    assert_eq!(
        run(&r.packages(dir.path()), script).await,
        ["1.9 1 1 dep,json production a/b"]
    );
    assert_eq!(r.asked.lock().unwrap().len(), asked);
    assert!(!r.asked.lock().unwrap().iter().any(|p| p.contains("unused")));
}

#[tokio::test]
async fn es_modules_and_jsr_packages_work() {
    let r = Registry::start().await;
    r.publish("esm", "1.0.0", json!({"type": "module", "exports": {".": {"types": "./x.d.ts", "import": "./main.js"}, "./sub/*": "./parts/*.js", "./no": null}}), &[
        ("main.js", "import part, { two } from './parts/one.js'; import * as all from 'esm/sub/one'; export default () => part + two; export const names = Object.keys(all).sort().join(); export * from './parts/three.js';"),
        ("parts/one.js", "export default 1; export let two = 2;"),
        ("parts/three.js", "export class Three { #x = 3; get x() { return this.#x } }"),
    ]);
    r.publish(
        "@jsr/std__thing",
        "0.2.0",
        json!({"type": "module", "exports": {".": {"default": "./mod.js"}}}),
        &[("mod.js", "export function f() { return 'jsr' }")],
    );
    let dir = tempfile::tempdir().unwrap();
    let script = "const e = pm.require('npm:esm@1.0.0'); console.log(e.default(), e.names, new e.Three().x, pm.require('npm:esm@1.0.0/sub/one').two); console.log(pm.require('jsr:@std/thing@0.2.0').f())";
    assert_eq!(
        run(&r.packages(dir.path()), script).await,
        ["3 default,two 3 2", "jsr"]
    );
}

#[tokio::test]
async fn a_package_without_a_version_stays_at_the_first_one() {
    let r = Registry::start().await;
    r.publish(
        "p",
        "1.0.0",
        json!({}),
        &[("index.js", "module.exports = 'old'")],
    );
    let dir = tempfile::tempdir().unwrap();
    let script = "console.log(pm.require('npm:p'))";
    assert_eq!(run(&r.packages(dir.path()), script).await, ["old"]);
    r.publish(
        "p",
        "2.0.0",
        json!({}),
        &[("index.js", "module.exports = 'new'")],
    );
    assert_eq!(run(&r.packages(dir.path()), script).await, ["old"]);
}

#[tokio::test]
async fn problems_are_reported_by_the_script() {
    let r = Registry::start().await;
    r.publish(
        "bad",
        "1.0.0",
        json!({}),
        &[("index.js", "module.exports = 1")],
    );
    r.answers
        .lock()
        .unwrap()
        .insert("/bad/-/1.0.0.tgz".into(), b"changed".to_vec());
    r.publish("node", "1.0.0", json!({}), &[("index.js", "require('fs')")]);
    r.publish(
        "soft",
        "1.0.0",
        json!({}),
        &[(
            "index.js",
            "try { require('fs') } catch (e) { exports.e = 'soft' }",
        )],
    );
    r.publish(
        "peek",
        "1.0.0",
        json!({}),
        &[(
            "index.js",
            "globalThis.Array = 1; exports.pm = typeof pm + typeof self.Map",
        )],
    );
    r.publish(
        "out",
        "1.0.0",
        json!({"main": "../../../../etc/hosts"}),
        &[],
    );
    let dir = tempfile::tempdir().unwrap();
    for (name, expected) in [
        ("bad@1.0.0", "checksum"),
        ("missing@1.0.0", "not found"),
        ("bad@9.0.0", "no version 9.0.0"),
        ("bad@^1.0.0", "exact version"),
        ("node@1.0.0", "Node module fs"),
        ("out@1.0.0", "no file"),
        ("../x@1.0.0", "not a package name"),
    ] {
        let out = run(
            &r.packages(dir.path()),
            &format!("pm.require('npm:{name}')"),
        )
        .await;
        assert!(
            out[0].starts_with("error") && out[0].contains(expected),
            "{name}: {out:?}"
        );
    }
    let out = run(
        &r.packages(dir.path()),
        "console.log(pm.require('npm:soft@1.0.0').e, pm.require('npm:peek@1.0.0').pm, typeof Array)",
    )
    .await;
    assert_eq!(out, ["soft undefinedfunction function"]);
}
