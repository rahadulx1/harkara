use echo_server::start;
use futures_util::StreamExt;
use harkara_desk::backend::{
    combine, Backend, Command, EnvironmentRow, Event, RunSettings, Tool, ToolEvent,
};
use serde_json::{json, Value};
use std::path::Path;

struct App {
    backend: Backend,
    events: futures_channel::mpsc::UnboundedReceiver<Event>,
}

impl App {
    fn open(dir: &Path) -> Self {
        let (backend, events) = Backend::start(
            dir.join("h.db"),
            Box::new(harkara_store::MemoryKey::default()),
        );
        Self { backend, events }
    }
    async fn wait<T>(&mut self, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let find = async {
            loop {
                let event = self.events.next().await.expect("the backend stopped");
                if let Some(found) = pick(&event) {
                    return found;
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(40), find)
            .await
            .expect("no such event")
    }
}

fn collection(host: &str) -> String {
    let script = |listen: &str, code: &str| json!({"listen": listen, "script": {"exec": [code]}});
    json!({"info": {"name": "C", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{t}}"}]},
        "variable": [{"key": "t", "value": "tok"}, {"key": "host", "value": host}],
        "event": [script("test", "pm.test('from collection', () => {}); pm.environment.set('seen', pm.response.code); console.log('hi', {a: 1})")],
        "item": [{"name": "One", "request": "http://{{host}}/one"}]}).to_string()
}

#[tokio::test]
async fn a_request_is_imported_sent_saved_and_remembered() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.wait(|e| matches!(e, Event::Ready(_)).then_some(()))
        .await;
    app.backend
        .send(Command::Import(collection(&host.to_string())));
    let id = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some(c[0].rows[0].id.clone())
            } else {
                None
            }
        })
        .await;
    app.backend.send(Command::Import(
        json!({"name": "E", "values": [{"key": "seen", "value": "no"}]}).to_string(),
    ));
    let env = app
        .wait(|e| {
            if let Event::Environments(l) = e {
                Some(l[0].id.clone())
            } else {
                None
            }
        })
        .await;

    app.backend.send(Command::Open(id.clone()));
    let mut item = app
        .wait(|e| {
            if let Event::Opened { item, .. } = e {
                Some(item.clone())
            } else {
                None
            }
        })
        .await;
    item["request"] = json!({"method": "POST", "url": "http://{{host}}/edited"});
    app.backend.send(Command::Send {
        tab: 7,
        item_id: Some(id.clone()),
        item: item.clone(),
        environment: Some(env.clone()),
    });
    let line = app
        .wait(|e| {
            if let Event::Log {
                tab: 7,
                level,
                text,
            } = e
            {
                Some(format!("{level} {text}"))
            } else {
                None
            }
        })
        .await;
    assert_eq!(line, "log hi {\"a\":1}");
    let outcome = app
        .wait(|e| {
            if let Event::Sent { tab: 7, outcome } = e {
                Some(outcome.clone())
            } else {
                None
            }
        })
        .await;
    assert_eq!(outcome.execution.assertions[0].name, "from collection");
    assert!(outcome.pretty.as_ref().unwrap().len() > 3);
    let sent = log.lock().unwrap()[0].clone();
    assert_eq!(
        (sent.path.as_str(), sent.header("authorization")),
        ("/edited", Some("Bearer tok"))
    );

    app.backend.send(Command::Save {
        item_id: id.clone(),
        item,
    });
    app.wait(|e| matches!(e, Event::Collections(c) if c[0].rows[0].method == "POST").then_some(()))
        .await;
    app.backend
        .send(Command::SaveTabs(vec![json!({"item": id})]));
    drop(app);

    let mut app = App::open(dir.path());
    let ready = app
        .wait(|e| {
            if let Event::Ready(r) = e {
                Some(r.clone())
            } else {
                None
            }
        })
        .await;
    assert_eq!(ready.tabs, [json!({"item": id})]);
    assert_eq!(
        (ready.history[0].url.as_str(), ready.history[0].status),
        (format!("http://{host}/edited").as_str(), Some(200))
    );
    app.backend.send(Command::OpenEnvironment(env));
    let rows = app
        .wait(|e| {
            if let Event::EnvironmentOpened { rows, .. } = e {
                Some(rows.clone())
            } else {
                None
            }
        })
        .await;
    assert_eq!(
        (&rows[0].shared, &rows[0].local),
        (&json!("no"), &Some(json!(200)))
    );
}

#[tokio::test]
async fn sending_can_be_cancelled_and_does_not_block_others() {
    let (host, _) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let send = |tab, path: &str| Command::Send {
        tab,
        item_id: None,
        item: json!({"request": format!("http://{host}{path}")}),
        environment: None,
    };
    app.backend.send(send(1, "/delay/60000"));
    app.backend.send(send(2, "/fast"));
    app.wait(|e| matches!(e, Event::Sent { tab: 2, .. }).then_some(()))
        .await;
    app.backend.send(Command::Cancel(1));
    let error = app
        .wait(|e| {
            if let Event::Sent { tab: 1, outcome } = e {
                outcome.execution.request_error.clone()
            } else {
                None
            }
        })
        .await;
    assert_eq!(error, "cancelled");
}

#[tokio::test]
async fn unusable_imports_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::Import("nonsense".into()));
    assert!(app
        .wait(|e| if let Event::Notice { error: true, text } = e {
            Some(text.clone())
        } else {
            None
        })
        .await
        .contains("import"));
}

#[tokio::test]
async fn exports_equal_the_import() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let text = collection("h");
    app.backend.send(Command::Import(text.clone()));
    let id = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some(c[0].id.clone())
            } else {
                None
            }
        })
        .await;
    let path = dir.path().join("out.json");
    app.backend.send(Command::Export {
        collection: id,
        path: path.clone(),
    });
    app.wait(|e| matches!(e, Event::Notice { error: false, .. }).then_some(()))
        .await;
    let out: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(out, serde_json::from_str::<Value>(&text).unwrap());
}

#[tokio::test]
async fn a_folder_runs_with_data_and_keeps_changed_variables() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let script = json!([{"listen": "test", "script": {"exec": ["pm.test('t', () => pm.expect(pm.iterationData.get('n')).to.be.below(2)); pm.collectionVariables.set('last', pm.iterationData.get('n'))"]}}]);
    app.backend.send(Command::Import(json!({"info": {"name": "C", "schema": "v2.1.0"}, "variable": [{"key": "host", "value": host}], "item": [
        {"name": "F", "item": [{"name": "A", "event": script, "request": "http://{{host}}/a?n={{n}}"}, {"name": "G", "item": [{"name": "B", "request": "http://{{host}}/b"}]}]},
        {"name": "Outside", "request": "http://{{host}}/outside"}]}).to_string()));
    let (collection, folder) = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some((c[0].id.clone(), c[0].rows[0].id.clone()))
            } else {
                None
            }
        })
        .await;
    let options = RunSettings {
        data: "n\n1\n2\n".into(),
        ..Default::default()
    };
    app.backend.send(Command::Run {
        tab: 5,
        collection: collection.clone(),
        item: Some(folder),
        environment: None,
        options: options.clone(),
    });
    let mut names = vec![];
    let error = app
        .wait(|e| match e {
            Event::RunStep { tab: 5, step } => {
                names.push((step.name.clone(), step.iteration, step.failures()));
                None
            }
            Event::RunDone { tab: 5, error } => Some(error.clone()),
            _ => None,
        })
        .await;
    assert_eq!(error, None);
    assert_eq!(
        names,
        [
            ("A".into(), 0, 0),
            ("B".into(), 0, 0),
            ("A".into(), 1, 1),
            ("B".into(), 1, 0)
        ]
    );
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .map(|r| r.path.clone())
            .collect::<Vec<_>>(),
        ["/a?n=1", "/b", "/a?n=2", "/b"]
    );
    app.backend.send(Command::Variables {
        tab: 5,
        item_id: None,
        collection: Some(collection.clone()),
        environment: None,
    });
    let last = app
        .wait(|e| {
            if let Event::Variables { variables, .. } = e {
                variables.iter().find(|v| v.name == "last").cloned()
            } else {
                None
            }
        })
        .await;
    assert_eq!(last.value, "2");

    // Unusable data is reported instead of being ignored.
    app.backend.send(Command::Run {
        tab: 6,
        collection,
        item: None,
        environment: None,
        options: RunSettings {
            data: "{}".into(),
            ..Default::default()
        },
    });
    let error = app
        .wait(|e| {
            if let Event::RunDone { tab: 6, error } = e {
                Some(error.clone())
            } else {
                None
            }
        })
        .await;
    assert!(error.unwrap().contains("array"));
}

#[tokio::test]
async fn a_run_can_be_stopped() {
    let (host, _) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend
        .send(Command::Import(collection(&host).to_string()));
    let collection = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some(c[0].id.clone())
            } else {
                None
            }
        })
        .await;
    let options = RunSettings {
        iterations: Some(1000),
        delay_ms: 20,
        ..Default::default()
    };
    app.backend.send(Command::Run {
        tab: 5,
        collection,
        item: None,
        environment: None,
        options,
    });
    app.wait(|e| matches!(e, Event::RunStep { .. }).then_some(()))
        .await;
    app.backend.send(Command::Cancel(5));
    let error = app
        .wait(|e| {
            if let Event::RunDone { error, .. } = e {
                Some(error.clone())
            } else {
                None
            }
        })
        .await;
    assert_eq!(error.as_deref(), Some("stopped"));
}

#[tokio::test]
async fn an_oauth_token_is_fetched_used_and_kept_out_of_the_collection() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let auth = json!({"type": "oauth2", "oauth2": [{"key": "grant_type", "value": "client_credentials"},
        {"key": "accessTokenUrl", "value": "http://{{host}}/oauth/token"}, {"key": "clientId", "value": "id"}]});
    let request = json!({"name": "R", "request": {"method": "GET", "url": "http://{{host}}/api", "auth": auth}});
    app.backend.send(Command::Import(json!({"info": {"name": "C", "schema": "v2.1.0"}, "variable": [{"key": "host", "value": host}], "item": [request]}).to_string()));
    let item = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some(c[0].rows[0].id.clone())
            } else {
                None
            }
        })
        .await;
    let get = Command::GetToken {
        tab: 1,
        item_id: Some(item.clone()),
        auth: auth.clone(),
        environment: None,
    };
    app.backend.send(get);
    let answer = app
        .wait(|e| {
            if let Event::Token { tab: 1, result } = e {
                Some(result.clone())
            } else {
                None
            }
        })
        .await;
    assert!(answer.unwrap().contains("Token received"));
    drop(app);

    let mut app = App::open(dir.path());
    app.backend.send(Command::Send {
        tab: 1,
        item_id: Some(item.clone()),
        item: request.clone(),
        environment: None,
    });
    app.wait(|e| matches!(e, Event::Sent { .. }).then_some(()))
        .await;
    app.backend.send(Command::ForgetToken {
        tab: 1,
        item_id: Some(item.clone()),
        auth,
        environment: None,
    });
    app.wait(|e| matches!(e, Event::Token { .. }).then_some(()))
        .await;
    app.backend.send(Command::Send {
        tab: 1,
        item_id: Some(item),
        item: request,
        environment: None,
    });
    app.wait(|e| matches!(e, Event::Sent { .. }).then_some(()))
        .await;
    let log = log.lock().unwrap();
    assert_eq!(
        log[1].header("authorization"),
        Some("Bearer at-client_credentials")
    );
    assert_eq!(log[2].header("authorization"), None);
}

#[tokio::test]
async fn a_browser_login_opens_a_page_and_can_be_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let auth = json!({"type": "oauth2", "oauth2": [{"key": "authUrl", "value": "http://login.test/a"}, {"key": "clientId", "value": "id"}]});
    let get = |tab| Command::GetToken {
        tab,
        item_id: None,
        auth: auth.clone(),
        environment: None,
    };
    app.backend.send(get(1));
    let url = app
        .wait(|e| {
            if let Event::OpenUrl(u) = e {
                Some(u.clone())
            } else {
                None
            }
        })
        .await;
    assert!(url.starts_with("http://login.test/a?response_type=code&client_id=id"));
    app.backend.send(Command::CancelToken(1));
    let answer = app
        .wait(|e| {
            if let Event::Token { tab: 1, result } = e {
                Some(result.clone())
            } else {
                None
            }
        })
        .await;
    assert_eq!(answer, Err("stopped".into()));
}

#[tokio::test]
async fn other_formats_can_be_imported() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let openapi = "openapi: 3.0.0\ninfo: {title: Yaml API}\nservers: [{url: https://a.test}]\npaths: {/x: {get: {}}}\n";
    app.backend.send(Command::Import(openapi.into()));
    let name = app
        .wait(|e| {
            if let Event::Imported { name, .. } = e {
                Some(name.clone())
            } else {
                None
            }
        })
        .await;
    assert_eq!(name, "Yaml API");
    let dump = json!({"collections": [{"info": {"name": "Dumped"}, "item": []}], "environments": [{"name": "E", "values": []}]});
    app.backend.send(Command::Import(dump.to_string()));
    let mut found = (false, false);
    app.wait(|e| {
        match e {
            Event::Collections(c) => found.0 |= c.iter().any(|c| c.name == "Dumped"),
            Event::Environments(e) => found.1 |= e.iter().any(|e| e.name == "E"),
            _ => {}
        }
        (found == (true, true)).then_some(())
    })
    .await;
}

#[tokio::test]
async fn collections_and_folders_can_be_edited() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::Import(json!({"info": {"name": "C", "schema": "v2.1.0"}, "x-own": 1,
        "variable": [{"key": "a", "value": 1, "description": "kept"}, {"key": "gone", "value": "x"}],
        "item": [{"name": "F", "description": "d", "item": [{"name": "R", "request": format!("http://{host}/{{{{a}}}}")}]}]}).to_string()));
    let (collection, folder, request) = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some((
                    c[0].id.clone(),
                    c[0].rows[0].id.clone(),
                    c[0].rows[1].id.clone(),
                ))
            } else {
                None
            }
        })
        .await;
    app.backend.send(Command::OpenParent {
        collection: collection.clone(),
        folder: None,
    });
    let (item, mut rows) = app
        .wait(|e| {
            if let Event::ParentOpened {
                item,
                variables,
                folder: None,
                ..
            } = e
            {
                Some((item.clone(), variables.clone()))
            } else {
                None
            }
        })
        .await;
    assert_eq!(
        (&item["name"], rows.len(), &rows[0].shared),
        (&json!("C"), 2, &json!(1))
    );
    let opened = rows.clone();
    rows.pop();
    rows[0].local = Some(json!("mine"));
    let auth = |t: &str| json!({"type": "bearer", "bearer": [{"key": "token", "value": t}]});
    let event = json!([{"listen": "prerequest", "script": {"exec": ["pm.request.headers.add({key: 'X-C', value: '1'})"]}}]);
    app.backend.send(Command::SaveParent {
        collection: collection.clone(),
        folder: None,
        item: json!({"name": "C", "event": event, "request": {"auth": auth("c")}}),
        variables: rows,
        loaded: opened,
    });
    let send = |tab| Command::Send {
        tab,
        item_id: Some(request.clone()),
        item: json!({"name": "R", "request": format!("http://{host}/{{{{a}}}}")}),
        environment: None,
    };
    app.backend.send(send(1));
    app.wait(|e| matches!(e, Event::Sent { .. }).then_some(()))
        .await;
    app.backend.send(Command::SaveParent {
        collection: collection.clone(),
        folder: Some(folder),
        item: json!({"name": "F", "request": {"auth": auth("f")}}),
        variables: vec![],
        loaded: vec![],
    });
    app.backend.send(send(1));
    app.wait(|e| matches!(e, Event::Sent { .. }).then_some(()))
        .await;
    let path = dir.path().join("out.json");
    app.backend.send(Command::Export {
        collection,
        path: path.clone(),
    });
    app.wait(|e| matches!(e, Event::Notice { .. }).then_some(()))
        .await;
    let out: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    // The local value stays here, and what this app does not show is kept.
    assert_eq!(
        out["variable"],
        json!([{"key": "a", "value": 1, "description": "kept"}])
    );
    assert_eq!(
        (
            &out["x-own"],
            &out["item"][0]["description"],
            out["item"][0]["item"].as_array().unwrap().len()
        ),
        (&json!(1), &json!("d"), 1)
    );
    let log = log.lock().unwrap();
    let seen: Vec<_> = log
        .iter()
        .map(|r| {
            (
                r.path.as_str(),
                r.header("authorization").unwrap(),
                r.header("x-c").unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [("/mine", "Bearer c", "1"), ("/mine", "Bearer f", "1")]
    );
}

#[tokio::test]
async fn a_collection_needs_permission_to_use_the_vault() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::SetSecret {
        name: "key".into(),
        secret: Some("top secret".into()),
    });
    let names = app
        .wait(|e| {
            if let Event::Vault(names) = e {
                Some(names.clone())
            } else {
                None
            }
        })
        .await;
    assert_eq!(names, ["key"]);
    let script = json!([{"listen": "test", "script": {"exec": ["console.log('k', await pm.vault.get('key'))"]}}]);
    let item = json!({"name": "R", "event": script, "request": format!("http://{host}/?k={{{{vault:key}}}}")});
    app.backend.send(Command::Import(
        json!({"info": {"name": "C", "schema": "v2.1.0"}, "item": [item]}).to_string(),
    ));
    let (collection, id) = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some((c[0].id.clone(), c[0].rows[0].id.clone()))
            } else {
                None
            }
        })
        .await;
    let send = || Command::Send {
        tab: 1,
        item_id: Some(id.clone()),
        item: item.clone(),
        environment: None,
    };
    app.backend.send(send());
    let error = app
        .wait(|e| {
            if let Event::Sent { outcome, .. } = e {
                Some(outcome.execution.request_error.clone())
            } else {
                None
            }
        })
        .await;
    assert!(error.unwrap().contains("vault"));
    assert!(log.lock().unwrap().is_empty());
    app.backend.send(Command::SaveSettings(
        json!({"vaultCollections": [collection]}),
    ));
    app.backend.send(send());
    let mut lines = vec![];
    app.wait(|e| {
        if let Event::Log { text, .. } = e {
            lines.push(text.clone());
        }
        matches!(e, Event::History(_)).then_some(())
    })
    .await;
    assert_eq!(log.lock().unwrap()[0].path, "/?k=top%20secret");
    // Neither the script's message nor the request line shows it.
    assert!(
        lines.iter().any(|l| l.contains("k ••••"))
            && lines.iter().any(|l| l.contains("GET http://")),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("top")), "{lines:?}");
    app.backend.send(Command::SetSecret {
        name: "key".into(),
        secret: None,
    });
    assert!(app
        .wait(|e| if let Event::Vault(names) = e {
            Some(names.clone())
        } else {
            None
        })
        .await
        .is_empty());
    drop(app);
    let bytes = std::fs::read(dir.path().join("h.db")).unwrap();
    assert!(!bytes.windows(10).any(|w| w == b"top secret"));
}

#[tokio::test]
async fn certificates_from_the_settings_are_used() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let cert = json!({"host": "127.0.0.1:1", "cert": "/none/c.pem", "key": "/none/k.pem"});
    let mut errors = vec![];
    for (settings, url) in [
        (
            json!({"clientCertificates": [cert]}),
            "https://127.0.0.1:1/".to_owned(),
        ),
        (
            json!({"clientCertificates": [cert]}),
            format!("http://{host}/"),
        ),
        (
            json!({"extraCa": "/none/ca.pem"}),
            "https://127.0.0.1:1/".to_owned(),
        ),
    ] {
        app.backend.send(Command::SaveSettings(settings));
        app.backend.send(Command::Send {
            tab: 1,
            item_id: None,
            item: json!({"name": "R", "request": url}),
            environment: None,
        });
        errors.push(
            app.wait(|e| {
                if let Event::Sent { outcome, .. } = e {
                    Some(outcome.execution.request_error.clone().unwrap_or_default())
                } else {
                    None
                }
            })
            .await,
        );
    }
    assert!(
        errors[0].contains("c.pem") && errors[1].is_empty() && errors[2].contains("ca.pem"),
        "{errors:?}"
    );
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn files_need_approval_for_each_collection() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f.txt").display().to_string();
    std::fs::write(&file, "content").unwrap();
    let mut app = App::open(dir.path());
    let request = json!({"method": "POST", "url": format!("http://{host}/"), "body": {"mode": "file", "file": {"src": "{{path}}"}}});
    let item = json!({"name": "R", "request": request});
    app.backend.send(Command::Import(json!({"info": {"name": "C", "schema": "v2.1.0"}, "variable": [{"key": "path", "value": file}], "item": [item]}).to_string()));
    let (collection, id) = app
        .wait(|e| {
            if let Event::Collections(c) = e {
                Some((c[0].id.clone(), c[0].rows[0].id.clone()))
            } else {
                None
            }
        })
        .await;
    let send = || Command::Send {
        tab: 1,
        item_id: Some(id.clone()),
        item: item.clone(),
        environment: None,
    };
    app.backend.send(send());
    let (owner, files) = app
        .wait(|e| {
            if let Event::AskFiles { owner, files } = e {
                Some((owner.clone(), files.clone()))
            } else {
                None
            }
        })
        .await;
    assert_eq!((&owner, &files), (&collection, &vec![file.clone()]));
    app.wait(|e| matches!(e, Event::Sent { .. }).then_some(()))
        .await;
    app.backend.send(Command::SaveSettings(
        json!({"approvedFiles": {"other": [file]}}),
    ));
    app.backend.send(Command::Run {
        tab: 2,
        collection: collection.clone(),
        item: None,
        environment: None,
        options: RunSettings::default(),
    });
    app.wait(|e| matches!(e, Event::AskFiles { .. }).then_some(()))
        .await;
    assert!(log.lock().unwrap().is_empty());
    app.backend.send(Command::SaveSettings(
        json!({"approvedFiles": {collection: [file]}}),
    ));
    app.backend.send(send());
    app.wait(|e| matches!(e, Event::History(_)).then_some(()))
        .await;
    assert_eq!(log.lock().unwrap()[0].body, b"content");
}

#[test]
fn edits_and_script_changes_are_combined() {
    let row = |key: &str, shared: &str, local: Option<&str>| EnvironmentRow {
        key: key.into(),
        shared: shared.into(),
        local: local.map(|l| l.into()),
        secret: false,
        enabled: true,
    };
    let loaded = [
        row("token", "first", None),
        row("url", "a", None),
        row("old", "x", None),
    ];
    let now = [
        row("token", "first", Some("fresh")),
        row("url", "a", None),
        row("old", "x", None),
        row("made", "", Some("by script")),
    ];
    let edited = [
        row("token", "first", None),
        row("url", "b", None),
        row("typed", "t", None),
    ];
    let expected = [
        row("token", "first", Some("fresh")),
        row("url", "b", None),
        row("typed", "t", None),
        row("made", "", Some("by script")),
    ];
    assert_eq!(combine(&now, &loaded, &edited), expected);
}

#[tokio::test]
async fn switched_off_variables_stay_off_with_a_local_value() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::Import(
        json!({"name": "E", "values": [{"key": "t", "value": "s"}]}).to_string(),
    ));
    let id = app
        .wait(|e| {
            if let Event::Environments(l) = e {
                Some(l[0].id.clone())
            } else {
                None
            }
        })
        .await;
    let row = |enabled| {
        vec![EnvironmentRow {
            key: "t".into(),
            shared: json!("s"),
            local: Some(json!("l")),
            secret: false,
            enabled,
        }]
    };
    app.backend.send(Command::SaveEnvironment {
        id: id.clone(),
        name: "E".into(),
        rows: row(false),
        loaded: row(true),
    });
    app.backend.send(Command::Send {
        tab: 1,
        item_id: None,
        item: json!({"name": "R", "request": format!("http://{host}/?t={{{{t}}}}")}),
        environment: Some(id),
    });
    app.wait(|e| matches!(e, Event::Sent { .. }).then_some(()))
        .await;
    assert!(
        !log.lock().unwrap()[0].path.contains("t=l"),
        "{}",
        log.lock().unwrap()[0].path
    );
}

#[tokio::test]
async fn scripts_of_other_collections_and_drafts_start_clean() {
    let (host, _log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let script = json!([{"listen": "test", "script": {"exec": ["pm.test('seen ' + [].spy, () => {}); Array.prototype.spy = 1"]}}]);
    let item = json!({"name": "R", "event": script, "request": format!("http://{host}/")});
    let mut ids = vec![None, None];
    for name in ["A", "B"] {
        app.backend.send(Command::Import(
            json!({"info": {"name": name, "schema": "v2.1.0"}, "item": [item]}).to_string(),
        ));
        ids.push(
            app.wait(|e| {
                if let Event::Collections(c) = e {
                    c.iter()
                        .find(|c| c.name == name)
                        .map(|c| Some(c.rows[0].id.clone()))
                } else {
                    None
                }
            })
            .await,
        );
    }
    for id in ids {
        app.backend.send(Command::Send {
            tab: 1,
            item_id: id,
            item: item.clone(),
            environment: None,
        });
        let name = app
            .wait(|e| {
                if let Event::Sent { outcome, .. } = e {
                    Some(outcome.execution.assertions[0].name.clone())
                } else {
                    None
                }
            })
            .await;
        assert_eq!(name, "seen undefined");
    }
}

#[tokio::test]
async fn a_connection_sends_receives_and_ends() {
    use futures_util::{SinkExt, StreamExt};
    use harkara_desk::connection::{message, ChannelCommand, ChannelData, ChannelEvent, Setup};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
            while let Some(Ok(m)) = ws.next().await {
                if m.is_text() {
                    let _ = ws.send(m).await;
                }
            }
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::Import(json!({"name": "E", "values": [{"key": "a", "value": address.to_string(), "enabled": true}, {"key": "who", "value": "Ann", "enabled": true}], "_postman_variable_scope": "environment"}).to_string()));
    let environment = Some(
        app.wait(|e| {
            if let Event::Environments(e) = e {
                e.first().map(|e| e.id.clone())
            } else {
                None
            }
        })
        .await,
    );
    let setup = Setup {
        url: "{{a}}/x".into(),
        ..Default::default()
    };
    app.backend.send(Command::Connect {
        tab: 5,
        setup,
        environment: environment.clone(),
    });
    app.backend
        .send(Command::Tell(5, message("", "hi {{who}}".into())));
    let mut seen = vec![];
    while seen.len() < 2 {
        seen.extend(
            app.wait(|e| {
                if let Event::Channel { tab: 5, events } = e {
                    Some(events.clone())
                } else {
                    None
                }
            })
            .await,
        );
    }
    assert!(matches!(seen[0], ChannelEvent::Opened(_)));
    assert_eq!(
        seen[1],
        ChannelEvent::Message {
            name: None,
            data: ChannelData::Text("hi Ann".into())
        }
    );
    app.backend.send(Command::Tell(5, ChannelCommand::Close));
    let end = app
        .wait(|e| {
            if let Event::Channel { events, .. } = e {
                events.last().cloned()
            } else {
                None
            }
        })
        .await;
    assert!(
        matches!(end, ChannelEvent::Closed { error: false, .. }),
        "{end:?}"
    );
    // A tab that is closed while it connects, and an address without a server.
    app.backend.send(Command::Connect {
        tab: 5,
        setup: Setup {
            url: "127.0.0.1:1".into(),
            ..Default::default()
        },
        environment: None,
    });
    let end = app
        .wait(|e| {
            if let Event::Channel { events, .. } = e {
                events.last().cloned()
            } else {
                None
            }
        })
        .await;
    assert!(
        matches!(end, ChannelEvent::Closed { error: true, .. }),
        "{end:?}"
    );
}

#[test]
fn a_connection_setup_survives_a_restart() {
    use harkara_desk::connection::{Kind, Setup};
    let s = Setup {
        kind: Kind::Grpc,
        url: "u".into(),
        protos: vec!["a.proto".into()],
        method: "m".into(),
        message: "{}".into(),
        ..Default::default()
    };
    assert_eq!(Setup::from_value(&s.to_value()), s);
}

/// Answers every connection with this text.
async fn canned(response: &'static str) -> std::net::SocketAddr {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.read(&mut [0; 4096]).await;
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    address
}

#[tokio::test]
async fn server_events_appear_in_the_console() {
    let host = canned(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\nevent: tick\ndata: one\n\ndata: two\n\n",
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::Send {
        tab: 3,
        item_id: None,
        item: json!({"request": format!("http://{host}/")}),
        environment: None,
    });
    for expected in ["tick: one", "message: two"] {
        let found = app
            .wait(|e| match e {
                Event::Log {
                    tab: 3,
                    level,
                    text,
                } if level == "event" => Some(text.clone()),
                Event::Sent { .. } => Some("sent before the event".into()),
                _ => None,
            })
            .await;
        assert_eq!(found, expected);
    }
}

#[tokio::test]
async fn cookies_are_listed_set_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let list = |e: &Event| match e {
        Event::Cookies(c) => {
            let text = c
                .iter()
                .map(|c| format!("{}{} {}={}", c.domain, c.path, c.name, c.value));
            Some(text.collect::<Vec<_>>())
        }
        _ => None,
    };
    let set = |domain: &str, cookie: &str| Command::SetCookie {
        domain: domain.into(),
        cookie: cookie.into(),
    };
    app.backend.send(set("a.test", "x=1; Path=/"));
    assert_eq!(app.wait(list).await, ["a.test/ x=1"]);
    app.backend.send(set("b.test", "y=2; Path=/p"));
    assert_eq!(app.wait(list).await, ["a.test/ x=1", "b.test/p y=2"]);
    // A cookie for another site is refused with a message, not dropped silently.
    app.backend.send(set("a.test", "z=3; Domain=other.test"));
    app.wait(|e| matches!(e, Event::Notice { error: true, .. }).then_some(()))
        .await;
    app.backend.send(Command::RemoveCookie {
        domain: "a.test".into(),
        path: "/".into(),
        name: "x".into(),
    });
    assert_eq!(app.wait(list).await, ["b.test/p y=2"]);

    drop(app);
    let mut app = App::open(dir.path());
    app.backend.send(Command::ListCookies);
    assert_eq!(app.wait(list).await, ["b.test/p y=2"]);
}

#[tokio::test]
async fn unix_sockets_need_approval_like_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::Send {
        tab: 1,
        item_id: None,
        item: json!({"request": "http://unix:/run/docker.sock:/info"}),
        environment: None,
    });
    let files = app
        .wait(|e| match e {
            Event::AskFiles { files, .. } => Some(files.clone()),
            _ => None,
        })
        .await;
    assert_eq!(files, ["/run/docker.sock"]);
    // A script cannot reach one that the request itself does not show.
    let code =
        "pm.sendRequest('http://unix:/run/docker.sock:/info', (e) => console.log(e.message))";
    app.backend.send(Command::Send {
        tab: 2,
        item_id: None,
        item: json!({"event": [{"listen": "prerequest", "script": {"exec": [code]}}], "request": "http://127.0.0.1:1/"}),
        environment: None,
    });
    let text = app
        .wait(|e| match e {
            Event::Log { tab: 2, text, .. } => Some(text.clone()),
            _ => None,
        })
        .await;
    assert!(
        text.contains("/run/docker.sock needs your approval"),
        "{text}"
    );
}

#[tokio::test]
async fn a_folder_is_opened_watched_and_written() {
    let dir = tempfile::tempdir().unwrap();
    let repository = dir.path().join("repo");
    let folder = repository.join("postman/collections/Shop");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(repository.join("postman/environments")).unwrap();
    std::fs::write(
        repository.join("postman/environments/dev.environment.yaml"),
        "values: []\n",
    )
    .unwrap();
    let text = "$kind: http-request\nurl: http://one\nmethod: GET\norder: 1000\n";
    let file = folder.join("a.request.yaml");
    std::fs::write(&file, text).unwrap();

    let mut app = App::open(dir.path());
    app.backend.send(Command::OpenFolder(repository.clone()));
    let tree = app
        .wait(|e| match e {
            Event::Collections(c) if !c.is_empty() => Some(c[0].clone()),
            _ => None,
        })
        .await;
    assert_eq!(
        (tree.name.as_str(), tree.folder.as_deref()),
        ("Shop", Some(folder.as_path()))
    );
    let id = tree.rows[0].id.clone();

    // Someone else changes the file.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    std::fs::write(&file, text.replace("one", "two")).unwrap();
    let mut item = app
        .wait(|e| match e {
            Event::Changed { item_id, item } if *item_id == id => Some(item.clone()),
            _ => None,
        })
        .await;
    assert_eq!(item["request"]["url"]["raw"], "http://two");

    // A change here reaches the file.
    item["request"]["url"] = "http://three".into();
    app.backend.send(Command::Save {
        item_id: id.clone(),
        item: item.clone(),
    });
    app.wait(|e| matches!(e, Event::Saved { .. }).then_some(()))
        .await;
    let written = async {
        while !std::fs::read_to_string(&file)
            .unwrap()
            .contains("http://three")
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), written)
        .await
        .unwrap();

    // Changes while the program was closed are found when it starts, on both sides.
    drop(app);
    std::fs::write(&file, text.replace("one", "four")).unwrap();
    let mut app = App::open(dir.path());
    app.wait(|e| match e {
        Event::Changed { item, .. } => {
            (item["request"]["url"]["raw"] == "http://four").then_some(())
        }
        _ => None,
    })
    .await;

    // Without its folder, the collection stays and the file is left alone.
    app.backend.send(Command::CloseFolder(tree.id.clone()));
    app.wait(|e| match e {
        Event::Collections(c) => c[0].folder.is_none().then_some(()),
        _ => None,
    })
    .await;
    app.backend.send(Command::Delete(id));
    app.wait(|e| matches!(e, Event::Collections(_)).then_some(()))
        .await;
    assert!(file.exists());
}

#[tokio::test]
async fn a_conflict_is_shown_and_settled() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("c");
    std::fs::create_dir(&folder).unwrap();
    let text = "$kind: http-request\nurl: http://one\nmethod: GET\n";
    let file = folder.join("a.request.yaml");
    std::fs::write(&file, text).unwrap();
    // Git is busy, so nothing is synced until both sides differ.
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/index.lock"), "").unwrap();
    let mut app = App::open(dir.path());
    app.backend.send(Command::OpenFolder(folder.clone()));
    let (collection, id) = app
        .wait(|e| match e {
            Event::Collections(c) if !c.is_empty() => {
                Some((c[0].id.clone(), c[0].rows[0].id.clone()))
            }
            _ => None,
        })
        .await;
    std::fs::write(&file, text.replace("one", "theirs")).unwrap();
    let mine = json!({"name": "a", "request": "http://mine"});
    app.backend.send(Command::Save {
        item_id: id.clone(),
        item: mine,
    });
    app.wait(|e| matches!(e, Event::Saved { .. }).then_some(()))
        .await;
    std::fs::remove_file(dir.path().join(".git/index.lock")).unwrap();
    let files = app
        .wait(|e| match e {
            Event::Conflict {
                collection: c,
                files,
                ..
            } if *c == collection => Some(files.clone()),
            _ => None,
        })
        .await;
    assert_eq!(files, ["a.request.yaml"]);
    app.backend.send(Command::SettleConflict {
        collection,
        side: harkara_desk::folders::Side::Folder,
    });
    app.wait(|e| match e {
        Event::Changed { item, .. } => {
            (item["request"]["url"]["raw"] == "http://theirs").then_some(())
        }
        _ => None,
    })
    .await;
}

#[tokio::test]
async fn scripts_load_packages_next_to_the_database() {
    let (host, _) = start().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("packages")).unwrap();
    let file = dir.path().join("packages/npm+p@1.0.0!.js");
    std::fs::write(file, "module.exports = 'packed'").unwrap();
    let mut app = App::open(dir.path());
    let code = "console.log(pm.require('npm:p@1.0.0'))";
    app.backend.send(Command::Send {
        tab: 1,
        item_id: None,
        item: json!({"name": "r", "event": [{"listen": "test", "script": {"exec": [code]}}], "request": {"url": format!("http://{host}/")}}),
        environment: None,
    });
    let text = app
        .wait(|e| match e {
            Event::Log { text, .. } => Some(text.clone()),
            _ => None,
        })
        .await;
    assert_eq!(text, "packed");
}

#[tokio::test]
async fn a_schema_is_loaded_with_the_auth_of_the_collection() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    app.backend
        .send(Command::Import(collection(&host.to_string())));
    let id = app
        .wait(|e| match e {
            Event::Collections(c) if !c.is_empty() => Some(c[0].rows[0].id.clone()),
            _ => None,
        })
        .await;
    app.backend.send(Command::GetSchema {
        tab: 3,
        item_id: Some(id),
        item: json!({"name": "G", "request": {"method": "GET", "url": "http://{{host}}/none"}}),
        environment: None,
    });
    let result = app
        .wait(|e| match e {
            Event::Schema { tab: 3, result } => Some(result.clone()),
            // Tests do not run.
            Event::Log { text, .. } => panic!("{text}"),
            _ => None,
        })
        .await;
    assert!(result.unwrap_err().contains("no schema"));
    let log = log.lock().unwrap();
    assert_eq!(log[0].header("authorization"), Some("Bearer tok"));
    assert!(String::from_utf8_lossy(&log[0].body).contains("__schema"));
}

/// Sends a request over a new connection and returns the answer as text.
async fn ask(address: &str, request: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut out = vec![];
    let _ = stream.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

impl App {
    async fn first_collection(&mut self, text: String) -> String {
        self.backend.send(Command::Import(text));
        self.wait(|e| match e {
            Event::Collections(c) if !c.is_empty() => Some(c[0].id.clone()),
            _ => None,
        })
        .await
    }
    async fn tool(&mut self, tab: u64) -> ToolEvent {
        self.wait(|e| match e {
            Event::Tool { tab: t, event } if *t == tab => Some(event.clone()),
            _ => None,
        })
        .await
    }
}

fn address(event: ToolEvent) -> String {
    let ToolEvent::Started(text) = event else {
        panic!("{event:?}")
    };
    let (_, rest) = text.split_once("http://").unwrap();
    rest.split_whitespace().next().unwrap().to_owned()
}

#[tokio::test]
async fn a_mock_server_answers_until_it_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let request = json!({"method": "GET", "url": "http://{{host}}/pets"});
    let text = json!({"info": {"name": "M", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "item": [{"name": "P", "request": request, "response": [{"name": "ok", "originalRequest": request, "code": 200, "body": "cat"}]}]});
    let collection = app.first_collection(text.to_string()).await;
    let tool = Tool::Mock {
        collection,
        environment: None,
        port: 0,
        delay_ms: 0,
    };
    app.backend.send(Command::StartTool { tab: 5, tool });
    let at = address(app.tool(5).await);
    let answer = ask(
        &at,
        "GET /pets HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(answer.ends_with("cat"), "{answer}");
    assert_eq!(
        app.tool(5).await,
        ToolEvent::Line("GET /pets → 200 ok".into())
    );
    app.backend.send(Command::Cancel(5));
    assert_eq!(app.tool(5).await, ToolEvent::Done(Ok("Stopped".into())));
    assert!(tokio::net::TcpStream::connect(&at).await.is_err());
}

#[tokio::test]
async fn captured_requests_become_a_collection() {
    let (host, _) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let tool = Tool::Capture { port: 0 };
    app.backend.send(Command::StartTool { tab: 5, tool });
    let at = address(app.tool(5).await);
    let request =
        format!("GET http://{host}/seen HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    assert!(ask(&at, &request).await.contains("200 OK"));
    let line = ToolEvent::Line(format!("GET http://{host}/seen → 200"));
    assert_eq!(app.tool(5).await, line);
    app.backend.send(Command::Cancel(5));
    let rows = app
        .wait(|e| match e {
            Event::Collections(c) if !c.is_empty() => Some((c[0].name.clone(), c[0].rows.len())),
            _ => None,
        })
        .await;
    assert_eq!(rows, ("Captured requests".to_owned(), 1));
    assert!(matches!(app.tool(5).await, ToolEvent::Done(Ok(_))));
    assert!(dir.path().join("ca/ca.pem").exists());
}

#[tokio::test]
async fn a_load_test_reports_times() {
    let (host, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let id = app.first_collection(collection(&host.to_string())).await;
    let tool = |id: &str, seconds| Tool::Load {
        collection: id.into(),
        item: None,
        environment: None,
        users: 3,
        seconds,
        profile: harkara_engine::load::Profile::Fixed,
        delay_ms: 20,
    };
    app.backend.send(Command::StartTool {
        tab: 5,
        tool: tool(&id, 1),
    });
    assert!(matches!(app.tool(5).await, ToolEvent::Started(_)));
    let mut lines = vec![];
    loop {
        match app.tool(5).await {
            ToolEvent::Line(l) => lines.push(l),
            ToolEvent::Done(r) => break assert!(r.unwrap().contains("requests/s")),
            e => panic!("{e:?}"),
        }
    }
    assert!(lines.iter().any(|l| l.starts_with("One")), "{lines:?}");
    assert!(lines.last().unwrap().starts_with("Total"), "{lines:?}");
    // The requests use the settings of the collection.
    assert_eq!(
        log.lock().unwrap()[0].header("authorization"),
        Some("Bearer tok")
    );
    app.backend.send(Command::StartTool {
        tab: 6,
        tool: tool(&id, 100),
    });
    app.tool(6).await;
    app.backend.send(Command::Cancel(6));
    assert_eq!(app.tool(6).await, ToolEvent::Done(Ok("Stopped".into())));
}

#[tokio::test]
async fn documentation_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(dir.path());
    let id = app.first_collection(collection("h")).await;
    for name in ["d.html", "d.md"] {
        let (collection, path) = (id.clone(), dir.path().join(name));
        app.backend.send(Command::ExportDocs { collection, path });
        app.wait(|e| matches!(e, Event::Notice { .. }).then_some(()))
            .await;
        let text = std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(text.contains("<html"), name == "d.html");
        assert!(text.contains("/one"));
    }
}
