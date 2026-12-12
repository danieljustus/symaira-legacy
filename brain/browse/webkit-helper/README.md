# symbrowse-webkit-helper

Offscreen `WKWebView` host for the symbrowse daemon — the prototype of issue
#1561. One process, one web view, one UNIX socket, no window on the desktop, no
Safari session, no `safaridriver`.

Design, measurements and the recommendation live in
[`../docs/webkit-helper-spike.md`](../docs/webkit-helper-spike.md). This file
only covers building and driving it.

## Build

```sh
swift build -c release
# .build/release/symbrowse-webkit-helper
```

Swift 6.x, macOS 15+. The package has no dependencies, so there is nothing to
resolve and `Package.resolved` does not exist.

## Run

```sh
symbrowse-webkit-helper --socket /tmp/symbrowse-webkit-helper.sock
```

Optional: `--width` (default 1440), `--height` (900), `--timeout-ms` (30000),
`--safari-app` (`/Applications/Safari.app`), `--user-agent` (override the
derived Safari user agent).

The socket path must fit into `sockaddr_un.sun_path` (103 bytes); the helper
refuses a longer one. The helper prints `helper: ready …` on **stderr** — stdout
stays empty, so nothing but protocol can be mistaken for output — exits on
client disconnect, on `shutdown`, and when it cannot bind or initialise WebKit
(exit codes 2/3/4).

## Protocol

Line-delimited JSON over the socket: one request object per line, one response
object per line. Requests: `{"id": 1, "cmd": "navigate", "url": "…",
"timeout_ms": 20000}`. Responses: `{"id": 1, "ok": true, "result": {…}}` or
`{"id": 1, "ok": false, "error": {"code": "navigation_timeout", "message": "…"}}`.

| `cmd` | Fields | `result` |
|---|---|---|
| `info` | — | version, user agents, viewport, window placement, data store |
| `navigate` | `url`, `timeout_ms` | `url`, `title`, `ready_state`, `visibility`, `status` |
| `evaluate` | `script` | `value`; the script is an async function body, so it returns with `return` |
| `cookies.get` / `cookies.set` | `cookies[]` for `set` | `cookies[]` / `stored` |
| `screenshot` | `path` (absolute) | `path`, `bytes`, `width`, `height` |
| `inject_document_start` | `user_script` | `installed` |
| `ping` / `shutdown` | — | `pong` / process exits |

Clients exist in two places: `crates/symbrowse-engine-safari/src/webkit_helper.rs`
(Rust, daemon side) and `port/bench/webkit_helper_driver.py` (harness side).
