# WebKit helper spike — an own, invisible WebKit engine (issue #1561)

**Question.** Can a small signed Swift helper that hosts `WKWebView` — offscreen,
with its own data store, controlled over a local socket — give symbrowse a
parallel, invisible WebKit engine without automation markers?

**Answer.** Yes for the engine: a 261 KiB helper drives navigate, evaluate,
cookies and screenshot from the daemon side, exposes no automation flag, keeps
its own cookie store and never touches Safari, its automation slot or the
desktop. No for "clean" in every signal: two rows in the bot-detection probe
still report `leak`, one of which is a real `WKWebView` property
(`window.outerWidth/outerHeight` is `0`), the other a rule gap in our own
classifier. Both third-party libraries read the engine as clean: BotD
`bot: false` with all 18 detectors false, CreepJS `0% / 0% / 0%`.

Measured 2026-12-12 on macOS 27.2.1 (26B131), Safari 27.2
(WebKit `22625.2.8.11.9`), Swift 6.4.2 / Xcode 27.2, arm64. Report:
[`docs/bot-detection/2026-12-12-webkit-helper-offscreen.json`](bot-detection/2026-12-12-webkit-helper-offscreen.json).

A second run of the same command reproduced every verdict (same two leak rows,
`navigator.webdriver` `false`, BotD `bot: false`, CreepJS `0/0/0`) with helper
RSS 85 312 → 89 952 KiB instead of 85 104 → 89 232 KiB; the committed report is
the first run.

## What was built

| Path | What it is |
|---|---|
| `brain/browse/webkit-helper/` | SwiftPM package, product `symbrowse-webkit-helper` (macOS 15+), no Swift dependencies |
| `…/Sources/SymbrowseWebKitHelper/WebKitHost.swift` | offscreen `WKWebView` host: window placement, user agent, navigation, evaluate, cookies, snapshot, document-start injection hook |
| `…/Sources/SymbrowseWebKitHelper/SocketServer.swift` | single-client `AF_UNIX` listener, line framing, disconnect exit |
| `…/Sources/SymbrowseWebKitHelper/Wire.swift` | request/response types, `{"ok":…}` envelope, once-only completion |
| `…/Sources/SymbrowseWebKitHelper/main.swift` | argument parsing, Safari version from `Info.plist`, command dispatch |
| `crates/symbrowse-engine-safari/src/webkit_helper.rs` | daemon-side client (spawn, connect, typed commands, deadlines) + protocol unit tests |
| `crates/symbrowse-engine-safari/tests/webkit_helper.rs` | native contract test against the real helper (skipped unless `SYMBROWSE_WEBKIT_HELPER` is set) |
| `port/bench/webkit_helper_driver.py` | harness-side client, search-source probe and memory probe |

The engine is deliberately **not** registered in the daemon: this is the
prototype, not the "build" outcome. Nothing in `symbrowse-engine`,
`symbrowse-daemon` or `symbrowse-cli` knows the helper exists.

### Design decisions that matter

- **Invisible, not hidden-foreground.** `NSApplication` runs with
  `.prohibited`: no dock icon, no menu bar, no activation. The single borderless
  window is placed at `(-20000, -20000)`, `alphaValue = 0`, `ignoresMouseEvents`,
  and is only ever ordered *back* — never front. The probe page confirms the
  effect from inside: `document.visibilityState` is `hidden`.
- **Own store.** `WKWebsiteDataStore.nonPersistent()`: no cookie, cache or
  storage shared with the person's Safari, and two helpers cannot see each
  other. Nothing is written to disk.
- **Safari's user agent, derived, not faked.** The helper reads
  `CFBundleShortVersionString` from `/Applications/Safari.app/Contents/Info.plist`
  and measures this WebKit's own user agent in a throwaway view, then rebuilds
  the Safari shape from the measured platform token. Measured:

  | | value |
  |---|---|
  | WebKit default (`default_user_agent`) | `Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)` |
  | helper (`user_agent`) | `Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Safari/605.1.15` |

  On this system WebKit already reports `AppleWebKit/605.1.15`, so the derived
  string is byte-identical to Safari's except for the `Version/… Safari/…`
  suffix, which is exactly what Safari adds.
- **No injected script in the measurement.** `inject_document_start` exists to
  prove the capability, but nothing was injected for the run: `navigator.webdriver`
  is already `false` and the user agent is already Safari-shaped. Spoofing
  geometry (see the leaks below) is a product decision, not part of this spike.
- **One helper per client, bounded lifetime.** The helper accepts exactly one
  connection and exits on disconnect or `shutdown`; the client kills it on drop
  as a backstop. No TCP listener exists anywhere in the design.

### Protocol

Line-delimited JSON over one UNIX socket, one request and one response per line,
request id echoed on the response (`sun_path` limits the path to 103 bytes, so
the socket lives under `/tmp`):

| Command | Fields | Result |
|---|---|---|
| `info` | — | pid, `safari_version`, `safari_build`, `default_user_agent`, `user_agent`, viewport, `data_store`, `activation_policy`, window placement |
| `navigate` | `url`, `timeout_ms` | `url`, `title`, `ready_state`, `visibility`, `status` |
| `evaluate` | `script` | `value` (JSON); `script` runs as an async function body, so it returns with `return` |
| `cookies.get` | — | `cookies[]` (`name`, `value`, `domain`, `path`, `secure`, `http_only`, `expires_at`) |
| `cookies.set` | `cookies[]` | `stored` count |
| `screenshot` | `path` | `path`, `bytes`, `width`, `height` (PNG written by the helper) |
| `inject_document_start` | `user_script` | `installed` |
| `ping`, `shutdown` | — | `pong`; process exits |

Failures are typed: `{"ok":false,"error":{"code","message"}}` with `code` one of
`navigation_timeout`, `navigation_failed`, `script_error`, `invalid_url`,
`malformed_request`, `unknown_command`, `busy`, `timeout`,
`screenshot_write_failed`, … The Rust client maps them to
`WebKitHelperError::Helper { code, message }` and keeps its own deadline per
command, so a late reply is detected by id rather than charged to the next
command.

## How to reproduce

```sh
# helper (outside the Rust workspace; the gate launcher maps .build out of tree)
cd brain/browse/webkit-helper && /Users/daniel/.local/bin/dev-external swift build -c release

# protocol unit tests + the native contract test against the real helper
cd brain/browse
SYMBROWSE_WEBKIT_HELPER=$PWD/webkit-helper/.build/release/symbrowse-webkit-helper \
  /Users/daniel/.local/bin/dev-external cargo test --locked -p symbrowse-engine-safari -- --nocapture

# bot-detection measurement (unattended, consent-gated like every other run)
SYMBROWSE_BOT_DETECTION=1 python3 port/bench/bot_detection.py \
  --engine webkit-helper --mode offscreen --libraries botd,creepjs

# per-source challenge observation and the memory probe
python3 port/bench/webkit_helper_driver.py --helper <helper> --mode search-sources
python3 port/bench/webkit_helper_driver.py --helper <helper> --mode memory
```

`<helper>` / `$SYMBROWSE_WEBKIT_HELPER` is whatever `swift build -c release`
printed: with the storage launcher the SwiftPM `.build` directory is mapped
outside the worktree, so the repo-relative path does not exist there. The
harness accepts `--webkit-helper`, `$SYMBROWSE_WEBKIT_HELPER`, or the plain
SwiftPM default, and refuses with a message naming all three if none exists.

## Measured results

### Own probe page (17 signals)

Source: the harness's `signals[]`. Categories are the harness's, so the rows are
directly comparable with the Chrome and Firefox baselines.

| Signal | Verdict | Observation |
|---|---|---|
| `navigator.webdriver` | clean | `false` |
| `automation.globals` | clean | no known automation global on `window`/`document` |
| `ua.headless_marker` | clean | none |
| `ua.client_hint_brands` | not_applicable | WebKit exposes no `navigator.userAgentData` |
| `ua.version_consistency` | not_applicable | no Chrome major version in UA or hints |
| `ua.platform_consistency` | clean | `navigator.platform` `MacIntel` matches the UA `Macintosh` token |
| `plugins.count` | clean | 5 plugins |
| `plugins.mime_consistency` | clean | every `navigator.mimeTypes` entry names its `enabledPlugin` |
| `languages.consistency` | clean | `de-DE` in `de-DE` |
| `permissions.notifications` | clean | `default` vs `prompt` (vocabulary, normalized) |
| `webgl.renderer_software` | clean | `Apple GPU`, unmasked via `WEBGL_debug_renderer_info` |
| `window.outer_size` | **leak** | `outerWidth` `0`, `outerHeight` `0`, `innerWidth` `1440`, `innerHeight` `900` |
| `window.chrome_object` | **leak** | `window.chrome` is `undefined` |
| `navigator.pdf_viewer` | clean | `pdfViewerEnabled` `true` |
| `cdp.console_serialization` | clean | no console-argument getter fired (no CDP/BiDi here at all) |
| `runtime.media_devices` | info | `enumerateDevices` reports 0 devices |
| `runtime.hardware` | info | `hardwareConcurrency` 8, `screen` 1512×982, `dpr` 2 |

Both leak rows need to be read precisely:

- `window.outer_size` is a **real** property of an embedded `WKWebView`: it has
  no window chrome of its own, so WebKit reports `0` for the outer size in every
  window variant tried (borderless/titled, alpha 0/0.5/1, ordered back or
  front — all `0`). A site can read it in one line. Fixing it means either
  patching `outerWidth`/`outerHeight` (creates an `outer == inner` inconsistency
  that CreepJS-style checks look for, and is detectable as a patched accessor)
  or accepting it. This is the open product decision the "build" outcome needs.
- `window.chrome_object` is a **rule gap in our own classifier**, not an engine
  defect: `classify()` in `port/bench/bot_probe_page.py` says "`window.chrome`
  is undefined in a Chromium browser" unless the UA contains `Firefox/`. Real
  Safari also has no `window.chrome`, so this row would read `leak` for
  `safari-attach` and `safari-bidi` too. Fixing it means a Safari branch in the
  probe rules (`bot_probe_page.py` was outside this issue's edit scope).

Two further engine facts the probe records only indirectly: `document.hasFocus()`
is `false` and `document.visibilityState` is `hidden`. Both follow from an
offscreen window that is never ordered front; a site that gates on visibility
will notice, and background timers are throttled (the probe page's own 400 ms
timeout still fired).

### Third-party libraries

| Library | Result |
|---|---|
| BotD 2.0.0 | `bot: false`; all 18 detectors (`detectWebDriver`, `detectUserAgent`, `detectAppVersion`, `detectWindowSize`, `detectPluginsLengthInconsistency`, `detectWebGL`, `detectDistinctiveProperties`, …) false; `components.browserKind` `safari`, `browserEngineKind` `webkit`, `webDriver.value` `false` |
| CreepJS (`10aa6724…`) | `0% like headless`, `0% headless`, `0% stealth` → `clean`; page text: `chromium: false`, `platform hints: system-ui,-apple-menu,-apple-status-bar` |

For comparison, the 2026-12-11 baselines: Chrome headless `38% / 100% / 0%`
(CreepJS `leak`) with BotD `bot: true` (`detectWebDriver`, `detectAppVersion`,
`detectUserAgent`); Firefox headless `6% / 33% / 0%` (`leak`) with BotD
`bot: true` (`detectWebDriver`).

### Search sources (one request each, 2026-12-12)

Each source was loaded once through the helper and classified with the marker
families of `crates/symbrowse-fetch/src/search/challenge.rs` (the Python copy in
`port/bench/webkit_helper_driver.py` is asserted against that file by
`test_bot_detection.py`).

| Source | HTTP status | Verdict | Detail |
|---|---|---|---|
| `duckduckgo` (`html.duckduckgo.com/html/?q=…`) | — | `error` | `navigation_failed: The network connection was lost.` — the connection was dropped before a document committed; one request only, so this is a single unresolved sample, not a measured challenge |
| `mojeek` (`www.mojeek.com/search?q=…`) | 200 | `challenge` | title `Captcha`, 25 600 bytes, marker `captcha-wrap` (`mojeek_captcha`) |
| `wikipedia` (`en.wikipedia.org/w/api.php…`) | 200 | `ok` | 222 bytes of JSON, no marker |

The Mojeek row is the important negative result: a Safari-shaped UA and Apple's
own network stack did **not** get this request past Mojeek from this machine at
this moment. The engine removes automation markers; it does not by itself answer
the "challenge rate on the search sources" part of #1561, which needs repeated
samples (and probably the IP/TLS dimension of #1558).

## Cost

| Fact | Value |
|---|---|
| helper binary (release, arm64) | 267 336 bytes (261 KiB), sha256 in the report |
| cold start (`spawn` → `info` answered) | 212–243 ms (3 runs) |
| first `data:` navigation after start | +90 ms |
| helper RSS, idle | 85 104 KiB |
| helper RSS after the probe page | 89 232 KiB |
| whole footprint after a page load | 170 192 KiB ≈ 166 MiB (independent `ps` sample of helper + the WebKit XPC services it started): helper 87 424 KiB + `com.apple.WebKit.GPU` 21 344 + `WebKit.WebContent` 25 616 + `WebKit.Network` 8 272 + a second `WebKit.WebContent` 27 536 KiB |
| whole harness run (probe + BotD + CreepJS) | 6 375 ms |
| disk | none: non-persistent store, nothing written outside the run root |

For scale: this is the price of one engine instance. Per #1555 the point of a
WebKit engine is fidelity, not density, so 166 MiB per instance is acceptable —
but it rules out "one helper per tab" designs and argues for one helper per
session with sequential navigation.

## Distribution: what a shipped helper needs

The helper is a bare Mach-O executable, not an app bundle, so it follows the
pattern the release workflow already uses for `symbrain`/`symbrowse`/`symoperate`/`symscope`
(`.github/workflows/release.yml`, `brain/scripts/notarize-and-verify.sh`):

1. **Sign with the same Developer ID Application identity and hardened runtime**
   (`codesign --force --options runtime --timestamp --identifier
   com.symaira.browse.webkit-helper --sign "$CODESIGN_IDENTITY"`). The parent
   `symbrowse` is already signed this way; a signed parent must not ship an
   unsigned child, and Gatekeeper assesses the child when the archive is
   quarantined.
2. **Notarize the helper itself**, not only the parent: zip it
   (`ditto -c -k --sequesterRsrc --keepParent`), `notarytool submit … --wait`,
   and verify the ticket. Bare binaries cannot be stapled — the existing
   `bin` path of `notarize-and-verify.sh` already documents that — so the
   notarization ticket is fetched online on first run, exactly as for the other
   CLI binaries in the archive.
3. **Ship it inside the archive next to `symbrowse`** and teach the daemon the
   sibling lookup (`<dir of symbrowse>/symbrowse-webkit-helper`), with a typed
   "helper missing" error when a Linux/host build has no helper. No dynamic
   loading, no dylib, no framework: one more executable plus its own sha256 in
   the release manifest.
4. **Entitlements: none required for the measured feature set.** `WKWebView`
   runs JavaScript in the system `WebKit.WebContent` XPC service, so the helper
   needs no `com.apple.security.cs.allow-jit`. That also explains the measured
   `media_devices` row: a bare binary has no `Info.plist`, hence no
   `NSCameraUsageDescription`/`NSMicrophoneUsageDescription`, so permission-gated
   APIs stay empty. If symbrowse ever needs camera/mic/location from this engine,
   the helper has to become an app bundle (or carry an embedded `Info.plist`)
   and ask for TCC consent — a distribution change, not a protocol change.
5. **Same Team ID, same notary credentials.** No new secrets, no Keychain access,
   no provisioning profile, no App Store review: this is Developer ID + notarytool,
   the same path as the rest of the release.

## Comparison with the two Safari engines

Measured columns are marked where the number exists. `safari-attach` and
`safari-bidi` cannot be measured unattended here (they touch the person's Safari
and its single automation slot), so their measured cells stay **pending owner
run** under #1557; the facts below come from code and docs.

| | `webkit-helper` (this spike) | `safari-attach` | `safari-bidi` |
|---|---|---|---|
| Mechanism | owned `WKWebView` in a helper process | Apple Events `do JavaScript` into the running Safari | WebDriver BiDi over WebSocket via `/usr/bin/safaridriver` |
| Runs unattended | **yes** (opt-in only) | no — needs `SYMBROWSE_BOT_DETECTION_OWNER=1` | no — needs owner consent |
| Visible to the person | **no** (offscreen, `.prohibited`) | yes — opens/uses a tab in the real Safari | yes — starts Safari in automation |
| `navigator.webdriver` (measured) | **`false`** | pending owner run | pending owner run; W3C automation session, so expected `true` |
| BotD `bot` (measured) | **`false`**, 18/18 detectors false | pending owner run | pending owner run |
| CreepJS (measured) | **`0% / 0% / 0%`**, `clean` | pending owner run | pending owner run |
| Own probe leaks (measured) | `window.outer_size`, `window.chrome_object` (rule gap) | pending owner run | pending owner run |
| Shares the person's cookies/logins | **no** (own non-persistent store) | yes | no (isolated session) |
| Parallel instances | **yes** (one socket + store per process) | no — one session tab, one owner | no — Safari has a single automation slot; second driver is `safari_automation_busy` |
| Extra macOS permissions | **none** | "Allow JavaScript from Apple Events" (Develop menu) | `sudo safaridriver --enable` |
| Network stack | Apple WebKit | Apple WebKit (Safari's) | Apple WebKit (Safari's) |
| Cost per instance | 166 MiB RSS, 261 KiB binary, ~230 ms start | none (reuses Safari) | none (reuses Safari) |
| Distribution | new signed+notarized binary in the archive | nothing new | nothing new |
| Scope ceiling (docs/engines.md) | navigate/evaluate/cookies/screenshot/JS; no dialogs, downloads or OS integration yet | read fully, operate behind opt-in (#297) | read only — no input, no events, no subresource policy (#355) |

## Recommendation: **build**, with a narrow scope and two conditions

Reasons:

1. It is the only engine measured at `0% / 0% / 0%` on CreepJS and `bot: false`
   on all 18 BotD detectors while being invisible, isolated and parallel. Both
   other Safari paths are single-instance and touch the person's desktop.
2. It keeps Apple's own WebKit network stack and a real Safari user agent, which
   is the reason to bother with WebKit at all in #1555 — a Chromium engine with
   a Safari UA is not the same bet.
3. The prototype already carries the full daemon-side surface the engine needs
   (navigate/evaluate/cookies/screenshot/shutdown with typed errors and
   deadlines), and the protocol has unit tests that run without the helper.
4. Distribution is a solved shape in this repo: same signing identity, same
   notarization script, one more binary in the archive.

Conditions before the build issue lands:

- **Decide the geometry signal.** `outerWidth/outerHeight == 0` is one line of
  JavaScript for any site. Options: accept it (and say so in the engine's
  capability doc), or investigate a window configuration that yields a real
  outer size without showing anything (untested: a window on a detached/
  zero-pixel display or a `WKWebView` with a custom `NSWindow` frame reporting
  path). Do not "fix" it by patching `outerWidth` to `innerWidth` — that is a
  detectable inconsistency.
- **Do not sell it as a challenge fix yet.** Mojeek still served `captcha-wrap`
  to the helper on 2026-12-12 and DuckDuckGo dropped the connection. The epic's
  challenge-rate claim needs the #1557 owner runs plus repeated samples; this
  spike only proves the engine is free of automation markers.

Scope for the build: a new engine kind (working name `webkit-helper`; the
registry entry, `--engine` value and docs belong to that issue), the helper
shipped and looked after as a child process (restart on crash, one instance per
session), and the probe rule fix for `window.chrome_object` on Safari-family
UAs. Out of scope: dialogs/downloads/print, camera/mic, cookie import from
Safari, headful operation.

Not recommended: **drop** (we would lose the only invisible, parallel WebKit
path) and **park** (the prototype is cheap to keep, but parking it leaves #1561's
question unanswered while `safari-bidi` still competes for the single automation
slot).

## Limitations of this spike

- One sample per signal; the harness records a state, not a distribution.
- The measured memory is one instance with one page; a long-lived helper with
  many navigations will settle higher.
- The search-source observation is three single requests from one machine and
  one moment; the DuckDuckGo row is an unresolved transport failure, not a
  verified challenge.
- `safari-attach` and `safari-bidi` columns are unmeasured here by design.
- The helper does not implement dialogs (`alert`/`confirm`), downloads, print,
  find-in-page, custom fonts beyond WebKit's defaults, or per-page isolation
  beyond one process per session.
- Two `WKWebView` behaviours cost hours and are worth knowing before building:
  assigning `customUserAgent` after a committed load leaves the *next*
  navigation pending forever (the fix is to measure the user agent in a
  throwaway view and set it before the first load), and `document.title` is not
  populated at `didFinish` (ask the page instead).

## Follow-ups

1. `bot_probe_page.py`: Safari branch for `window.chrome_object` (and decide
   whether `document.visibilityState`/`hasFocus` deserve a signal of their own).
2. #1557 owner runs for `safari-attach` and `safari-bidi`, so the comparison
   table gets measured cells.
3. The geometry question above, with a concrete measurement of what a site sees
   (a real one, not our probe): does `outerWidth == 0` change the challenge
   decision on the three sources?
4. If the engine is built: helper supervision in the daemon, release packaging,
   and a `--engine` integration test that skips without the helper binary.
