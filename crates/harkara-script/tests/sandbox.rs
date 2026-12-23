use harkara_script::{Event, Execution, Sandbox, SandboxOptions};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Default, Debug)]
struct Run {
    tests: Vec<(String, bool, bool, Option<String>)>,
    console: Vec<(String, Vec<Value>)>,
    errors: Vec<String>,
    done_error: Option<Value>,
    result: Value,
    skipped: bool,
}

async fn run_with(
    sandbox: &Sandbox,
    listen: &str,
    code: &str,
    context: Value,
    timeout: Option<u64>,
) -> Run {
    let mut events = sandbox.execute(Execution {
        id: "11111111-1111-4111-8111-111111111111".into(),
        event: json!({"listen": listen, "script": {"exec": code.lines().collect::<Vec<_>>()}}),
        context,
        cursor: json!({}),
        legacy: json!({"_itemId": "i", "_itemName": "My request"}),
        timeout: timeout.map(Duration::from_millis),
        bodies: vec![],
        packages: None,
    });
    let mut run = Run::default();
    while let Some(e) = events.recv().await {
        match e {
            Event::Assertion(a) => run.tests.push((
                a.name,
                a.passed,
                a.skipped,
                a.error.map(|e| e["message"].as_str().unwrap().to_owned()),
            )),
            Event::Console { level, args } => run.console.push((level, args)),
            Event::Error(e) => run
                .errors
                .push(e["message"].as_str().unwrap_or_default().into()),
            Event::Request { event_id, request } => {
                let url = request["url"].clone();
                sandbox.respond_request(&event_id, Ok((json!({"code": 200, "status": "OK", "header": [], "responseTime": 1,
                    "stream": {"type": "Buffer", "data": format!("{{\"got\":{}}}", url["path"]).into_bytes()}}), None)));
            }
            Event::Cookies { event_id, .. } => {
                sandbox.respond_cookies(&event_id, Err("denied".into()))
            }
            Event::Vault { event_id, .. } => sandbox.respond_vault(&event_id, Err("denied".into())),
            Event::SkipRequest => run.skipped = true,
            Event::Done { error, execution } => {
                run.done_error = error;
                run.result = execution;
            }
        }
    }
    run
}
async fn run(code: &str) -> Run {
    run_with(
        &Sandbox::new(SandboxOptions::default()),
        "test",
        code,
        context(),
        None,
    )
    .await
}
fn context() -> Value {
    json!({
        "environment": {"values": [{"key": "e", "value": "env"}]}, "globals": {"values": []},
        "collectionVariables": {"values": []}, "_variables": {"values": []}, "data": {"row": 1},
        "request": {"url": "http://h/x", "method": "GET", "header": [{"key": "A", "value": "1"}]},
        "response": {"code": 200, "status": "OK", "responseTime": 12, "header": [{"key": "Content-Type", "value": "application/json"}],
            "stream": {"type": "Buffer", "data": b"{\"a\":{\"b\":[1,2]}}".to_vec()}},
        "cookies": [{"name": "sid", "value": "z"}],
    })
}

#[tokio::test]
async fn assertions_report_pass_fail_and_skip() {
    let r = run("pm.test('ok', () => pm.response.to.have.status(200));
pm.test('bad', () => pm.expect(pm.response.json().a.b).to.eql([1]));
pm.test.skip('later', () => {});
pm.test('async', done => setTimeout(() => { pm.expect(1).to.equal(1); done(); }, 5));")
    .await;
    let names: Vec<_> = r.tests.iter().map(|t| (t.0.as_str(), t.1, t.2)).collect();
    assert_eq!(
        names,
        [
            ("ok", true, false),
            ("bad", false, false),
            ("later", true, true),
            ("async", true, false)
        ]
    );
    assert_eq!(
        r.tests[1].3.as_deref(),
        Some("expected [ 1, 2 ] to deeply equal [ 1 ]")
    );
    assert_eq!(r.done_error, None);
}

#[tokio::test]
async fn variables_info_cookies_and_request_are_available() {
    let r = run("pm.test(pm.info.requestName + pm.environment.get('e') + pm.iterationData.get('row') + pm.cookies.get('sid') + pm.request.headers.get('a'), () => {});
pm.environment.set('new', 'v'); pm.globals.set('g', {x: 1}); pm.collectionVariables.unset('none');
pm.test(pm.variables.replaceIn('{{e}}-{{new}}'), () => {});").await;
    assert_eq!(r.tests[0].0, "My requestenv1z1");
    assert_eq!(r.tests[1].0, "env-v");
    let env = r.result["environment"]["values"].as_array().unwrap();
    assert!(
        env.iter().any(|v| v["key"] == "new" && v["value"] == "v"),
        "{env:?}"
    );
}

#[tokio::test]
async fn console_keeps_structured_arguments() {
    let r = run(
        "console.log('a', {b: [1, null]}); console.warn(2); console.error(new Error('x').message)",
    )
    .await;
    assert_eq!(
        r.console[0],
        ("log".into(), vec![json!("a"), json!({"b": [1, null]})])
    );
    assert_eq!(r.console[1], ("warn".into(), vec![json!(2)]));
    assert_eq!(r.console[2], ("error".into(), vec![json!("x")]));
}

#[tokio::test]
async fn errors_are_reported_for_sync_async_and_syntax() {
    for (code, want) in [
        ("undefinedThing.x()", "undefinedThing is not defined"),
        ("setTimeout(() => { throw new Error('later') }, 1)", "later"),
        ("Promise.reject(new Error('lost'))", "lost"),
    ] {
        let r = run(code).await;
        let all = format!("{:?} {:?}", r.errors, r.done_error);
        assert!(all.contains(want), "{code}: {all}");
    }
    assert!(run("let = ;").await.done_error.is_some());
}

#[tokio::test]
async fn send_request_works_with_callbacks_and_await() {
    let r = run(
        "pm.sendRequest('http://h/one', (e, res) => pm.test('cb ' + res.json().got[0], () => {}));
const res = await pm.sendRequest('http://h/two'); pm.test('await ' + res.json().got[0], () => {});",
    )
    .await;
    let mut names: Vec<_> = r.tests.iter().map(|t| t.0.as_str()).collect();
    names.sort();
    assert_eq!(names, ["await two", "cb one"]);
}

#[tokio::test]
async fn skip_request_only_works_before_the_request() {
    let s = Sandbox::new(SandboxOptions::default());
    let r = run_with(
        &s,
        "prerequest",
        "pm.execution.skipRequest(); pm.test('no', () => {})",
        context(),
        None,
    )
    .await;
    assert!(r.skipped && r.tests.is_empty());
    let r = run_with(
        &s,
        "prerequest",
        "pm.execution.setNextRequest('X')",
        context(),
        None,
    )
    .await;
    assert_eq!(r.result["return"]["nextRequest"], "X");
}

#[tokio::test]
async fn bundled_libraries_load() {
    let r = run("const v = [require('lodash').chunk([1,2,3],2).length, require('moment').utc('2020-01-02').format('YYYY'),
 require('crypto-js').SHA256('a').toString().length, require('cheerio').load('<p>x</p>')('p').text(),
 require('uuid').v4().length, new (require('ajv'))().validate({type:'number'}, 1), require('csv-parse/lib/sync')('a,b').length,
 tv4.validate(1, {type:'number'}), atob(btoa('hi')), Buffer.from('hi').toString('hex'), new (require('postman-collection').Url)('http://h/x').getPath(),
 new TextEncoder().encode('é').length, new URL('/a?b=1', 'http://h').href, xml2Json('<a>1</a>').a, structuredClone({q: 1}).q, crypto.randomUUID().length];
console.log(...v)").await;
    assert_eq!(
        r.console.last().unwrap_or_else(|| panic!("{r:?}")).1,
        vec![
            json!(2),
            json!("2020"),
            json!(64),
            json!("x"),
            json!(36),
            json!(true),
            json!(1),
            json!(true),
            json!("hi"),
            json!("6869"),
            json!("/x"),
            json!(2),
            json!("http://h/a?b=1"),
            json!("1"),
            json!(1),
            json!(36)
        ]
    );
}

/// Postman keeps undeclared globals for the rest of a run, and collections use that to share
/// helper functions. A new sandbox starts clean.
#[tokio::test]
async fn undeclared_globals_last_as_long_as_the_sandbox() {
    let s = Sandbox::new(SandboxOptions::default());
    run_with(&s, "test", "shared = 1; const local = 2;", context(), None).await;
    let probe = "console.log(typeof shared, typeof local)";
    let r = run_with(&s, "test", probe, context(), None).await;
    assert_eq!(r.console[0].1, vec![json!("number"), json!("undefined")]);
    assert_eq!(
        run(probe).await.console[0].1,
        vec![json!("undefined"), json!("undefined")]
    );
}

#[tokio::test]
async fn there_is_no_host_access() {
    let r = run("console.log(typeof process === 'undefined' || typeof process.exit, typeof fetch, typeof XMLHttpRequest, typeof __uvm_emit, typeof bridge);
try { require('fs').readFileSync('/etc/passwd'); console.log('read') } catch (e) { console.log('blocked') }").await;
    let args = &r.console[0].1;
    assert!(args[1..].iter().all(|a| a == "undefined"), "{args:?}");
    assert_eq!(r.console[1].1, vec![json!("blocked")]);
}

#[tokio::test]
async fn endless_loops_are_stopped_and_the_sandbox_recovers() {
    let s = Sandbox::new(SandboxOptions::default());
    run_with(&s, "test", "", context(), None).await;
    let start = Instant::now();
    let r = run_with(&s, "test", "while (true) {}", context(), Some(200)).await;
    assert!(format!("{:?}", r.done_error).contains("timeout"), "{r:?}");
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(
        run_with(&s, "test", "pm.test('again', () => {})", context(), None)
            .await
            .tests
            .len(),
        1
    );
}

#[tokio::test]
async fn dropping_the_receiver_cancels_an_endless_script() {
    let s = Sandbox::new(SandboxOptions::default());
    let endless = run_with(&s, "test", "while (true) {}", context(), None);
    assert!(tokio::time::timeout(Duration::from_millis(1500), endless)
        .await
        .is_err());
    assert_eq!(
        run_with(&s, "test", "pm.test('again', () => {})", context(), None)
            .await
            .tests
            .len(),
        1
    );
}

#[tokio::test]
async fn memory_is_limited() {
    let r = run("const a = []; while (true) a.push(new Array(10000).fill('x'.repeat(10)));").await;
    assert!(r.done_error.is_some() || !r.errors.is_empty(), "{r:?}");
}

#[test]
fn flatted_round_trips_and_survives_cycles() {
    use harkara_script::flatted;
    let v = json!(["execute", {"a": "s", "b": [1, null, true, {"c": "s"}], "d": {}}, "s"]);
    assert_eq!(flatted::parse(&flatted::stringify(&v)).unwrap(), v);
    assert_eq!(
        flatted::parse(r#"[{"me":"0","n":1}]"#).unwrap(),
        json!({"me": null, "n": 1})
    );
}
