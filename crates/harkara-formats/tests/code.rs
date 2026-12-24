//! Runs the generated code, where the language is installed, and checks what the server received.

use harkara_formats::code::{generate, Language};
use harkara_model::Request;
use serde_json::{json, Value};
use std::{path::Path, process::Command};

/// Text that breaks careless quoting in one language or another.
const NASTY: &str = "a'b\"c\\d $x ${y} #{z} `id` %s \u{1f600} বাংলা\n</script>\t{e}";

fn run(language: Language, code: &str, dir: &Path) -> Option<()> {
    let file = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, code).unwrap();
        path.display().to_string()
    };
    let python = std::env::var("HARKARA_PYTHON").unwrap_or("python3".into());
    let (program, arguments, ready) = match language {
        Language::Curl => ("sh", vec![file("a.sh")], vec!["-c", "command -v curl"]),
        Language::JavaScript => ("node", vec![file("a.mjs")], vec!["--version"]),
        Language::Python => (
            python.as_str(),
            vec![file("a.py")],
            vec!["-c", "import requests"],
        ),
        Language::Ruby => ("ruby", vec![file("a.rb")], vec!["--version"]),
        Language::Java => ("java", vec![file("Main.java")], vec!["--version"]),
        _ => return None,
    };
    if !Command::new(program)
        .args(ready)
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipped {language:?}: not installed");
        return None;
    }
    let out = Command::new(program)
        .args(arguments)
        // Older Java versions read source files in the code page of Windows.
        .env("JAVA_TOOL_OPTIONS", "-Dfile.encoding=UTF-8")
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{language:?}\n{code}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(())
}

async fn check(language: Language) {
    let (host, log) = echo_server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let upload = dir.path().join("up load.bin");
    std::fs::write(&upload, b"\x00file\xff").unwrap();
    let send = |request: Value| {
        let code = generate(language, &Request::from_value(&request));
        let (dir, log) = (dir.path().to_owned(), log.clone());
        async move {
            let ran = tokio::task::spawn_blocking(move || run(language, &code, &dir))
                .await
                .unwrap();
            ran.and_then(|()| log.lock().unwrap().pop())
        }
    };
    let auth = json!({"type": "basic", "basic": {"username": "u", "password": "p'\""}});
    let raw = json!({"method": "PUT", "url": format!("http://{host}/a?q=1&r=x%20y"), "auth": auth,
        "header": [{"key": "X-Odd", "value": "it's \"$HOME\" #{1}"}, {"key": "Off", "value": "1", "disabled": true}],
        "body": {"mode": "raw", "raw": NASTY, "options": {"raw": {"language": "json"}}}});
    let Some(got) = send(raw).await else { return };
    assert_eq!(
        (got.method.as_str(), got.path.as_str()),
        ("PUT", "/a?q=1&r=x%20y")
    );
    assert_eq!(String::from_utf8_lossy(&got.body), NASTY);
    assert_eq!(got.header("x-odd"), Some("it's \"$HOME\" #{1}"));
    assert_eq!(got.header("authorization"), Some("Basic dTpwJyI="));
    assert!(
        got.header("content-type")
            .unwrap()
            .starts_with("application/json")
            && got.header("off").is_none()
    );

    let got = send(json!({"method": "GET", "url": format!("http://{host}/plain")}))
        .await
        .unwrap();
    assert_eq!((got.method.as_str(), got.body.len()), ("GET", 0));

    let form = json!([{"key": "a b", "value": "1&2"}, {"key": "a b", "value": "é"}]);
    let got = send(json!({"method": "POST", "url": format!("http://{host}/f"), "body": {"mode": "urlencoded", "urlencoded": form}})).await.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&got.body).replace("%20", "+"),
        "a+b=1%262&a+b=%C3%A9"
    );
    assert!(got
        .header("content-type")
        .unwrap()
        .starts_with("application/x-www-form-urlencoded"));

    let parts = json!([{"key": "t", "value": NASTY, "type": "text"}, {"key": "f", "type": "file", "src": upload}]);
    let got = send(json!({"method": "POST", "url": format!("http://{host}/m"), "body": {"mode": "formdata", "formdata": parts}})).await.unwrap();
    assert!(got
        .header("content-type")
        .unwrap()
        .starts_with("multipart/form-data; boundary="));
    let has = |b: &[u8]| got.body.windows(b.len()).any(|w| w == b);
    assert!(
        has(b"\x00file\xff") && has(b"filename=\"up load.bin\"") && has("বাংলা".as_bytes()),
        "{language:?}"
    );

    let got = send(json!({"method": "POST", "url": format!("http://{host}/b"), "body": {"mode": "file", "file": {"src": upload}}})).await.unwrap();
    assert_eq!(got.body, b"\x00file\xff");
}

// curl on Windows takes arguments in the code page of the system, which has no emoji.
#[cfg(not(windows))]
#[tokio::test]
async fn curl_code_works() {
    check(Language::Curl).await;
}
#[tokio::test]
async fn javascript_code_works() {
    check(Language::JavaScript).await;
}
#[tokio::test]
async fn python_code_works() {
    check(Language::Python).await;
}
#[tokio::test]
async fn ruby_code_works() {
    check(Language::Ruby).await;
}
#[tokio::test]
async fn java_code_works() {
    check(Language::Java).await;
}

#[test]
fn every_language_quotes_untrusted_text() {
    let request = Request::from_value(
        &json!({"method": "POST", "url": "http://h/", "header": [{"key": "K", "value": "v\"; evil(); \"' . evil() . '$(evil)"}],
        "auth": {"type": "hawk\nevil()", "hawk\nevil()": {}}, "body": {"mode": "raw", "raw": "x"}}),
    );
    let code = |l| generate(l, &request);
    assert!(code(Language::Go).contains(r#""v\"; evil(); \"' . evil() . '$(evil)""#));
    assert!(code(Language::CSharp).contains(r#""v\"; evil(); \"' . evil() . '$(evil)""#));
    assert!(code(Language::Php).contains(r#"\' . evil() . \'$(evil)'"#));
    assert!(code(Language::PowerShell).contains(r#"'' . evil() . ''$(evil)'"#));
    for (l, _) in Language::ALL {
        assert!(
            !code(l).lines().any(|line| line.starts_with("evil")),
            "{l:?}"
        );
    }
}
