# Implementation Plan: A Postman-Compatible API Client in Rust

**Working title:** Relay (placeholder)
**Date:** 23 December 2026
**Targets:** Windows, macOS, Linux
**Priorities, in order:** performance, functional parity with Postman, collection compatibility, familiar UI

---

## 1. Summary

Build a native desktop API client with no Electron, no account and no AI features. The UI is drawn on the GPU with **GPUI**. The request engine uses **hyper**, and scripts run in an embedded **QuickJS** engine that implements Postman's `pm.*` API. One engine crate powers both the desktop app and a command-line runner.

| Decision | Choice | Main reason |
|---|---|---|
| UI | GPUI through `gpui-kit` 1.x | Native rendering, virtualized tables, built-in code editor |
| HTTP engine | `hyper` 1.x with our own connector | Exact timings and connection control, which `reqwest` hides |
| Scripts | QuickJS-NG through `rquickjs` | Small, embeddable, has memory limits and interrupts |
| Storage | SQLite in WAL mode, plus files for large bodies | Fast startup, crash safe, searchable |
| Collection formats | v2.1 JSON first, v3 YAML later | v2.1 is what Postman exports today |
| Correctness check | Run the same collections in Newman and compare | Turns "same as Postman" into a test |

The two hardest parts are **script compatibility** and **request fidelity**, not the UI. The phases below tackle those early.

---

## 2. Scope

"All the features of Postman" includes many that depend on Postman's cloud. This table sets what the project will build.

### 2.1 Included

| Area | Features |
|---|---|
| Requests | All HTTP methods and custom methods, params, path variables, headers, cookies, per-request settings |
| Bodies | none, form-data, x-www-form-urlencoded, raw, binary, GraphQL |
| Protocols | HTTP/1.1, HTTP/2, HTTP/3, GraphQL, WebSocket, Socket.IO, SSE, gRPC, SOAP, MQTT, Unix sockets |
| Auth | API key, Bearer, Basic, Digest, JWT, OAuth 1.0, OAuth 2.0, Hawk, AWS Signature, NTLM, Akamai EdgeGrid, ASAP |
| Organization | Workspaces, collections, nested folders, saved examples, history, tabs, search |
| Variables | Global, collection, environment, data and local scopes, dynamic variables, vault secrets |
| Scripts | Pre-request and post-response scripts at collection, folder and request level |
| Running | Collection runner, CSV/JSON data files, performance tests, CLI for CI |
| Response | Pretty, raw, preview, visualizer, headers, cookies, timing, test results, save response |
| Tools | Console, code generation, cookie manager, proxy capture, certificates, local mock server, documentation preview |
| Import | Postman collections, environments, globals and data dumps, cURL, OpenAPI, HAR, WSDL, Insomnia |
| Export | Postman v2.1 collections, environments, globals, cURL |

### 2.2 Cloud features replaced by local ones

| Postman | Replacement |
|---|---|
| Cloud mock servers | Mock server on `localhost`, served from saved examples |
| Monitors | CLI run from cron, Task Scheduler or CI |
| Cloud sync and team workspaces | Git folder workspaces (Phase 8) |
| Published documentation | Static HTML or Markdown export |

### 2.3 Excluded

- **AI:** Agent Mode, AI requests, MCP requests and AI-generated tests or docs.
- **Hosted platform:** public API network, governance, SSO/SCIM, Insights, billing.
- **Deferred:** Flows (a visual programming product in its own right), Kafka (needs a heavy C dependency), SDK generation.

### 2.4 UI and branding

Match Postman's **layout and workflow**: sidebar, tabs, request builder on top, response below, and the same shortcuts. Muscle memory should carry over.

Do not copy its name, logo, icons, illustrations or exact visual styling. That matters most if the app is published or sold, because those elements can be protected. Use an open icon set such as Lucide and your own color theme. Get legal advice before a commercial release.

---

## 3. Performance budgets

These are targets to enforce in CI, not measurements. Record Postman's numbers on the same machine in Phase 0 for comparison.

| Metric | Budget |
|---|---|
| Cold start to usable window | under 500 ms |
| Idle memory, 1 workspace and 10 tabs | under 150 MB |
| Engine overhead per request, excluding network | under 2 ms |
| Script overhead, simple `pm.test` | under 10 ms |
| Tab switch | under 16 ms |
| Import a 5,000-request collection | under 2 s |
| Open a 50 MB JSON response | first screen under 300 ms, no UI freeze |
| Search in a 50 MB response | under 500 ms |
| Scrolling | no frame over 16 ms |
| Installer size | under 50 MB |

**Rules that protect these numbers**

1. The UI thread never does network, disk, parsing or script work.
2. Every long list is virtualized: sidebar, history, headers, console, response.
3. Large bodies are streamed and never copied into UI state.
4. Collections load as a light tree. Request details load when a tab opens.
5. Performance benchmarks run on every merge, and a regression above 10% fails the build.

---

## 4. Technology choices

### 4.1 UI: GPUI, with Tauri as the fallback

| Option | Strength | Weakness |
|---|---|---|
| **GPUI + gpui-kit** | Native speed, editor rated for 200K lines, data tables, dock layout, Apache-2.0 | Younger ecosystem, web content needs a separate webview |
| Tauri 2 + web UI | Mature packaging, Monaco/CodeMirror, fastest to build | Webview memory, IPC cost on large responses, UI differs by OS |
| Iced / Slint / egui | Pure Rust | You would build the code editor yourself |

GPUI fits because performance is the first priority and `gpui-kit` already supplies the editor, table and tabs. Confirm this with the Phase 0 spike. If it fails, switch to Tauri; the engine crates stay unchanged.

HTML preview and the visualizer need a real browser engine. Create a `wry` webview only when one of those tabs opens, and destroy it on close.

### 4.2 HTTP: hyper instead of reqwest

`reqwest` is convenient but does not give per-phase timings, and it hides connection details. The engine needs:

- separate DNS, TCP, TLS, first-byte and download times
- raw request and response headers for the console
- every redirect hop recorded
- client certificates chosen by host
- a proxy, TLS setting and HTTP version chosen per request

Known problems to solve early:

| Problem | Plan |
|---|---|
| hyper normalizes outgoing header names, while Postman sends them as typed | Test in Phase 0. If needed, write a small HTTP/1.1 request serializer |
| The `url` crate rewrites paths and escapes | Write our own URL parser and encoder, tested against Postman's |
| `rustls` has no TLS 1.0/1.1 | Offer OpenSSL as an optional backend for legacy servers |
| Malformed server responses | Show the raw bytes and a clear error |

### 4.3 Scripts: QuickJS

- `rquickjs` provides memory limits and an interrupt handler, so a script stuck in a loop can be stopped.
- Put it behind a `ScriptEngine` trait so V8 can be added later if heavy scripts prove slow.
- Bundle the libraries Postman exposes: `ajv`, `chai`, `cheerio`, `csv-parse`, `lodash`, `moment`, `postman-collection`, `uuid`, `xml2js`.
- Also bundle `crypto-js`, `tv4`, `atob` and `btoa`. Postman has dropped support for them, but many existing collections still use them.
- Load each library only on first `require`, from precompiled bytecode.

### 4.4 Main crates

| Purpose | Crate |
|---|---|
| Async runtime | `tokio` |
| HTTP | `hyper`, `hyper-util`, `h2`, `quinn` + `h3` |
| TLS | `rustls`, `rustls-platform-verifier`, optional `openssl` |
| DNS | `hickory-resolver` |
| Decompression | `async-compression` (gzip, deflate, brotli, zstd) |
| WebSocket | `tokio-tungstenite` |
| gRPC | `tonic`, `prost-reflect`, `protox` |
| MQTT | `rumqttc` |
| JSON / YAML / XML | `serde_json`, a maintained serde YAML crate, `quick-xml` |
| Storage | `rusqlite` (bundled SQLite) |
| Secrets | `keyring`, `aes-gcm`, `zeroize` |
| JSONPath | `serde_json_path` |
| Mock server and proxy | `hyper`, `rcgen` |
| CLI | `clap` |
| Histograms | `hdrhistogram` |
| Tests | `insta`, `proptest`, `criterion`, `cargo-fuzz` |

Pin versions in the workspace `Cargo.toml`, and run `cargo-deny` for licenses and advisories.

### 4.5 Reuse Postman's open source work

Postman publishes several core libraries under Apache-2.0, including `postman-runtime`, `newman`, `postman-collection` and `postman-code-generators`. Use them in two ways:

1. **As a reference:** compare results with Newman automatically (section 11).
2. **As a dependency:** run the JavaScript code generators inside QuickJS. That gives 20+ languages without rewriting them.

Check each repository's license and keep its notices. The license does not grant use of the Postman name or logo.

---

## 5. Architecture

```
┌──────────────────────────┐   ┌──────────────────┐
│ relay-app (GPUI)         │   │ relay-cli        │
└────────────┬─────────────┘   └────────┬─────────┘
             │ commands / events        │
┌────────────▼──────────────────────────▼─────────┐
│ relay-engine: resolve → script → auth → send    │
├──────────┬──────────┬───────────┬───────────────┤
│ relay-   │ relay-   │ relay-    │ relay-        │
│ http     │ script   │ auth      │ protocols     │
├──────────┴──────────┴───────────┴───────────────┤
│ relay-model · relay-vars · relay-formats        │
├─────────────────────────────────────────────────┤
│ relay-store: SQLite · body files · vault        │
└─────────────────────────────────────────────────┘
```

### 5.1 Workspace layout

```
relay/
├── Cargo.toml
├── crates/
│   ├── relay-model/       # core types, no I/O
│   ├── relay-vars/        # scopes, {{variables}}, dynamic values
│   ├── relay-formats/     # postman v2.0/2.1/3, curl, openapi, har, insomnia
│   ├── relay-http/        # connector, pool, TLS, proxy, timing, cookies
│   ├── relay-auth/        # one module per auth type
│   ├── relay-script/      # QuickJS host and pm API
│   ├── relay-protocols/   # websocket, socket.io, sse, grpc, mqtt
│   ├── relay-engine/      # request pipeline, runner, load tests
│   ├── relay-store/       # SQLite, body files, vault
│   ├── relay-mock/        # local mock server and capture proxy
│   ├── relay-cli/
│   └── relay-app/         # GPUI
├── js/                    # pm bootstrap and bundled libraries
├── tests/
│   ├── corpus/            # real collections
│   ├── conformance/       # Newman comparison
│   └── echo-server/
└── benches/
```

**Dependency rule:** only `relay-app` may import GPUI. CI enforces it.

### 5.2 Threads

| Thread | Work |
|---|---|
| Main | GPUI rendering and input |
| Tokio pool | Network |
| Script workers | One QuickJS runtime each, because a runtime is not shared across threads |
| Database writer | One thread, batched writes |
| Blocking pool | JSON formatting, imports, search |

The UI sends `Command` values and receives `Event` values over channels. Progress events are merged to at most one per frame.

### 5.3 Request pipeline

1. Take a snapshot of the request, its parents and the variables.
2. Run pre-request scripts: collection, then folder, then request.
3. Resolve variables.
4. Resolve inherited auth and sign the request.
5. Build the body and automatic headers.
6. Attach cookies.
7. Connect or reuse a connection, then send.
8. Handle redirects and auth challenges (Digest, NTLM).
9. Stream, decompress and store the body.
10. Run post-response scripts in the same order as step 2.
11. Save cookies, variable changes and history, then notify the UI.

A cancellation token is passed through every step.

### 5.4 Large responses

- Keep bodies up to 8 MB in memory. Above that, write to a temporary file and memory-map it.
- Build a line index in the background and show the first screen immediately.
- Format JSON as a stream, so a single-line 50 MB file does not block anything.
- Use the full code editor for small bodies and a read-only virtual viewer for large ones.
- Turn off syntax highlighting outside the visible range.

---

## 6. Collection import and export

This is a core requirement, so it gets its own crate and test suite.

### 6.1 What Postman uses now

- **v2.1 JSON** is the format produced by Postman's collection export. It is the first target.
- **v3 YAML** arrived with Postman v12 and is used by its Git workflow. Each request is a `*.request.yaml` file, with scripts and examples in a sibling `.resources` folder and metadata in `definition.yaml`.
- Newman runs v2.1 but not v3.

### 6.2 Compatibility contract

1. Any valid v2.0 or v2.1 collection imports without error.
2. Import followed by export gives **semantically equal JSON** for v2.1 input.
3. Unknown fields are preserved, including ones Postman adds later.
4. Exported files import into Postman and run in Newman.
5. Anything that cannot be represented is listed in a report. Nothing is dropped silently.

### 6.3 Lossless model

Type only the fields the app uses, and keep the rest in a flattened map. This pattern was compiled and checked with a small sample collection containing unknown fields; the round trip was equal.

```rust
type Extra = serde_json::Map<String, serde_json::Value>;

#[derive(Serialize, Deserialize)]
struct Collection {
    info: Value,
    item: Vec<Node>,
    #[serde(flatten)]
    extra: Extra,           // event, auth, variable, future fields
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Node {
    Folder(Folder),         // has "item"
    Request(Box<RequestItem>),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Url {
    Raw(String),            // "https://..."
    Parts(Map<String, Value>),
}
```

Enable the `preserve_order` feature of `serde_json` to keep key order.

### 6.4 Variations the parser must accept

| Field | Forms |
|---|---|
| `request` | Object, or a plain URL string |
| `url` | Object, or string |
| `description` | String, object with `content` and `type`, or null |
| `script.exec` | Array of lines, or one string |
| `header` | Array of objects, or a string |
| `auth.<type>` | Array of key/value entries (v2.1), or object (v2.0) |
| `body.mode` | `raw`, `urlencoded`, `formdata`, `file`, `graphql` |
| Form file `src` | String, array, or null |
| Missing or null | `name`, `response`, `event`, `method` |

Also preserve `protocolProfileBehavior`, `disabled` flags, saved examples with `originalRequest`, and `_postman_id`.

### 6.5 Environments and globals

Read and write Postman's JSON: `id`, `name`, `values[]` with `key`, `value`, `type` and `enabled`, plus `_postman_variable_scope`.

Keep a **shared value** and a **local value** for each variable. Only shared values are exported by default. Warn before exporting anything marked secret.

### 6.6 Other formats

| Format | Approach |
|---|---|
| cURL | Own parser covering bash, PowerShell and cmd quoting |
| OpenAPI 3.x / Swagger 2.0 | Parse, resolve `$ref`, build folders by tag or path |
| HAR 1.2 | Direct mapping |
| Insomnia v4/v5 | Direct mapping, with template tags reported |
| WSDL | One request per operation |
| Postman data dump | Import all collections and environments at once |

### 6.7 v3 YAML

Build this after v2.1 is stable. Postman documents the file layout, but the documentation page does not list every field, and a community report says no public schema could be found. So:

1. Convert the test corpus with `postman collection migrate`.
2. Derive the field mapping from the results.
3. Validate our output with `postman collection lint` in CI.
4. Mark the feature experimental until it is stable.

### 6.8 Non-HTTP requests

Postman's docs do not say how gRPC, WebSocket or MQTT requests behave in v2.1 export. Test this with real exports. If they are unsupported, export HTTP items as v2.1, save the others in a separate native file, and list them in the export report.

---

## 7. Variables and scripts

### 7.1 Variable resolution

Highest priority first: **local → data → environment → collection → global**.

- Support nested variables such as `{{base_{{env}}}}`, with a depth limit and cycle detection.
- Leave unresolved variables as typed and highlight them in the UI.
- Implement dynamic variables (`{{$guid}}`, `{{$timestamp}}`, `{{$randomEmail}}` and the rest) from Postman's documented list.
- Show the value and its scope on hover.

### 7.2 `pm` API coverage

| Group | Members | Phase |
|---|---|---|
| Tests | `pm.test`, `pm.test.skip`, `pm.expect` | 3 |
| Data | `pm.request`, `pm.response`, `pm.info`, `pm.cookies` | 3 |
| Variables | `pm.variables`, `pm.environment`, `pm.collectionVariables`, `pm.globals`, `pm.iterationData` | 3 |
| Network | `pm.sendRequest`, callback and promise forms | 3 |
| Flow | `pm.execution.setNextRequest`, `skipRequest`, `runRequest`, `location` | 3–4 |
| Assertions | `pm.response.to.have.*`, `to.be.*`, `jsonSchema` | 3 |
| Vault | `pm.vault` with per-collection permission | 5 |
| Visualizer | `pm.visualizer.set` | 5 |
| Packages | `pm.require('npm:...')`, `pm.require('jsr:...')`, cached and version pinned | 8 |
| Streaming | `pm.message` for gRPC and WebSocket | 7 |
| Legacy | `postman.setEnvironmentVariable`, `tests[...]`, `responseBody` | 3 |
| Runtime | `console`, timers, `crypto.subtle`, `Buffer`, allowed Node modules | 3 |

### 7.3 Sandbox rules

- No file system or process access.
- Network only through `pm.sendRequest`, using the same proxy and certificate settings.
- Default limits: 128 MB memory and a configurable timeout.
- A new context for every script, so state does not leak between requests.
- Errors show the script name, line and column.

---

## 8. Storage and security

### 8.1 SQLite tables

`workspaces`, `collections`, `items`, `examples`, `environments`, `variables`, `history`, `cookies`, `tabs`, `runs`, `run_results`, `settings`, `certificates`

- Store tree fields (`id`, `parent_id`, `sort_key`, `name`, `method`) as columns and full request content as JSON. The sidebar then loads without parsing requests.
- Use fractional sort keys, so a drag and drop updates one row.
- Use FTS5 for global search.
- Autosave unsaved tabs, so a crash loses nothing.
- Limit history by age and size.
- Back up the database before every schema migration.

### 8.2 Security

- Vault secrets are encrypted with AES-256-GCM, and the key is held in the OS keychain.
- Secrets are masked in the UI, console and logs.
- Disabling TLS verification shows a visible warning on the request.
- Imported collections are untrusted. Scripts do not run until the user sends a request or starts a run.
- Preview webviews have no access to app functions or local files.
- No telemetry. The update check can be turned off.

---

## 9. UI plan

```
┌───────────────────────────────────────────────────────────────┐
│ Workspace ▾        Search (Ctrl+K)       Environment ▾   ⚙    │
├────────────┬──────────────────────────────────────────────────┤
│Collections │ [GET Users ×] [POST Login ●] [+]                 │
│Environments├──────────────────────────────────────────────────┤
│History     │ GET ▾ │ {{base}}/users?page=1          │ Send ▾  │
│Mocks       │ Params Auth Headers Body Scripts Settings        │
│            │ ┌──────────────────────────────────────────────┐ │
│▸ Billing   │ │ key / value / description table              │ │
│▾ Users     │ └──────────────────────────────────────────────┘ │
│  GET List  ├──────────────────────────────────────────────────┤
│  POST Add  │ Body Cookies Headers Tests    200 · 84ms · 12KB  │
│            │ Pretty Raw Preview Visualize      Search  Copy   │
├────────────┴──────────────────────────────────────────────────┤
│ Console     Cookies     Capture     Runner                    │
└───────────────────────────────────────────────────────────────┘
```

**Custom components**

| Component | Notes |
|---|---|
| Key-value table | Bulk edit, enable toggle, drag, paste many rows. Used in most tabs |
| Variable input | Colors `{{vars}}`, autocomplete, hover value |
| Collection tree | Virtualized, drag and drop, multi-select, inline rename |
| Response viewer | Section 5.4 |
| Timing popover | DNS, TCP, TLS, waiting, download |
| Command palette | Requests, collections and actions |

**Behaviour**

- URL and Params stay in sync in both directions, including while the user is typing an incomplete URL.
- Pasting a cURL command into the URL field fills the request.
- Horizontal and vertical split layouts, light and dark themes.
- Core shortcuts: `Ctrl/Cmd` + `Enter` send, `S` save, `T` new tab, `W` close tab, `K` search.
- Full keyboard navigation and screen reader labels.
- Test non-Latin text input, including Bangla, on all three systems.

---

## 10. Phases

Size is relative effort: S, M, L, XL. Estimate calendar time after Phase 1, when your own pace on this codebase is known.

### Phase 0: Prove the risky parts (S)

- [ ] GPUI window with tabs, an editor, a 10,000-row tree and a webview, on Windows, macOS and Linux
- [ ] 50 MB JSON file in the response viewer
- [ ] hyper request with phase timings and exact header casing
- [ ] `pm.test` running in QuickJS with `chai` and `postman-collection`
- [ ] Baseline measurements of Postman on the same machine

**Exit:** all five work, or a fallback is chosen: Tauri for UI, a custom HTTP/1.1 serializer, or V8 for scripts.

### Phase 1: Engine and formats (L)

- [ ] `relay-model`, `relay-vars`, `relay-store`
- [ ] v2.0/v2.1 import, v2.1 export, environments and globals
- [ ] HTTP/1.1 and HTTP/2, TLS, redirects, cookies, proxy, decompression, timing
- [ ] All body types
- [ ] No auth, API key, Bearer, Basic
- [ ] `relay send` CLI command
- [ ] Echo server and conformance harness

**Exit:** the whole corpus round-trips, and request bytes match Newman for all supported cases.

### Phase 2: Usable desktop app (XL)

- [ ] Main layout, tabs, sidebar, autosave
- [ ] Request builder and response viewer
- [ ] Environments, variable autocomplete, history, console
- [ ] Import and export screens with a report
- [ ] cURL paste and copy as cURL

**Exit:** you can use it instead of Postman for daily unscripted requests, within the section 3 budgets.

### Phase 3: Scripts and tests (L)

- [ ] `pm` API marked Phase 3 in section 7.2
- [ ] Bundled libraries and legacy API
- [ ] Script editor with autocomplete and snippets
- [ ] Test results tab

**Exit:** scripted corpus collections give the same assertion results as Newman.

### Phase 4: Runner and CLI (M)

- [ ] Collection runner with order, iterations, delay, data files and stop on failure
- [ ] `relay run` with Newman-style options
- [ ] Reporters: terminal, JSON, JUnit, HTML
- [ ] Correct exit codes, Docker image, GitHub Actions example

**Exit:** `relay run` replaces `newman run` in a real CI job.

### Phase 5: Auth, certificates and secrets (L)

- [ ] OAuth 2.0: authorization code, PKCE, client credentials, password, implicit, refresh, token manager
- [ ] OAuth 1.0, Digest, JWT, AWS Signature, Hawk, NTLM, EdgeGrid, ASAP
- [ ] Client certificates (PEM, PFX) and custom CA files
- [ ] Vault and `pm.vault`
- [ ] Visualizer and HTML preview

**OAuth note:** some collections use Postman's hosted callback URL. We cannot receive that callback in the system browser. Offer a `localhost` callback by default, and an in-app login window that detects the redirect.

**Exit:** each auth type passes against published test vectors or a real server.

**→ Release 1.0 here.** This covers what most Postman users do every day.

### Phase 6: Developer tools (L)

- [ ] Code generation
- [ ] OpenAPI, HAR, Insomnia and WSDL import
- [ ] Mock server with example matching, delays and Postman's `x-mock-*` headers
- [ ] Capture proxy with HTTPS support and a local certificate authority
- [ ] Performance tests: fixed, ramp-up, spike and peak profiles, with p50/p90/p95/p99
- [ ] Documentation export

### Phase 7: More protocols (L)

- [ ] GraphQL schema explorer and autocomplete
- [ ] WebSocket and Socket.IO
- [ ] Server-Sent Events
- [ ] gRPC: proto files, server reflection, all four streaming modes
- [ ] MQTT, Unix sockets, HTTP/3

Basic GraphQL requests already work from Phase 1.

### Phase 8: Git workspaces and extensions (M)

- [ ] v3 YAML read and write
- [ ] Folder workspaces with file watching and conflict handling
- [ ] `pm.require` for npm and JSR
- [ ] Kafka or Flows, only if users ask

### Release work, from Phase 2 onward

- [ ] Windows `.exe`/`.msi`, macOS `.dmg` (Intel and Apple Silicon), Linux `.deb` and AppImage
- [ ] Windows code signing, Apple signing and notarization
- [ ] Signed auto-update with rollback
- [ ] Opt-in crash reports with secrets removed

---

## 11. Testing

### 11.1 Newman comparison

For each corpus collection, run it in Newman and in Relay against the local echo server, then compare:

1. Method, path, headers and body bytes
2. Script results: names, pass or fail, and error text
3. Final variable values
4. Request order

Ignore only expected differences such as user agent, timestamps and random values, and list them in one reviewed file.

### 11.2 Other tests

| Type | Covers |
|---|---|
| Golden files | Every import and export format |
| Property tests | URL encoding, variable resolution, import/export round trip |
| Fuzzing | cURL, collection, YAML and URL parsers |
| Integration | Proxies, TLS versions, client certificates, slow and broken servers |
| UI | Send, save, import, tabs, drag and drop |
| Benchmarks | Every row in section 3 |
| Manual | Import our exports into the current Postman app before each release |

**Corpus:** at least 100 collections. Include public API collections, very large ones, script-heavy ones and hand-made edge cases. Remove credentials before committing any file.

---

## 12. Risks

| Risk | Impact | Response |
|---|---|---|
| Scripts behave differently from Postman | High | Use the real JavaScript libraries, compare with Newman, publish a compatibility list |
| GPUI has a blocking problem on one system | High | Phase 0 spike, UI kept separate, Tauri fallback |
| Header or URL differences break signed requests | High | Byte-level tests from Phase 1 |
| Scope is too large for the team | High | Release 1.0 after Phase 5, and add protocols on demand |
| Postman changes its formats | Medium | Preserve unknown fields, test with new Postman versions |
| v3 details are undocumented | Medium | Build it late and validate with Postman's own CLI |
| Heavy scripts are slow in QuickJS | Medium | Benchmark early, V8 behind the same trait |
| NTLM and old TLS edge cases | Low | OpenSSL option, test against real servers |

**Build or fork?** Yaak (MIT, Tauri, Rust and React) already covers REST, GraphQL, gRPC, WebSocket and SSE, and imports Postman collections. Study it before starting. Forking would get you a working app sooner. A new build makes sense if native rendering, deep `pm` compatibility and lossless export are the reasons for this project.

---

## 13. First tasks

1. Choose a name and check that it is free.
2. Create the Cargo workspace, CI for three systems, `clippy`, `rustfmt` and `cargo-deny`.
3. Run the five Phase 0 spikes and write down each decision.
4. Export 10 of your own Postman collections as the first corpus, with secrets removed.
5. Build `relay-model` and `relay-formats`, and get those files to round-trip.
6. Build the echo server and the Newman comparison.
7. Send the first request with `relay send`.

Do not start the full UI until step 7 works. The engine decides whether this project succeeds.

---

## 14. Definition of done for 1.0

- [ ] Every valid v2.1 collection in the corpus round-trips without loss
- [ ] Exported collections open in Postman and run in Newman
- [ ] Scripted corpus matches Newman, with every exception documented
- [ ] All performance budgets pass on the three systems
- [ ] All 12 auth types work
- [ ] `relay run` works in CI with JUnit output
- [ ] Works fully offline with no account
- [ ] Signed installers and auto-update work

---

## Sources

- [Postman collection schemas and v3 layout](https://learning.postman.com/latest-v-12/docs/use/use-collections/collections-schemas)
- [Postman data export](https://learning.postman.com/docs/getting-started/importing-and-exporting/exporting-data)
- [Postman CLI: import, migrate, lint](https://learning.postman.com/docs/postman-cli/postman-cli-collections/postman-collection-import)
- [Community report on the missing v3 schema](https://community.postman.com/t/feedback-on-v12-architectural-regressions/89475)
- [Postman sandbox API](https://learning.postman.com/docs/tests-and-scripts/write-scripts/postman-sandbox-reference/overview)
- [Sandbox libraries and `pm.require`](https://learning.postman.com/latest-v-12/docs/tests-and-scripts/write-scripts/postman-sandbox-reference/pm-require)
- [Postman authorization types](https://learning.postman.com/latest-v-12/docs/use/send-requests/authorization/authorization-types)
- [Postman open source projects](https://github.com/postmanlabs)
- [gpui-kit 1.0](https://github.com/longbridge/gpui-kit)
- [rquickjs](https://docs.rs/crate/rquickjs/latest)
- [Yaak](https://github.com/mountain-loop/yaak)

Items without a source, such as crate choices, the hyper and rustls notes, and performance budgets, are engineering judgement. Phase 0 exists to verify the ones that matter most.
