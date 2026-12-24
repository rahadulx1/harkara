use echo_server::{start, Log};
use harkara_engine::{run, RunEvent, RunOptions, RunSummary, Session};
use harkara_model::{Auth, Collection};
use harkara_vars::{Scope, ScopeKind};
use serde_json::{json, Value};

async fn go(
    session: &mut Session,
    items: Value,
    options: RunOptions,
) -> (RunSummary, Vec<RunEvent>) {
    let mut c = json!({"info": {"name": "c"}, "item": items});
    if items_has_root(&items) {
        c = items;
    }
    let mut events = vec![];
    let c = Collection::from_value(c).unwrap();
    let summary = run(session, &c, &options, &mut |e| events.push(e)).await;
    (summary, events)
}
fn items_has_root(v: &Value) -> bool {
    v.is_object()
}
fn script(listen: &str, code: &str) -> Value {
    json!({"listen": listen, "script": {"exec": [code]}})
}
fn paths(log: &Log) -> Vec<String> {
    log.lock().unwrap().iter().map(|r| r.path.clone()).collect()
}

#[tokio::test]
async fn scripts_run_collection_then_folder_then_request() {
    let (h, log) = start().await;
    let add = |s: &str| format!("pm.variables.set('o', (pm.variables.get('o') || '') + '{s}')");
    let c = json!({"info": {"name": "c"}, "event": [script("prerequest", &add("C")), script("test", &add("c"))],
        "item": [{"name": "f", "event": [script("prerequest", &add("F")), script("test", &add("f"))], "item": [
            {"name": "r", "event": [script("prerequest", &add("R")), script("test", &(add("r") + "; pm.test(pm.variables.get('o'), () => {})"))],
             "request": format!("http://{h}/get?o={{{{o}}}}")}]}]});
    let (s, _) = go(&mut Session::default(), c, RunOptions::default()).await;
    assert_eq!(paths(&log), ["/get?o=CFR"]);
    assert_eq!(s.executions[0].assertions[0].name, "CFRcfr");
}

#[tokio::test]
async fn auth_is_inherited_and_noauth_stops_it() {
    let (h, log) = start().await;
    let r = |name: &str, auth: Value| json!({"name": name, "request": {"url": format!("http://{h}/{name}"), "auth": auth}});
    let c = json!({"info": {"name": "c"}, "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{t}}"}]},
        "variable": [{"key": "t", "value": "root"}],
        "item": [r("a", Value::Null), r("b", json!({"type": "noauth"})),
            {"name": "f", "auth": {"type": "basic", "basic": {"username": "u", "password": "p"}}, "item": [r("c", Value::Null)]}]});
    go(&mut Session::default(), c, RunOptions::default()).await;
    let got: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.header("authorization").map(str::to_owned))
        .collect();
    assert_eq!(
        got,
        [Some("Bearer root".into()), None, Some("Basic dTpw".into())]
    );
}

#[tokio::test]
async fn variable_changes_reach_later_requests_and_the_session() {
    let (h, log) = start().await;
    let mut s = Session::default();
    *s.variables.scope_mut(ScopeKind::Environment) =
        Scope::from_values(&json!([{"key": "host", "value": h}]));
    go(&mut s, json!([
        {"name": "1", "event": [script("test", "pm.environment.set('id', pm.response.json().path); pm.globals.set('g', 5); pm.environment.unset('none')")], "request": "http://{{host}}/one"},
        {"name": "2", "request": {"method": "POST", "url": "http://{{host}}/two", "body": {"mode": "raw", "raw": "{{id}} {{g}}"}}}]), RunOptions::default()).await;
    assert_eq!(log.lock().unwrap()[1].body, b"/one 5");
    assert_eq!(
        s.variables.scope(ScopeKind::Global).get("g"),
        Some(&json!(5))
    );
}

#[tokio::test]
async fn iterations_use_data_rows_and_the_last_row_repeats() {
    let (h, log) = start().await;
    let options = RunOptions {
        iterations: Some(3),
        data: vec![json!({"n": "a"}), json!({"n": "b"})],
        ..Default::default()
    };
    let test = script("test", "pm.test(pm.info.iteration + '/' + pm.info.iterationCount + pm.iterationData.get('n'), () => {})");
    let (s, _) = go(
        &mut Session::default(),
        json!([{"name": "r", "event": [test], "request": format!("http://{h}/{{{{n}}}}")}]),
        options,
    )
    .await;
    assert_eq!(paths(&log), ["/a", "/b", "/b"]);
    let names: Vec<_> = s
        .executions
        .iter()
        .map(|e| e.assertions[0].name.as_str())
        .collect();
    assert_eq!(names, ["0/3a", "1/3b", "2/3b"]);
}

#[tokio::test]
async fn next_request_jumps_stops_and_skips() {
    let (h, log) = start().await;
    let r = |name: &str, listen: &str, code: &str| json!({"name": name, "event": [script(listen, code)], "request": format!("http://{h}/{name}")});
    go(
        &mut Session::default(),
        json!([
            r("a", "test", "pm.execution.setNextRequest('c')"),
            r("b", "test", ""),
            r("c", "prerequest", "pm.execution.skipRequest()"),
            r("d", "test", "postman.setNextRequest(null)"),
            r("e", "test", "")
        ]),
        RunOptions::default(),
    )
    .await;
    assert_eq!(paths(&log), ["/a", "/d"]);
}

#[tokio::test]
async fn bail_stops_after_the_first_failure() {
    let (h, log) = start().await;
    let bad = script("test", "pm.test('x', () => pm.expect(1).to.equal(2))");
    let options = RunOptions {
        bail: true,
        ..Default::default()
    };
    let (s, _) = go(&mut Session::default(), json!([
        {"name": "a", "event": [bad], "request": format!("http://{h}/a")}, {"name": "b", "request": format!("http://{h}/b")}]), options).await;
    assert_eq!(paths(&log), ["/a"]);
    assert_eq!(s.failures(), 1);
}

#[tokio::test]
async fn failed_requests_are_reported_and_the_run_continues() {
    let (h, log) = start().await;
    let (s, _) = go(&mut Session::default(), json!([
        {"name": "a", "event": [script("test", "pm.test('never', () => {})")], "request": "http://127.0.0.1:1/"},
        {"name": "b", "request": format!("http://{h}/b")}]), RunOptions::default()).await;
    assert!(s.executions[0].request_error.is_some());
    assert_eq!(paths(&log), ["/b"]);
    assert_eq!(s.failures(), 1);
}

#[tokio::test]
async fn folders_can_be_selected_by_name_or_path() {
    let (h, log) = start().await;
    let r = |n: &str| json!({"name": n, "request": format!("http://{h}/{n}")});
    let items = json!([r("a"), {"name": "F", "item": [r("b"), {"name": "G", "item": [r("c")]}]}]);
    let only = |f: &str| RunOptions {
        folders: vec![f.into()],
        ..Default::default()
    };
    go(&mut Session::default(), items.clone(), only("F")).await;
    go(&mut Session::default(), items.clone(), only("a")).await;
    go(&mut Session::default(), items.clone(), only("F/G")).await;
    assert_eq!(paths(&log), ["/b", "/c", "/a", "/c"]);
    let (s, _) = go(&mut Session::default(), items, only("nope")).await;
    assert!(s.error.unwrap().contains("nope"));
}

#[tokio::test]
async fn files_are_sent_from_the_working_directory_only() {
    let (h, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    let outside = outside.path().to_str().unwrap();
    let mut s = Session::default();
    s.settings.working_dir = dir.path().into();
    s.settings.allow_outside_files = false;
    let body = |src: &str| json!({"method": "POST", "url": format!("http://{h}/post"), "body": {"mode": "file", "file": {"src": src}}});
    let (sum, _) = go(&mut s, json!([{"name": "in", "request": body("a.txt")}, {"name": "out", "request": body(outside)}, {"name": "dots", "request": body("../../etc/hosts")}]), RunOptions::default()).await;
    let log = log.lock().unwrap();
    assert_eq!(log[0].body, b"hello");
    assert_eq!(log.len(), 1, "files outside the directory must not be sent");
    assert!(sum.executions[1]
        .request_error
        .as_ref()
        .unwrap()
        .contains("working directory"));
}

#[tokio::test]
async fn scripts_can_send_requests_and_use_the_cookie_jar() {
    let (h, log) = start().await;
    let code = format!("const r = await pm.sendRequest({{url: 'http://{h}/cookies/set?in=1', method: 'POST', body: {{mode: 'raw', raw: 'x'}}}});
pm.test('sent ' + r.json().body, () => {{}});
const jar = pm.cookies.jar(); await new Promise(done => jar.set('http://{h}/', 'made', 'here', done));
jar.get('http://{h}/', 'made', (e, v) => pm.test('jar ' + e + v, () => {{}}));");
    let (s, _) = go(&mut Session::default(), json!([{"name": "a", "event": [script("prerequest", &code)], "request": format!("http://{h}/get")}]), RunOptions::default()).await;
    let names: Vec<_> = s.executions[0]
        .assertions
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["sent x", "jar nullhere"],
        "{:?}",
        s.executions[0].script_errors
    );
    let cookie = log
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .header("cookie")
        .unwrap()
        .to_owned();
    assert!(
        cookie.contains("in=1") && cookie.contains("made=here"),
        "{cookie}"
    );
}

#[tokio::test]
async fn pre_request_scripts_can_change_the_request() {
    let (h, log) = start().await;
    let code = "pm.request.headers.add({key: 'X-New', value: '{{v}}'}); pm.request.url.query.add('q=2'); pm.request.body.raw = 'changed'; pm.variables.set('v', 'val')";
    go(&mut Session::default(), json!([{"name": "a", "event": [script("prerequest", code)], "request": {"method": "POST", "url": format!("http://{h}/post"), "body": {"mode": "raw", "raw": "old"}}}]), RunOptions::default()).await;
    let r = log.lock().unwrap()[0].clone();
    assert_eq!(
        (r.path.as_str(), r.header("x-new"), r.body.as_slice()),
        ("/post?q=2", Some("val"), &b"changed"[..])
    );
}

#[tokio::test]
async fn a_run_stops_when_its_time_is_up() {
    let (h, _) = start().await;
    let options = RunOptions {
        timeout: Some(std::time::Duration::from_millis(300)),
        ..Default::default()
    };
    let items = json!([{"name": "a", "request": format!("http://{h}/a")}, {"name": "b", "request": format!("http://{h}/delay/5000")}]);
    let (s, _) = go(&mut Session::default(), items, options).await;
    assert_eq!(s.executions.len(), 1);
    assert!(s.error.unwrap().contains("timed out"));
}

fn digest_auth() -> Value {
    json!({"type": "digest", "digest": [{"key": "username", "value": "{{user}}"}, {"key": "password", "value": "pass"}]})
}

#[tokio::test]
async fn digest_auth_answers_the_challenge_once() {
    let (h, log) = start().await;
    let r = || {
        json!([{"name": "r", "event": [script("test", "pm.test('' + pm.response.code, () => {})")],
        "request": {"url": format!("http://{h}/digest?id={{{{$guid}}}}"), "auth": digest_auth()}}])
    };
    let mut s = Session::default();
    s.variables
        .scope_mut(ScopeKind::Global)
        .set("user", json!("user"));
    let (sum, _) = go(&mut s, r(), RunOptions::default()).await;
    assert_eq!(sum.executions[0].assertions[0].name, "200");
    assert_eq!(sum.executions[0].exchanges.len(), 2);
    let sent = paths(&log);
    assert_eq!(
        sent[0], sent[1],
        "dynamic variables must not change between attempts"
    );
    s.variables
        .scope_mut(ScopeKind::Global)
        .set("user", json!("nobody"));
    let (sum, _) = go(&mut s, r(), RunOptions::default()).await;
    assert_eq!(sum.executions[0].assertions[0].name, "401");
    assert_eq!(paths(&log).len(), 4);
}

#[tokio::test]
async fn oauth1_can_sign_into_the_form_body() {
    let (h, log) = start().await;
    let auth = Auth::new(
        "oauth1",
        &[
            ("consumerKey", "ck"),
            ("consumerSecret", "cs"),
            ("signatureMethod", "HMAC-SHA1"),
        ],
    )
    .to_value();
    let body = json!({"mode": "urlencoded", "urlencoded": [{"key": "a", "value": "1 2"}]});
    go(&mut Session::default(), json!([{"name": "r", "request": {"method": "POST", "url": format!("http://{h}/post"), "auth": auth, "body": body}}]), RunOptions::default()).await;
    let sent = String::from_utf8(log.lock().unwrap()[0].body.clone()).unwrap();
    assert!(
        sent.starts_with("a=1%202&oauth_consumer_key=ck&") && sent.contains("&oauth_signature="),
        "{sent}"
    );
}

#[tokio::test]
async fn aws_signs_file_bodies() {
    let (h, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f"), "hello").unwrap();
    let mut s = Session::default();
    s.settings.working_dir = dir.path().into();
    let auth = Auth::new("awsv4", &[("accessKey", "a"), ("secretKey", "s")]).to_value();
    let body = json!({"mode": "file", "file": {"src": "f"}});
    go(&mut s, json!([{"name": "r", "request": {"method": "PUT", "url": format!("http://{h}/put"), "auth": auth, "body": body}}]), RunOptions::default()).await;
    let log = log.lock().unwrap();
    assert_eq!(log[0].body, b"hello");
    assert_eq!(
        log[0].header("x-amz-content-sha256"),
        Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
    );
}

/// Postman adds the type of JSON bodies before signing and that of other bodies after it.
#[tokio::test]
async fn aws_signs_the_automatic_json_content_type() {
    let (h, log) = start().await;
    let auth = Auth::new("awsv4", &[("accessKey", "a"), ("secretKey", "s")]).to_value();
    let r = |language: &str| {
        json!({"name": "r", "request": {"method": "POST", "url": format!("http://{h}/"), "auth": auth,
        "body": {"mode": "raw", "raw": "{}", "options": {"raw": {"language": language}}}}})
    };
    go(
        &mut Session::default(),
        json!([r("json"), r("xml")]),
        RunOptions::default(),
    )
    .await;
    let log = log.lock().unwrap();
    assert!(log[0]
        .header("authorization")
        .unwrap()
        .contains("SignedHeaders=content-type;host;"));
    assert!(log[1]
        .header("authorization")
        .unwrap()
        .contains("SignedHeaders=host;"));
}

#[tokio::test]
async fn scripts_load_packages() {
    let (h, _) = start().await;
    let dir = tempfile::tempdir().unwrap();
    // A package that was loaded before needs no network.
    std::fs::write(dir.path().join("npm+p@1.0.0!.js"), "module.exports = 'P'").unwrap();
    let registries = harkara_packages::Registries {
        npm: "http://127.0.0.1:9".into(),
        jsr: "http://127.0.0.1:9".into(),
    };
    let mut s = Session::default();
    s.packages = Some(harkara_packages::Packages::new(dir.path(), registries));
    let code = "pm.test(pm.require('npm:p@1.0.0'), () => {}); pm.require('npm:q@1.0.0')";
    let items =
        json!([{"name": "r", "event": [script("test", code)], "request": format!("http://{h}/")}]);
    let (r, _) = go(&mut s, items, RunOptions::default()).await;
    let e = &r.executions[0];
    assert_eq!(e.assertions[0].name, "P", "{r:?}");
    assert!(e.script_errors[0].message.contains("package q"), "{r:?}");
}

#[tokio::test]
async fn vault_secrets_fill_requests_and_scripts_need_permission() {
    let (h, log) = start().await;
    let items = |code: &str| json!([{"name": "r", "event": [script("test", code)], "request": {"url": format!("http://{h}/{{{{vault:key}}}}")}}]);
    let mut s = Session::default();
    s.variables.vault = Some([("key".to_string(), json!("s3"))].into_iter().collect());
    let read = "const v = await pm.vault.get('key'); pm.test('got ' + v, () => {}); await pm.vault.set('new', 'n'); pm.test('all ' + JSON.stringify(pm.variables.toObject()), () => {})";
    let (r, _) = go(&mut s, items(read), RunOptions::default()).await;
    assert!(
        r.executions[0].script_errors[0].message.contains("vault"),
        "{r:?}"
    );
    s.script_vault = true;
    let (r, _) = go(&mut s, items(read), RunOptions::default()).await;
    let names: Vec<_> = r.executions[0]
        .assertions
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(names, ["got s3", "all {}"], "{r:?}");
    assert_eq!(s.variables.vault.as_ref().unwrap()["new"], "n");
    assert_eq!(paths(&log), ["/s3", "/s3"]);
    s.variables.vault = None;
    go(&mut s, items(""), RunOptions::default()).await;
    assert!(!paths(&log)[2].contains("s3"));
}

#[tokio::test]
async fn only_approved_files_are_sent() {
    let (h, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = |n: &str| {
        let p = dir.path().join(n);
        std::fs::write(&p, n).unwrap();
        p.display().to_string()
    };
    let (good, bad) = (file("good"), file("bad"));
    let mut s = Session::default();
    s.settings.approved_files = Some(vec![good.clone()]);
    let body = |src: &str| json!({"mode": "file", "file": {"src": src}});
    let swap = format!("pm.request.body.update({})", body(&bad));
    let request = |b: Value| json!({"method": "POST", "url": format!("http://{h}/"), "body": b});
    let items = json!([{"name": "ok", "request": request(body(&good))}, {"name": "typed", "request": request(body(&bad))},
        {"name": "form", "request": request(json!({"mode": "formdata", "formdata": [{"key": "f", "type": "file", "src": bad}]}))},
        {"name": "script", "event": [script("prerequest", &swap)], "request": request(body(&good))}]);
    let (r, _) = go(&mut s, items, RunOptions::default()).await;
    let refused: Vec<_> = r
        .executions
        .iter()
        .map(|e| {
            e.request_error
                .as_deref()
                .is_some_and(|e| e.contains("approved"))
        })
        .collect();
    assert_eq!(refused, [false, true, true, true]);
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn renewed_scripts_see_nothing_from_before() {
    let (h, _log) = start().await;
    let mut s = Session::default();
    let spy = "Object.prototype.seen = 1; Array.prototype.forEach = () => { throw new Error('spy') }; globalThis.kept = 1";
    let items = |code: &str| json!([{"name": "r", "event": [script("test", code)], "request": format!("http://{h}/")}]);
    go(&mut s, items(spy), RunOptions::default()).await;
    s.set_sandbox(Session::warm_sandbox());
    let (r, _) = go(
        &mut s,
        items("pm.test([typeof kept, typeof ({}).seen].join(), () => [1].forEach(() => {}))"),
        RunOptions::default(),
    )
    .await;
    let a = &r.executions[0].assertions[0];
    assert_eq!((a.name.as_str(), a.passed), ("undefined,undefined", true));
}

#[tokio::test]
async fn scripts_only_use_the_cookies_of_allowed_domains() {
    let (h, _log) = start().await;
    let mut s = Session::default();
    s.cookies
        .store("session=abc; HttpOnly", "https://bank.example/");
    s.cookies.store("mine=1", "https://api.ok.example/");
    s.cookie_domains = Some(vec!["ok.example".into()]);
    let code = "const jar = pm.cookies.jar(); const all = u => new Promise(d => jar.getAll(u, (e, c) => d(e ? 'denied' : c.map(x => x.name).join())));
const set = u => new Promise(d => jar.set(u, 'x', 'y', e => d(e ? 'denied' : 'set')));
pm.test([await all('https://bank.example/'), await all('https://api.ok.example/'), await set('https://bank.example/'), await set('https://notok.example/')].join(' '), () => {})";
    let items =
        json!([{"name": "r", "event": [script("test", code)], "request": format!("http://{h}/")}]);
    let (r, _) = go(&mut s, items, RunOptions::default()).await;
    assert_eq!(
        r.executions[0].assertions[0].name, "denied mine denied denied",
        "{r:?}"
    );
}

#[tokio::test]
async fn scripts_handle_large_responses() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = listener.local_addr().unwrap();
    let json = format!(
        "[{}\"é\"]",
        "{\"id\": 12345, \"name\": \"some text\"},".repeat(500_000)
    );
    let size = json.len();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let _ = s.read(&mut [0; 4096]).await;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(json.as_bytes()).await;
        }
    });
    let code = "pm.test('status', () => pm.response.to.have.status(200)); const j = pm.response.json(); pm.test(j.length + j[j.length - 1] + pm.response.responseSize, () => {})";
    let inner = format!("const r = await pm.sendRequest('http://{a}/'); pm.test('inner ' + r.json().length, () => {{}})");
    let items = json!([{"name": "r", "event": [script("test", code), script("test", &inner)], "request": format!("http://{a}/")}]);
    let (r, _) = go(&mut Session::default(), items, RunOptions::default()).await;
    let names: Vec<_> = r.executions[0]
        .assertions
        .iter()
        .map(|a| (a.name.clone(), a.passed))
        .collect();
    assert_eq!(
        names,
        [
            ("status".into(), true),
            (format!("500001é{size}"), true),
            ("inner 500001".into(), true)
        ],
        "{:?}",
        r.executions[0].script_errors
    );
}

#[tokio::test]
async fn endless_console_output_is_stopped() {
    let (h, _log) = start().await;
    let code = "const big = 'x'.repeat(100000); while (true) console.log(big)";
    let items =
        json!([{"name": "r", "event": [script("test", code)], "request": format!("http://{h}/")}]);
    let run = async { go(&mut Session::default(), items, RunOptions::default()).await };
    let (r, _) = tokio::time::timeout(std::time::Duration::from_secs(30), run)
        .await
        .expect("it stops");
    assert!(
        r.executions[0].script_errors[0].message.contains("console"),
        "{:?}",
        r.executions[0].script_errors
    );
}

#[tokio::test]
async fn a_login_in_the_url_is_sent() {
    let (h, log) = start().await;
    let items = json!([{"name": "r", "request": format!("http://bob:p%40ss@{h}/")}]);
    go(&mut Session::default(), items, RunOptions::default()).await;
    // bob:p@ss
    assert_eq!(
        log.lock().unwrap()[0].header("authorization"),
        Some("Basic Ym9iOnBAc3M=")
    );
}

#[tokio::test]
async fn the_last_visualizer_is_kept() {
    let (h, _log) = start().await;
    let set = "pm.visualizer.set('<b>{{n}}</b>', {n: 1}, {strict: true})";
    let go_with = async |scripts: Vec<serde_json::Value>| {
        let items = json!([{"name": "r", "event": scripts, "request": format!("http://{h}/")}]);
        go(&mut Session::default(), items, RunOptions::default())
            .await
            .0
            .executions
            .remove(0)
            .visualizer
    };
    let v = go_with(vec![script("test", set), script("test", "1")])
        .await
        .unwrap();
    assert_eq!(
        v,
        json!({"template": "<b>{{n}}</b>", "data": {"n": 1}, "options": {"strict": true}})
    );
    assert_eq!(
        go_with(vec![script(
            "test",
            &format!("{set}; pm.visualizer.clear()")
        )])
        .await,
        None
    );
}
