//! Writes a request as source code.

use crate::curl::{encode_component, to_curl};
use base64::{prelude::BASE64_STANDARD, Engine};
use harkara_model::{
    graphql_body,
    url::{Param, Url},
    Auth, BodyMode, FormPart, Request,
};
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Curl,
    JavaScript,
    Python,
    Go,
    Java,
    CSharp,
    Php,
    Ruby,
    PowerShell,
}

impl Language {
    pub const ALL: [(Self, &'static str); 9] = [
        (Self::Curl, "cURL"),
        (Self::JavaScript, "JavaScript (fetch)"),
        (Self::Python, "Python (requests)"),
        (Self::Go, "Go (net/http)"),
        (Self::Java, "Java (HttpClient)"),
        (Self::CSharp, "C# (HttpClient)"),
        (Self::Php, "PHP (cURL)"),
        (Self::Ruby, "Ruby (Net::HTTP)"),
        (Self::PowerShell, "PowerShell"),
    ];

    /// The name the editor uses for its colors.
    pub fn highlighter(self) -> &'static str {
        match self {
            Self::JavaScript => "javascript",
            _ => "text",
        }
    }
}

enum Content {
    None,
    Text(String),
    Form(Vec<Part>),
    File(String),
}

struct Part {
    name: String,
    /// Text, or the path of a file.
    value: String,
    is_file: bool,
    /// Name given to the server for a file.
    file_name: String,
    content_type: Option<String>,
}

/// What every language needs, with auth and body types already turned into headers.
struct Plan {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    content: Content,
    note: Option<String>,
}

/// Adds auth that is only a header or a parameter. Returns a note about auth that needs more.
pub(crate) fn authorize(
    a: &Auth,
    url: &mut Url,
    headers: &mut Vec<(String, String)>,
) -> Option<String> {
    let mut authorize = |value: String| {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
        headers.push(("Authorization".into(), value));
    };
    match a.kind.as_str() {
        "noauth" => {}
        "basic" => {
            let pair = format!("{}:{}", a.get("username"), a.get("password"));
            authorize(format!("Basic {}", BASE64_STANDARD.encode(pair)));
        }
        "bearer" => authorize(format!("Bearer {}", a.get("token"))),
        "oauth2" if !a.get("accessToken").is_empty() => {
            authorize(format!("Bearer {}", a.get("accessToken")));
        }
        "apikey" if a.get("in") == "query" => {
            url.query.push(Param::new(a.get("key"), a.get("value")));
        }
        "apikey" => headers.push((a.get("key"), a.get("value"))),
        other => {
            // The name comes from the collection and goes into a comment.
            let name: String = other.chars().filter(char::is_ascii_alphanumeric).collect();
            return Some(format!(
                "This code does not include the {name} auth of the request."
            ));
        }
    }
    None
}

fn plan(r: &Request) -> Plan {
    let mut url = r.url.clone();
    let mut headers: Vec<(String, String)> = r
        .headers
        .iter()
        .filter(|h| !h.disabled && !h.key.is_empty())
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect();
    let note = r.auth.as_ref();
    let note = note.and_then(|a| authorize(a, &mut url, &mut headers));
    let mut kind = None;
    let content = match r.body.as_ref().map(|b| (&b.mode, b.language.as_deref())) {
        Some((BodyMode::Raw(text), language)) => {
            kind = Some(match language {
                Some("json") => "application/json",
                Some("xml") => "application/xml",
                Some("html") => "text/html",
                Some("javascript") => "application/javascript",
                _ => "text/plain",
            });
            Content::Text(text.clone())
        }
        Some((BodyMode::UrlEncoded(rows), _)) => {
            kind = Some("application/x-www-form-urlencoded");
            let pairs = rows.iter().filter(|p| !p.disabled).map(|p| {
                format!(
                    "{}={}",
                    encode_component(&p.key),
                    encode_component(&p.value)
                )
            });
            Content::Text(pairs.collect::<Vec<_>>().join("&"))
        }
        Some((BodyMode::GraphQl(fields), _)) => {
            kind = Some("application/json");
            Content::Text(graphql_body(fields))
        }
        Some((BodyMode::FormData(rows), _)) => {
            // The library adds the type itself, because it must name the boundary.
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
            Content::Form(
                rows.iter()
                    .filter(|p| !p.disabled)
                    .flat_map(parts)
                    .collect(),
            )
        }
        Some((
            BodyMode::File {
                src: Some(path), ..
            },
            _,
        )) => {
            kind = Some("application/octet-stream");
            Content::File(path.clone())
        }
        _ => Content::None,
    };
    let typed = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if let Some(kind) = kind.filter(|_| !typed) {
        headers.push(("Content-Type".into(), kind.into()));
    }
    Plan {
        method: r.method.clone(),
        url: match url.protocol {
            Some(_) => url.to_wire(false).href,
            None => format!("http://{url}"),
        },
        headers,
        content,
        note,
    }
}

fn parts(p: &FormPart) -> Vec<Part> {
    let part = |value: &String| Part {
        name: p.key.clone(),
        value: value.clone(),
        is_file: p.is_file,
        file_name: p.file_name.clone().unwrap_or_else(|| {
            value
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned()
        }),
        content_type: p.content_type.clone(),
    };
    if p.is_file {
        p.src.iter().map(part).collect()
    } else {
        vec![part(&p.value)]
    }
}

/// A string literal that JavaScript, Python, Go, Java and C# all read the same way.
fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Some languages end a line at U+2028 and U+2029.
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Ruby fills in `#{...}` inside double quotes.
fn ruby(s: &str) -> String {
    quote(s).replace('#', "\\#")
}
fn php(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}
fn powershell(s: &str) -> String {
    // PowerShell also accepts typographic quotes as quotes.
    let mut out = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

pub fn generate(language: Language, request: &Request) -> String {
    let p = plan(request);
    let code = match language {
        Language::Curl => to_curl(request) + "\n",
        Language::JavaScript => javascript(&p),
        Language::Python => python(&p),
        Language::Go => go(&p),
        Language::Java => java(&p),
        Language::CSharp => csharp(&p),
        Language::Php => php_curl(&p),
        Language::Ruby => ruby_http(&p),
        Language::PowerShell => power_shell(&p),
    };
    let Some(note) = &p.note else { return code };
    match language {
        Language::Curl | Language::Python | Language::Ruby | Language::PowerShell => {
            format!("# {note}\n{code}")
        }
        // The opening tag has to come first.
        Language::Php => code.replacen("<?php\n", &format!("<?php\n// {note}\n"), 1),
        _ => format!("// {note}\n{code}"),
    }
}

fn javascript(p: &Plan) -> String {
    let q = quote;
    let mut out = String::new();
    let body = match &p.content {
        Content::None => None,
        Content::Text(t) => Some(q(t)),
        Content::File(path) => {
            out += "import { openAsBlob } from \"node:fs\";\n\n";
            Some(format!("await openAsBlob({})", q(path)))
        }
        Content::Form(parts) => {
            if parts.iter().any(|p| p.is_file) {
                out += "import { openAsBlob } from \"node:fs\";\n\n";
            }
            out += "const form = new FormData();\n";
            for p in parts {
                let options = p
                    .content_type
                    .as_ref()
                    .map(|t| format!(", {{ type: {} }}", q(t)));
                let options = options.unwrap_or_default();
                let _ = match p.is_file {
                    true => writeln!(
                        out,
                        "form.append({}, await openAsBlob({}{options}), {});",
                        q(&p.name),
                        q(&p.value),
                        q(&p.file_name)
                    ),
                    false => writeln!(out, "form.append({}, {});", q(&p.name), q(&p.value)),
                };
            }
            out += "\n";
            Some("form".into())
        }
    };
    let _ = writeln!(
        out,
        "const response = await fetch({}, {{\n  method: {},",
        q(&p.url),
        q(&p.method)
    );
    if !p.headers.is_empty() {
        out += "  headers: [\n";
        for (k, v) in &p.headers {
            let _ = writeln!(out, "    [{}, {}],", q(k), q(v));
        }
        out += "  ],\n";
    }
    if let Some(body) = body {
        let _ = writeln!(out, "  body: {body},");
    }
    out + "});\nconsole.log(response.status, await response.text());\n"
}

fn python(p: &Plan) -> String {
    let q = quote;
    let mut out = String::from("import requests\n\n");
    let mut arguments = String::new();
    if !p.headers.is_empty() {
        out += "headers = {\n";
        for (k, v) in &p.headers {
            let _ = writeln!(out, "    {}: {},", q(k), q(v));
        }
        out += "}\n";
        arguments += ", headers=headers";
    }
    match &p.content {
        Content::None => {}
        Content::Text(t) => {
            let _ = writeln!(out, "data = {}.encode()", q(t));
            arguments += ", data=data";
        }
        Content::File(path) => {
            let _ = writeln!(out, "data = open({}, \"rb\")", q(path));
            arguments += ", data=data";
        }
        Content::Form(parts) => {
            out += "files = [\n";
            for p in parts {
                let kind = p
                    .content_type
                    .as_ref()
                    .map(|t| format!(", {}", q(t)))
                    .unwrap_or_default();
                let _ = match p.is_file {
                    true => writeln!(
                        out,
                        "    ({}, ({}, open({}, \"rb\"){kind})),",
                        q(&p.name),
                        q(&p.file_name),
                        q(&p.value)
                    ),
                    false => writeln!(out, "    ({}, (None, {}{kind})),", q(&p.name), q(&p.value)),
                };
            }
            out += "]\n";
            arguments += ", files=files";
        }
    }
    let _ = writeln!(
        out,
        "response = requests.request({}, {}{arguments})",
        q(&p.method),
        q(&p.url)
    );
    out + "print(response.status_code, response.text)\n"
}

fn ruby_http(p: &Plan) -> String {
    let q = ruby;
    let mut out = String::from("require \"net/http\"\n\n");
    let _ = writeln!(out, "uri = URI({})", q(&p.url));
    let has_body = !matches!(p.content, Content::None);
    let _ = writeln!(
        out,
        "request = Net::HTTPGenericRequest.new({}, {has_body}, true, uri)",
        q(&p.method)
    );
    for (k, v) in &p.headers {
        let _ = writeln!(out, "request[{}] = {}", q(k), q(v));
    }
    match &p.content {
        Content::None => {}
        Content::Text(t) => {
            let _ = writeln!(out, "request.body = {}", q(t));
        }
        Content::File(path) => {
            let _ = writeln!(out, "request.body = File.binread({})", q(path));
        }
        Content::Form(parts) => {
            out += "request.set_form([\n";
            for p in parts {
                let kind = p
                    .content_type
                    .as_ref()
                    .map(|t| format!(", content_type: {}", q(t)))
                    .unwrap_or_default();
                let _ = match p.is_file {
                    true => writeln!(
                        out,
                        "  [{}, File.open({}, \"rb\"), {{ filename: {}{kind} }}],",
                        q(&p.name),
                        q(&p.value),
                        q(&p.file_name)
                    ),
                    false => writeln!(out, "  [{}, {}],", q(&p.name), q(&p.value)),
                };
            }
            out += "], \"multipart/form-data\")\n";
        }
    }
    out + "response = Net::HTTP.start(uri.hostname, uri.port, use_ssl: uri.scheme == \"https\") { |http| http.request(request) }\nputs response.code, response.body\n"
}

fn java(p: &Plan) -> String {
    let q = quote;
    let mut out = String::from("import java.io.ByteArrayOutputStream;\nimport java.net.URI;\nimport java.net.http.*;\nimport java.nio.file.*;\n\npublic class Main {\n    public static void main(String[] args) throws Exception {\n");
    let publisher = match &p.content {
        Content::None => "BodyPublishers.noBody()".into(),
        Content::Text(t) => format!("BodyPublishers.ofString({})", q(t)),
        Content::File(path) => format!("BodyPublishers.ofFile(Path.of({}))", q(path)),
        Content::Form(parts) => {
            out += "        var boundary = \"----\" + java.util.UUID.randomUUID();\n        var body = new ByteArrayOutputStream();\n";
            for p in parts {
                let clean = |s: &str| {
                    s.replace('"', "%22")
                        .replace('\r', "%0D")
                        .replace('\n', "%0A")
                };
                let mut head = format!(
                    "\r\nContent-Disposition: form-data; name=\"{}\"",
                    clean(&p.name)
                );
                if p.is_file {
                    let _ = write!(head, "; filename=\"{}\"", clean(&p.file_name));
                }
                let kind = p
                    .content_type
                    .as_deref()
                    .or(p.is_file.then_some("application/octet-stream"));
                if let Some(t) = kind {
                    let _ = write!(head, "\r\nContent-Type: {t}");
                }
                let value = match p.is_file {
                    true => format!("Files.readAllBytes(Path.of({}))", q(&p.value)),
                    false => format!("{}.getBytes(\"UTF-8\")", q(&p.value)),
                };
                let _ = writeln!(
                    out,
                    "        body.write((\"--\" + boundary + {}).getBytes(\"UTF-8\"));",
                    q(&(head + "\r\n\r\n"))
                );
                let _ = writeln!(
                    out,
                    "        body.write({value});\n        body.write(\"\\r\\n\".getBytes());"
                );
            }
            out += "        body.write((\"--\" + boundary + \"--\\r\\n\").getBytes());\n";
            "BodyPublishers.ofByteArray(body.toByteArray())".into()
        }
    };
    let _ = writeln!(
        out,
        "        var request = HttpRequest.newBuilder(URI.create({}))",
        q(&p.url)
    );
    for (k, v) in &p.headers {
        let _ = writeln!(out, "            .header({}, {})", q(k), q(v));
    }
    if matches!(p.content, Content::Form(_)) {
        out += "            .header(\"Content-Type\", \"multipart/form-data; boundary=\" + boundary)\n";
    }
    let _ = writeln!(
        out,
        "            .method({}, HttpRequest.{publisher})\n            .build();",
        q(&p.method)
    );
    out + "        var response = HttpClient.newHttpClient().send(request, HttpResponse.BodyHandlers.ofString());\n        System.out.println(response.statusCode() + \" \" + response.body());\n    }\n}\n"
}

fn go(p: &Plan) -> String {
    let q = quote;
    let mut imports = vec!["fmt", "io", "net/http"];
    let mut body = String::new();
    let reader = match &p.content {
        Content::None => "nil".to_owned(),
        Content::Text(t) => {
            imports.push("strings");
            format!("strings.NewReader({})", q(t))
        }
        Content::File(path) => {
            imports.push("os");
            let _ = write!(body, "\tfile, err := os.Open({})\n\tcheck(err)\n", q(path));
            "file".into()
        }
        Content::Form(parts) => {
            imports.extend(["bytes", "mime/multipart"]);
            body += "\tvar body bytes.Buffer\n\tform := multipart.NewWriter(&body)\n";
            if parts.iter().any(|p| p.is_file) {
                imports.push("os");
            }
            for p in parts {
                let _ = match p.is_file {
                    true => write!(body, "\t{{\n\t\tfile, err := os.Open({})\n\t\tcheck(err)\n\t\tpart, err := form.CreateFormFile({}, {})\n\t\tcheck(err)\n\t\t_, err = io.Copy(part, file)\n\t\tcheck(err)\n\t}}\n", q(&p.value), q(&p.name), q(&p.file_name)),
                    false => writeln!(body, "\tcheck(form.WriteField({}, {}))", q(&p.name), q(&p.value)),
                };
            }
            body += "\tcheck(form.Close())\n";
            "&body".into()
        }
    };
    imports.sort_unstable();
    let imports: String = imports.iter().map(|i| format!("\t\"{i}\"\n")).collect();
    let mut out = format!("package main\n\nimport (\n{imports})\n\nfunc check(err error) {{\n\tif err != nil {{\n\t\tpanic(err)\n\t}}\n}}\n\nfunc main() {{\n{body}");
    let _ = write!(
        out,
        "\trequest, err := http.NewRequest({}, {}, {reader})\n\tcheck(err)\n",
        q(&p.method),
        q(&p.url)
    );
    for (k, v) in &p.headers {
        let _ = writeln!(out, "\trequest.Header.Add({}, {})", q(k), q(v));
    }
    if matches!(p.content, Content::Form(_)) {
        out += "\trequest.Header.Set(\"Content-Type\", form.FormDataContentType())\n";
    }
    out + "\tresponse, err := http.DefaultClient.Do(request)\n\tcheck(err)\n\tdefer response.Body.Close()\n\tanswer, err := io.ReadAll(response.Body)\n\tcheck(err)\n\tfmt.Println(response.StatusCode, string(answer))\n}\n"
}

fn csharp(p: &Plan) -> String {
    let q = quote;
    let mut out =
        String::from("using System.Net.Http.Headers;\n\nusing var client = new HttpClient();\n");
    let _ = writeln!(
        out,
        "using var request = new HttpRequestMessage(new HttpMethod({}), {});",
        q(&p.method),
        q(&p.url)
    );
    match &p.content {
        Content::None => {}
        Content::Text(t) => {
            let _ = writeln!(
                out,
                "request.Content = new ByteArrayContent(System.Text.Encoding.UTF8.GetBytes({}));",
                q(t)
            );
        }
        Content::File(path) => {
            let _ = writeln!(
                out,
                "request.Content = new StreamContent(File.OpenRead({}));",
                q(path)
            );
        }
        Content::Form(parts) => {
            out += "var form = new MultipartFormDataContent();\n";
            for p in parts {
                let _ = match p.is_file {
                    true => writeln!(
                        out,
                        "form.Add(new StreamContent(File.OpenRead({})), {}, {});",
                        q(&p.value),
                        q(&p.name),
                        q(&p.file_name)
                    ),
                    false => writeln!(
                        out,
                        "form.Add(new StringContent({}), {});",
                        q(&p.value),
                        q(&p.name)
                    ),
                };
            }
            out += "request.Content = form;\n";
        }
    }
    for (k, v) in &p.headers {
        // .NET keeps headers that describe the body apart from the others.
        let owner = match k.to_lowercase().starts_with("content-") {
            true if matches!(p.content, Content::None) => continue,
            true => "request.Content.Headers",
            false => "request.Headers",
        };
        let _ = writeln!(out, "{owner}.TryAddWithoutValidation({}, {});", q(k), q(v));
    }
    out + "using var response = await client.SendAsync(request);\nConsole.WriteLine($\"{(int)response.StatusCode} {await response.Content.ReadAsStringAsync()}\");\n"
}

fn php_curl(p: &Plan) -> String {
    let q = php;
    let mut out = String::from("<?php\n");
    let _ = write!(out, "$curl = curl_init({});\ncurl_setopt_array($curl, [\n    CURLOPT_CUSTOMREQUEST => {},\n    CURLOPT_RETURNTRANSFER => true,\n", q(&p.url), q(&p.method));
    if !p.headers.is_empty() {
        out += "    CURLOPT_HTTPHEADER => [\n";
        for (k, v) in &p.headers {
            let _ = writeln!(out, "        {},", q(&format!("{k}: {v}")));
        }
        out += "    ],\n";
    }
    match &p.content {
        Content::None => {}
        Content::Text(t) => {
            let _ = writeln!(out, "    CURLOPT_POSTFIELDS => {},", q(t));
        }
        Content::File(path) => {
            let _ = writeln!(
                out,
                "    CURLOPT_POSTFIELDS => file_get_contents({}),",
                q(path)
            );
        }
        Content::Form(parts) => {
            out += "    CURLOPT_POSTFIELDS => [\n";
            for p in parts {
                let kind = p
                    .content_type
                    .as_deref()
                    .unwrap_or("application/octet-stream");
                let _ = match p.is_file {
                    true => writeln!(
                        out,
                        "        {} => new CURLFile({}, {}, {}),",
                        q(&p.name),
                        q(&p.value),
                        q(kind),
                        q(&p.file_name)
                    ),
                    false => writeln!(out, "        {} => {},", q(&p.name), q(&p.value)),
                };
            }
            out += "    ],\n";
        }
    }
    out + "]);\n$body = curl_exec($curl);\necho curl_getinfo($curl, CURLINFO_RESPONSE_CODE), ' ', $body, PHP_EOL;\n"
}

fn power_shell(p: &Plan) -> String {
    let q = powershell;
    let mut out = String::new();
    let mut arguments = String::new();
    let kind = p
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if let Some((_, v)) = kind {
        let _ = write!(arguments, " -ContentType {}", q(v));
    }
    out += "$headers = @{\n";
    for (k, v) in p
        .headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("content-type"))
    {
        let _ = writeln!(out, "    {} = {}", q(k), q(v));
    }
    out += "}\n";
    match &p.content {
        Content::None => {}
        Content::Text(t) => {
            let _ = writeln!(out, "$body = [Text.Encoding]::UTF8.GetBytes({})", q(t));
            arguments += " -Body $body";
        }
        Content::File(path) => {
            let _ = write!(arguments, " -InFile {}", q(path));
        }
        Content::Form(parts) => {
            out += "$form = @{\n";
            for p in parts {
                let _ = match p.is_file {
                    true => writeln!(
                        out,
                        "    {} = Get-Item -LiteralPath {}",
                        q(&p.name),
                        q(&p.value)
                    ),
                    false => writeln!(out, "    {} = {}", q(&p.name), q(&p.value)),
                };
            }
            out += "}\n";
            arguments += " -Form $form";
        }
    }
    let _ = writeln!(out, "$response = Invoke-WebRequest -Uri {} -CustomMethod {} -Headers $headers -SkipHeaderValidation -SkipHttpErrorCheck{arguments}", q(&p.url), q(&p.method));
    out + "\"$($response.StatusCode) $($response.Content)\"\n"
}
