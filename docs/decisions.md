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

- NTLM logins use their own connection, so later requests are not logged in by accident.
- A variable that is switched off stays off, even when a script sets it.
- HTTP/1.1 is the default, as in Newman. DNS is the system's.
- Digest uses `auth` when a server offers `auth,auth-int`.
- A client certificate goes only to the hosts it is set for, also after a redirect. PFX files with a passphrase work on the command line, not yet in the window.
- Not supported: SOCKS proxies, encrypted PEM keys.

## Scripts

- One script context is reused during a run, as in Newman, and in the window by requests of the same collection. The plan asks for a new one per script, which costs about 170 ms each time. Different collections, and requests outside of collections, never share one.
- More lenient than Newman: `const _ = require('lodash')` and `await` at the top level work.
- Missing: `Intl`, `crypto.subtle` except `digest`, `pm.execution.runRequest`, datasets, `pm.require`.

## Secrets

- Collections may come from anyone, so each one needs permission before `{{vault:name}}` or `pm.vault` works.
- In the window, a request may only send files that the user approved for its collection. The command line reads any file, as Newman does, unless `--no-insecure-file-read` is given.
- In the window, `pm.cookies.jar()` works only for domains listed in the settings. `pm.cookies` always shows the cookies of the current request.
- OAuth tokens belong to one collection. Another collection with the same settings has to log in itself.
- Unlike Newman, a redirect to another host does not get a typed `Cookie` header, and `Referer` never contains a password.
- Vault values and secret environment values are hidden in the console. Values shorter than four characters are not.
- History keeps requests as they were typed. OAuth tokens and history are in the database without encryption.
- OAuth tokens are never written into a collection. The login page must be http or https and the answer comes to 127.0.0.1.
- Values that scripts set stay on this computer and are not exported.

## Unix sockets

- `http://unix:SOCKET:PATH` works in every request, as in Newman, and sends `Host: localhost` like curl. Newman sends the socket path there, which some servers refuse. Windows has no support for it.
- A socket such as Docker's can control the whole computer. In the window, each collection therefore needs the user's approval for each socket, as for files. Scripts and logins only reach approved ones. No server can redirect a request to another socket.

## Folders in the v3 format

- Postman does not document the format completely. Harkara follows what `postman collection migrate` 1.104.0 writes, and `postman collection lint` finds nothing in the test collections that Harkara writes. The files in `tests/golden/v3` come from that program. CI does not run it.
- The format cannot hold values of secrets, disabled scripts and bodies, descriptions of variables, variables of folders, settings of collections, and response times of examples. Harkara names them when it writes. They stay on this computer.
- Postman's program turns disabled scripts on while it converts. Harkara leaves them out.
- GraphQL requests become HTTP requests with a GraphQL body. gRPC, WebSocket and other kinds are not shown, and their files are never touched.
- The database stays the working copy. Both sides are compared file by file with the state after the last sync. Files that changed on both sides wait for a decision. Only files whose request changed are written, but such a file loses its comments.
- Nothing is synced while Git holds its lock, when the folder is missing or empty, or while a file is not valid YAML.
- Environments of a repository are imported once and not kept in step. Links inside a folder are ignored.
- An open tab of a collection or folder does not notice when its auth or scripts change on disk.

## Packages for `pm.require`

- The sandbox takes finished CommonJS scripts, so a package and the files it uses become one script. Sucrase 3.35.1, itself in QuickJS, converts ES modules.
- Names are read from the text of the script before it starts, as in Postman. A name that is put together at run time is not found.
- Dependencies get the version that npm would choose on the day of the first use, and the finished script is kept. Another computer may get newer dependencies.
- Checksums of the registry are compared. Install scripts never run. TLS is always verified and client certificates are not sent.
- A package sees its own `globalThis`, and no `pm`.
- Values that an ES module changes later, and `import` cycles, follow the rules of CommonJS.

## GraphQL schemas

- "Load schema" sends the introspection query with the address, auth, headers and pre-request scripts of the open request. Tests do not run.
- The schema lives as long as the tab. Schema files cannot be imported.
- "Use" adds an operation with all arguments as variables. Existing variables are not changed.

## Tools in the window

- The menu of a collection starts a mock server or load test and writes documentation. "Capture" is at the bottom. Each runs in a tab, and closing the tab stops it.
- Captured requests become a new collection when the capture stops. Quitting the app during a capture loses them.
- Load tests in the window have no data file. Both tools take the variables as they are at the start.

## HTTP/3

- HTTP/3 uses `quinn` and `h3`, which is still at version 0.0.x. It is only used when a request asks for it (`protocolVersion: http3`, unknown to Postman) and never falls back to HTTP/2. "Automatic" chooses between HTTP/1.1 and HTTP/2.
- It does not work through proxies. A server that does not answer is given up after 10 seconds.

## Releases

- `packaging/macos.sh` was run and its result opened. The "Release" workflow built the Linux and Windows installers, but nobody has installed them yet.
- Signing needs certificates of the owner: `MACOS_IDENTITY` and `NOTARY_PROFILE` for macOS, and a code signing certificate for Windows.
- Automatic updates need a place for the files and a signing key that only the owner has, so there are none. An updater without both would be a way in for attackers.
- Crashes are noted on this computer only: version, system, place in the code and call stack, without the message, which may contain data.

## Connection tabs

- WebSocket, Socket.IO, MQTT and gRPC open in tabs of their own. They are kept with the open tabs, not in collections, because the v2.1 format has no place for them. An MQTT password typed there is stored as plain text in the local database.

## Previews

- HTML previews and `pm.visualizer` use the web view of the system through `wry`, on macOS and Windows. It is created when the preview opens and removed as soon as it leaves the screen. On Linux, `wry` cannot show a page inside a GPUI window, so there is no preview.
- Scripts of HTML responses never run. Visualizer pages run scripts and may load libraries from the web, but have an origin of their own, no storage and no way to reach the app, files or other addresses.
- The web view loads images and styles itself, so proxy and certificate settings of Harkara do not apply to them.
- Visualizer templates are filled by Handlebars 4.7.8, inside that page.

## Other protocols

- MQTT is version 3.1.1 and written here instead of using `rumqttc`, which cannot use our proxy and client certificates and depends on an old certificate library. It sends with QoS 0 or 1 and receives any.
- gRPC uses `h2` directly instead of `tonic`, for the same reason. Compressed messages are not supported.
- Schemas from server reflection are repaired when the server forgets to list imports, as the Node.js library does.
- Socket.IO works over WebSocket only and supports servers of version 3 and 4. It reports binary attachments, but does not put them into their message.
- WebSocket compression is not offered to the server.

## Limits

- JSON that is nested so deeply that indenting would fill the memory is shown as it is.
- Variables that contain themselves stop growing at 64 MB. They are not reported as a cycle.
- A script is stopped when it writes more than 32 MB to the console without a pause.

## Known problems

From a review of the whole code, not fixed yet:

- Digest with `algorithm=md5` in lowercase is refused.
- Cookies for a public suffix such as `co.uk` are accepted.
- One Postman v1 collection makes the import of a whole data dump fail.
- WSDL types that contain themselves produce very large samples.
- JSON reports contain full URLs, with any API keys in them.
- Names in a collection can send control sequences to the terminal.
- Renaming a variable drops its description and type.
- Exporting an environment warns about secrets only after the file is written.
- One unreadable cookie discards all stored cookies.
- Requests that run at the same time may each refresh the same OAuth token.

## Command line

- Reports leave out request headers and bodies, because they often hold credentials.
- Newman options that are missing: cookie jar files, `--export-collection`, `--verbose`, URLs as collection input.
- `load` counts a missing response or a status of 400 or more as an error. Failed tests are counted separately.
- `docs` hides values whose name looks like a credential, unless they are variables. It cannot recognize credentials in raw bodies or examples.
- `mock` and `capture` listen on 127.0.0.1 only.
- `capture` creates its own certificate authority. Its key stays on the computer, readable by the user only. Harkara never installs the certificate; the user decides which program trusts it.
- `capture` does not record WebSocket connections, and hands responses on only when they are complete, so endless event streams do not work through it. Bodies that are not text are left out of the collection.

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

- Release: signed installers, automatic updates, sending crash reports.
- Window: multiple selection, renaming in place, `{{$dynamic}}` variables in suggestions, passphrases of PFX files.
- Scripts: `pm.message` for gRPC and WebSocket.
- Connections: SOCKS proxies.
- Command: cookie jar files, `--export-collection`, `--verbose`, and collections from a URL.
