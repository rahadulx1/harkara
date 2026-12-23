use echo_server::{start, Log};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Output;

struct Fixture {
    host: String,
    log: Log,
    dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let (host, log) = start().await;
        Self {
            host: host.to_string(),
            log,
            dir: tempfile::tempdir().unwrap(),
        }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.path(name), content).unwrap();
    }
    fn collection(&self, items: Value) {
        let c = json!({"info": {"name": "My API", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
            "variable": [{"key": "host", "value": self.host}], "item": items});
        self.write("c.json", c.to_string());
    }
    async fn harkara(&self, args: &[&str]) -> (i32, String, String) {
        let (dir, args) = (
            self.dir.path().to_owned(),
            args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
        );
        let run = move || {
            std::process::Command::new(env!("CARGO_BIN_EXE_harkara"))
                .current_dir(dir)
                .args(args)
                .output()
        };
        let Output {
            status,
            stdout,
            stderr,
        } = tokio::task::spawn_blocking(run).await.unwrap().unwrap();
        let text = |b| String::from_utf8(b).unwrap();
        (status.code().unwrap(), text(stdout), text(stderr))
    }
    fn paths(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.path.clone())
            .collect()
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}
fn test(code: &str) -> Value {
    json!([{"listen": "test", "script": {"exec": [code]}}])
}

#[tokio::test]
async fn send_prints_the_body_and_include_adds_headers() {
    let f = Fixture::new().await;
    let url = format!("http://{}/post", f.host);
    let (code, out, err) = f
        .harkara(&["send", "-X", "POST", &url, "-H", "X-A: 1", "-d", "hi"])
        .await;
    assert_eq!((code, err.as_str()), (0, ""));
    let echoed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (echoed["method"].as_str(), echoed["body"].as_str()),
        (Some("POST"), Some("hi"))
    );
    let (_, out, _) = f.harkara(&["send", "-i", &url]).await;
    assert!(out.starts_with("HTTP/1.1 200 OK\n"), "{out}");
}

#[tokio::test]
async fn send_reports_connection_errors() {
    let f = Fixture::new().await;
    let (code, out, err) = f.harkara(&["send", "http://127.0.0.1:1/"]).await;
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.starts_with("error: "), "{err}");
}

#[tokio::test]
async fn send_runs_a_request_from_a_collection() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "One", "request": "http://{{host}}/one/{{x}}"}]));
    let (code, _, err) = f
        .harkara(&["send", "--collection", "c.json", "One", "--env-var", "x=5"])
        .await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(f.paths(), ["/one/5"]);
}

#[tokio::test]
async fn run_exit_code_follows_failures() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "One", "event": test("pm.test('good', () => {}); pm.test('bad', () => pm.expect(1).to.equal(2))"), "request": "http://{{host}}/one"}]));
    let (code, out, _) = f.harkara(&["run", "c.json"]).await;
    assert_eq!(code, 1);
    assert!(
        out.contains("good") && out.contains("bad") && out.contains("expected 1 to equal 2"),
        "{out}"
    );
    assert_eq!(f.harkara(&["run", "c.json", "-x"]).await.0, 0);
    f.collection(json!([{"name": "One", "request": "http://{{host}}/one"}]));
    assert_eq!(f.harkara(&["run", "c.json"]).await.0, 0);
}

#[tokio::test]
async fn run_reports_unusable_input() {
    let f = Fixture::new().await;
    let (code, _, err) = f.harkara(&["run", "missing.json"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("missing.json"), "{err}");
    f.collection(json!([]));
    let (code, _, err) = f.harkara(&["run", "c.json", "--folder", "nope"]).await;
    assert_eq!(code, 1);
    assert!(err.contains("nope"), "{err}");
}

#[tokio::test]
async fn run_reads_environments_and_data_files() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "One", "event": test("pm.test(typeof pm.iterationData.get('n'), () => {})"), "request": "http://{{host}}/{{e}}/{{g}}/{{n}}/{{s}}"}]));
    f.write(
        "e.json",
        json!({"name": "E", "values": [{"key": "e", "value": "env", "enabled": true}]}).to_string(),
    );
    f.write(
        "d.csv",
        "\u{feff}n,s\n1,\"a,b\"\n 2 ,007\n\"3\",\"q \"\"z\"\"\"\n",
    );
    let args = [
        "run",
        "c.json",
        "-e",
        "e.json",
        "--global-var",
        "g=glob",
        "-d",
        "d.csv",
    ];
    let (code, out, err) = f.harkara(&args).await;
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("number"), "{out}");
    assert_eq!(
        f.paths(),
        [
            "/env/glob/1/a,b",
            "/env/glob/2/7",
            "/env/glob/3/q%20%22z%22"
        ]
    );
    assert!(out.contains("string"), "quoted numbers stay text: {out}");
    f.write("d.json", r#"[{"n": 3, "s": "j"}]"#);
    f.harkara(&[
        "run",
        "c.json",
        "-e",
        "e.json",
        "--global-var",
        "g=x",
        "-d",
        "d.json",
        "-n",
        "2",
    ])
    .await;
    assert_eq!(f.paths()[3..], ["/env/x/3/j", "/env/x/3/j"]);
}

#[tokio::test]
async fn run_exports_changed_variables() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "One", "event": test("pm.environment.set('new', 'v'); pm.globals.set('g', 1)"), "request": "http://{{host}}/"}]));
    let (code, _, err) = f
        .harkara(&[
            "run",
            "c.json",
            "--export-environment",
            "e.json",
            "--export-globals",
            "g.json",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    let e: Value = serde_json::from_str(&read(&f.path("e.json"))).unwrap();
    assert_eq!(
        (&e["values"][0]["key"], &e["values"][0]["value"]),
        (&json!("new"), &json!("v"))
    );
    assert_eq!(e["_postman_variable_scope"], "environment");
    let g: Value = serde_json::from_str(&read(&f.path("g.json"))).unwrap();
    assert_eq!(g["_postman_variable_scope"], "globals");
}

#[tokio::test]
async fn reporters_write_files_and_escape_their_content() {
    let f = Fixture::new().await;
    let code = "pm.test('a <b> & \"c\"', () => {}); pm.test('bad ]]>', () => { throw new Error('<script>x</script>') })";
    f.collection(json!([{"name": "F", "item": [{"name": "One", "event": test(code), "request": "http://{{host}}/one"}]}, {"name": "Down", "request": "http://127.0.0.1:1/"}]));
    let args = [
        "run",
        "c.json",
        "-r",
        "json,junit,html",
        "--reporter-json-export",
        "r.json",
        "--reporter-junit-export",
        "r.xml",
        "--reporter-html-export",
        "r.html",
    ];
    let (status, out, err) = f.harkara(&args).await;
    assert_eq!((status, out.as_str()), (1, ""), "{err}");
    let r: Value = serde_json::from_str(&read(&f.path("r.json"))).unwrap();
    let stats = &r["run"]["stats"];
    assert_eq!(
        stats["assertions"],
        json!({"total": 2, "pending": 0, "failed": 1})
    );
    assert_eq!(
        stats["requests"],
        json!({"total": 2, "pending": 0, "failed": 1})
    );
    assert_eq!(r["run"]["executions"][0]["response"]["code"], 200);
    assert_eq!(r["run"]["failures"].as_array().unwrap().len(), 2);
    let xml = read(&f.path("r.xml"));
    assert!(xml.contains(r#"<testsuite name="F / One""#), "{xml}");
    assert!(
        xml.contains(r#"<testcase name="a &lt;b&gt; &amp; &quot;c&quot;""#),
        "{xml}"
    );
    assert!(
        xml.contains(r#"failures="1""#) && xml.contains(r#"errors="1""#),
        "{xml}"
    );
    let html = read(&f.path("r.html"));
    assert!(
        html.contains("&lt;script&gt;") && !html.contains("<script>x"),
        "{html}"
    );
}

#[tokio::test]
async fn bail_and_folder_limit_the_run() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "A", "event": test("pm.test('x', () => { throw 1 })"), "request": "http://{{host}}/a"}, {"name": "B", "request": "http://{{host}}/b"}]));
    f.harkara(&["run", "c.json", "--bail"]).await;
    f.harkara(&["run", "c.json", "--folder", "B"]).await;
    assert_eq!(f.paths(), ["/a", "/b"]);
}

#[tokio::test]
async fn load_reports_times_and_errors() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "A", "request": "http://{{host}}/a"}, {"name": "B", "request": "http://{{host}}/status/500"}]));
    let (code, out, err) = f
        .harkara(&[
            "load",
            "c.json",
            "--users",
            "3",
            "--duration",
            "1",
            "--profile",
            "spike",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    for part in ["requests/s", "p50", "p99", "A", "B", "100.0%", "50.0%"] {
        assert!(out.contains(part), "{part}\n{out}");
    }
    let (code, _, err) = f
        .harkara(&[
            "load",
            "c.json",
            "--duration",
            "1",
            "--max-error-rate",
            "10",
        ])
        .await;
    assert_eq!(code, 1);
    assert!(err.contains("error rate"), "{err}");
}

#[tokio::test]
async fn docs_are_written_in_the_format_of_the_file_name() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "A", "request": "http://{{host}}/a"}]));
    assert_eq!(f.harkara(&["docs", "c.json", "-o", "d.html"]).await.0, 0);
    assert!(read(&f.path("d.html")).contains("<title>My API</title>"));
    let (_, out, _) = f.harkara(&["docs", "c.json"]).await;
    assert!(out.starts_with("# My API"));
}

#[tokio::test]
async fn mock_serves_examples_until_it_is_stopped() {
    use std::io::{BufRead, Read, Write};
    let f = Fixture::new().await;
    f.collection(json!([{"name": "A", "request": "http://x/a", "response": [{"name": "ok", "code": 202, "body": "hi", "originalRequest": {"method": "GET", "url": "http://x/a"}}]}]));
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_harkara"))
        .args(["mock", "c.json", "--port", "0"])
        .current_dir(f.dir.path())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let host = line.trim().rsplit("http://").next().unwrap().to_owned();
    let mut s = std::net::TcpStream::connect(host).unwrap();
    s.write_all(b"GET /a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).unwrap();
    line.clear();
    out.read_line(&mut line).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 202") && answer.ends_with("hi"),
        "{answer}"
    );
    assert!(
        line.contains("GET /a") && line.contains("202") && line.contains("ok"),
        "{line}"
    );
}

#[tokio::test]
async fn openapi_files_can_be_run_directly() {
    let f = Fixture::new().await;
    f.write("api.yaml", format!("openapi: 3.0.0\ninfo: {{title: T}}\nservers: [{{url: 'http://{}'}}]\npaths: {{/x: {{get: {{}}}}}}\n", f.host));
    let (code, _, err) = f.harkara(&["run", "api.yaml"]).await;
    assert_eq!(code, 0, "{err}");
    assert_eq!(f.paths(), ["/x"]);
}

#[tokio::test]
async fn certificate_lists_apply_to_their_hosts() {
    let f = Fixture::new().await;
    let entry = json!({"name": "a", "matches": ["https://127.0.0.1:1/*"], "cert": {"src": "none.pem"}, "key": {"src": "none.key"}});
    std::fs::write(f.dir.path().join("certs.json"), json!([entry]).to_string()).unwrap();
    let send = |url: &'static str| ["send", "--ssl-client-cert-list", "certs.json", url];
    let (_, _, err) = f.harkara(&send("https://127.0.0.1:1/")).await;
    assert!(err.contains("none.pem"), "{err}");
    let (_, _, err) = f.harkara(&send("https://127.0.0.1:2/")).await;
    assert!(
        err.starts_with("error: ") && !err.contains("none.pem"),
        "{err}"
    );
}

#[tokio::test]
async fn an_exported_environment_keeps_what_the_run_did_not_change() {
    let f = Fixture::new().await;
    f.collection(json!([{"name": "One", "event": test("pm.environment.set('a', 'new'); pm.environment.unset('gone'); pm.environment.set('b', 2)"), "request": "http://{{host}}/"}]));
    let host = json!({"key": "host", "value": f.host, "type": "default", "enabled": true});
    let secret =
        json!({"key": "a", "value": "old", "type": "secret", "description": "d", "enabled": true});
    let off = json!({"key": "off", "value": "x", "enabled": false});
    let gone = json!({"key": "gone", "value": "x", "enabled": true});
    std::fs::write(
        f.path("e.json"),
        json!({"id": "1", "name": "E", "x-own": 1, "values": [host, secret, off, gone]})
            .to_string(),
    )
    .unwrap();
    let (code, _, err) = f
        .harkara(&[
            "run",
            "c.json",
            "-e",
            "e.json",
            "--export-environment",
            "e.json",
        ])
        .await;
    assert_eq!(code, 0, "{err}");
    let e: Value = serde_json::from_str(&read(&f.path("e.json"))).unwrap();
    assert_eq!(
        (
            &e["x-own"],
            &e["values"][2],
            e["values"].as_array().unwrap().len()
        ),
        (&json!(1), &off, 4)
    );
    assert_eq!(
        e["values"][1],
        json!({"key": "a", "value": "new", "type": "secret", "description": "d", "enabled": true})
    );
    assert_eq!(e["values"][3]["key"], "b");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn capture_writes_a_collection_when_it_is_stopped() {
    use std::io::{BufRead, Read, Write};
    let f = Fixture::new().await;
    let (host, _log) = echo_server::start().await;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_harkara"))
        .args([
            "capture",
            "out.json",
            "--port",
            "0",
            "--ca-dir",
            "ca",
            "--host",
            "127.0.0.1",
        ])
        .current_dir(f.dir.path())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let address = line.trim().rsplit("http://").next().unwrap().to_owned();
    for name in ["127.0.0.1", "localhost"] {
        let port = host.rsplit(':').next().unwrap();
        let mut s = std::net::TcpStream::connect(&address).unwrap();
        let request =
            format!("GET http://{name}:{port}/a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        s.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }
    let stop = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status();
    assert!(stop.unwrap().success());
    assert!(child.wait().unwrap().success());
    let saved = std::fs::read_to_string(f.dir.path().join("out.json")).unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    // The other host was passed on, but not recorded.
    assert_eq!(saved["item"].as_array().unwrap().len(), 1);
    assert_eq!(saved["item"][0]["name"], "GET /a");
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_are_converted_and_run() {
    let f = Fixture::new().await;
    let test = json!([{"listen": "test", "script": {"exec": ["pm.test('v', () => pm.expect(pm.environment.get('e')).to.eql('1'))"]}}]);
    f.collection(json!([{"name": "One", "event": test, "request": "http://{{host}}/one"}]));
    let (code, _, err) = f.harkara(&["convert", "c.json", "folder"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(f.path("folder/One.request.yaml").exists());
    f.write(
        "dev.environment.yaml",
        "name: Dev\nvalues: [{key: e, value: '1'}]\n",
    );
    let (code, out, err) = f
        .harkara(&["run", "folder", "-e", "dev.environment.yaml"])
        .await;
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(f.log.lock().unwrap()[0].path, "/one");

    let (code, _, err) = f.harkara(&["convert", "folder", "back.json"]).await;
    assert_eq!(code, 0, "{err}");
    let back: Value =
        serde_json::from_str(&std::fs::read_to_string(f.path("back.json")).unwrap()).unwrap();
    assert_eq!(
        (&back["info"]["name"], &back["item"][0]["name"]),
        (&json!("My API"), &json!("One"))
    );
    // Nothing is overwritten.
    for (from, to) in [("c.json", "folder"), ("folder", "back.json")] {
        assert_eq!(f.harkara(&["convert", from, to]).await.0, 1);
    }
}
