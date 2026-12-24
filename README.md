# Harkara

A native API client that reads and writes Postman collections. It works offline, needs no account and
sends no telemetry. It is written in Rust, with a desktop window and a command line tool that share one engine.

Harkara is not made by or connected with Postman.

## Download

Installers for macOS, Windows and Linux are on the [releases page](https://github.com/rahadulx1/harkara/releases).
They are not signed yet, so macOS and Windows warn before the first start.

## Build

Install [Rust](https://rustup.rs) (stable), then:

```sh
cargo build --release
target/release/harkara-desktop      # the window
target/release/harkara --help       # the command line tool
```

CI builds and tests it on macOS, Windows and Linux. The window has been used by hand on macOS on Apple silicon only.

## Command line

```sh
harkara send https://example.com/api -H 'Accept: application/json'
harkara run collection.json -e environment.json -r cli,junit
harkara load collection.json --help
harkara mock collection.json --help
harkara capture recorded.json
harkara connect wss://example.com/socket
harkara connect mqtt://localhost --subscribe 'sensors/#'
harkara grpc grpc://localhost:50051
harkara docs collection.json --help
harkara convert collection.json postman/collections/shop
```

Every command that takes a collection also takes a folder in Postman's v3 format. In the window, "Save to a folder" in
the menu of a collection, or "Open a folder" in the import dialog, keeps a collection in step with such a folder, for
example in a Git repository. This is experimental.

`run` follows Newman: the same exit codes and mostly the same options. Collections may be Postman v2.0 or v2.1,
OpenAPI, Insomnia, HAR or WSDL files. `docs/examples/github-actions.yml` shows a CI setup.

## Packages in scripts

`pm.require('npm:dayjs@1.11.13')` and `pm.require('jsr:@std/encoding@1.0.5')` load a package from the public registry the
first time and from this computer afterwards. Without a version, the one that is current at first use stays in use.
Packages that need Node modules such as `fs` or `crypto` do not work. `HARKARA_NPM_REGISTRY` and
`HARKARA_JSR_REGISTRY` choose other registries; logins are not supported.

## Where data is kept

| System | Folder |
|---|---|
| macOS | `~/Library/Application Support/Harkara` |
| Windows | `%APPDATA%\Harkara` |
| Linux | `~/.local/share/harkara` |

After a crash, the folder `crashes` has a note with the place in the code. It is never sent anywhere.
Set `HARKARA_DATA` to use another folder. Vault secrets are encrypted with a key from the system keychain.
**Everything else, including history, local variable values, cookies and OAuth tokens, is stored unencrypted.**

## Install

`packaging/macos.sh` builds a disk image for macOS and `packaging/linux.sh` a `.deb` file. The "Release" workflow also
builds an `.msi` for Windows. None of them is signed yet, so macOS and Windows warn about downloaded copies.

## Develop

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
scripts/check-layers.sh                                   # only harkara-app may use GPUI
(cd tests/conformance && npm ci && node compare.js)       # compares requests and results with Newman
```

| Crate | Purpose |
|---|---|
| `harkara-model` | Collections, kept as they were in the file |
| `harkara-formats` | Import, export, cURL, code generation, documentation |
| `harkara-vars` | Variables |
| `harkara-auth` | Request signing |
| `harkara-http` | HTTP client, cookies, TLS |
| `harkara-script` | Postman's script sandbox in QuickJS |
| `harkara-packages` | npm and JSR packages for `pm.require` |
| `harkara-engine` | Sending, running, OAuth 2.0, load tests |
| `harkara-store` | SQLite and the vault |
| `harkara-protocols` | WebSocket, Socket.IO, MQTT and gRPC |
| `harkara-mock` | Mock server and capture proxy |
| `harkara-cli` | The `harkara` command |
| `harkara-desk` | Desktop logic without a window |
| `harkara-app` | The window |

`plan.md` is the full plan; [docs/decisions.md](docs/decisions.md) lists decisions and known gaps.
