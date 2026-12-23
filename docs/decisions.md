# Decisions

What was decided where `plan.md` left room or did not hold up, and what it costs.

## Phase 0

| Question | Decision | Why |
|---|---|---|
| Window toolkit | GPUI with `gpui-kit` | The spike worked on macOS. Windows and Linux are untested, so Tauri stays the fallback |
| HTTP client | Our own HTTP/1.1 writer and reader, `h2` for HTTP/2 | hyper changes the case and order of headers, and hides phase times |
| TLS | rustls with aws-lc-rs | No OpenSSL backend yet, so servers that need TLS 1.0 or 1.1 fail |
| Scripts | Postman's own sandbox bundle in QuickJS | Same `pm` behavior as Newman |
| Collections | JSON values with typed views | Unknown fields survive import and export |

## Requests

- HTTP/1.1 is the default, as in Newman. DNS is the system's.
- Digest uses `auth` when a server offers `auth,auth-int`.
- A client certificate goes only to the hosts it is set for, also after a redirect. PFX files with a passphrase work on the command line, not yet in the window.
- Not supported: SOCKS proxies, encrypted PEM keys.

## Scripts

- One script context is reused during a run, as in Newman.
- More lenient than Newman: `const _ = require('lodash')` and `await` at the top level work.
- Missing: `Intl`, `crypto.subtle` except `digest`, `pm.execution.runRequest`, datasets, `pm.require`.

## Secrets

- Collections may come from anyone, so each one needs permission before `{{vault:name}}` or `pm.vault` works.
- Vault values and secret environment values are hidden in the console. Values shorter than four characters are not.
- History keeps requests as they were typed. OAuth tokens and history are in the database without encryption.
- OAuth tokens are never written into a collection. The login page must be http or https and the answer comes to 127.0.0.1.
- Values that scripts set stay on this computer and are not exported.

## Command line

- Reports leave out request headers and bodies, because they often hold credentials.
- Newman options that are missing: cookie jar files, `--export-collection`, `--verbose`, URLs as collection input.
- `load` counts a missing response or a status of 400 or more as an error. Failed tests are counted separately.
- `mock` listens on 127.0.0.1 only.

## Import and code generation

- OpenAPI: folders come from the first tag, only the first server is used, and references to other files are reported.
- Insomnia template tags and scripts are reported, not converted. Postman v1 is not supported.
- Generated Go, PHP, C# and PowerShell code has never been run. Tests run the cURL, JavaScript, Python, Ruby and Java output where those tools are installed.

## Performance

`cargo run --release -p harkara-desk --example budgets` measures the budgets that need no window and fails when one is
missed. On a Mac with Apple silicon: importing 5,000 requests took 73 ms, a request with everything around it 0.23 ms,
a simple `pm.test` 1.8 ms more. It checks fixed limits, not the 10% regression rule of the plan. Tab switching and frame
times have not been measured.

## Not built yet

- Phase 5: visualizer and HTML preview.
- Phase 6: capture proxy. Mock server, load tests and documentation have no window.
- Phase 7: WebSocket, Socket.IO, SSE, gRPC, MQTT, Unix sockets, HTTP/3, GraphQL explorer.
- Phase 8: v3 YAML, git workspaces, `pm.require`.
- Release: installers, signing, updates, crash reports, benchmarks in CI.
- Window: drag and drop, multiple selection, cookie manager, side-by-side layout.
