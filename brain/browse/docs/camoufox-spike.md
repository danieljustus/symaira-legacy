# Camoufox as an opt-in Firefox engine — spike (#1549) and automation-flag hardening (#1560)

Measured 2026-12-12 on macOS 27.2.1 (26B131), arm64, with the harness
[`port/bench/bot_detection.py`](../port/bench/bot_detection.py) and the owned
WebDriver BiDi adapter in [`crates/symbrowse-engine-firefox`](../crates/symbrowse-engine-firefox).

**Recommendation: build the opt-in path, do not bundle it.** Camoufox 159.0-beta.43
speaks the same WebDriver BiDi protocol the adapter already drives, so it runs as an
engine with **no adapter code specific to Camoufox**: an explicit executable
(`executable_path` or `SYMBROWSE_FIREFOX_EXECUTABLE`) is the whole opt-in. Its
`navigator.webdriver` is `false` natively, which stock Firefox can only reach with the
BiDi preload script added for #1560. It is not bundled, not downloaded and never a
fallback for a failed Chrome run.

## Tested artifact

| Fact | Value |
|---|---|
| Project | upstream `daijro/camoufox` (now branded *Camoucat*), Firefox 159 fork |
| Release | `v159.0-beta.43`, published 2026-11-22T23:32:48Z |
| Asset | `camoufox-159.0-beta.43-mac.arm64.zip` (1,303,552,990 bytes) |
| Asset URL | `https://github.com/daijro/camoufox/releases/download/v159.0-beta.43/camoufox-159.0-beta.43-mac.arm64.zip` |
| Archive sha256 | `7a9e73d261912566ba29170fdaf9d8d98be6b15e228727b3f72ad7a69ef89bdc` |
| Binary | `Camoufox.app/Contents/MacOS/camoufox`, sha256 `ccdfb0a80bf2245ea32a17cbe14adb39cad8a4fa25c9b5b714ae4bd35e84d69d` |
| `--version` | `Camoufox Camoufox 159.0-beta.43` |
| Code signature | ad-hoc, not notarized (`spctl` rejects the bundle); the copy used here came from `curl`, so it carries no `com.apple.quarantine` attribute and starts without a Gatekeeper prompt |
| Manifest | `manifest.json` for the tag: `source_digest 000b3f32674fc12f2702fc788f6c3278`, commit `f24d59ce091bb6a8abdb69a9a1943cba501020e9`; no per-asset checksum is published, so the sha256 above is recorded, not compared |

Extracted outside both the repository and `/Applications`, under
`…/builds/symaira/gcc1212-firefox/camoufox/v159.0-beta.43/`. No installer, no pip
package, no auto-update, nothing committed.

## Answers

### 1. Does Camoufox keep Firefox's Remote Agent, so `--remote-debugging-port` exposes BiDi?

**Yes.** The exact launch line the adapter uses
(`<executable> --headless --remote-debugging-port <port> --profile <dir>`) opens the
Remote Agent; `session.new` over `ws://127.0.0.1:<port>/session` negotiates a BiDi
session that reports `browserName: firefox`, `browserVersion: 159.0-beta.43`,
`platformName: mac`. Every module the adapter uses answers: `browsingContext.*`,
`script.evaluate`, `script.addPreloadScript`, `storage.getCookies`,
`storage.setCookie`, `storage.deleteCookies`, `session.subscribe`
(`network.responseCompleted`), `browsingContext.captureScreenshot`.

Upstream drives Camoufox through Playwright's Juggler, but Juggler is an *additional*
protocol component (`browser/additions/juggler/`); BiDi was not patched out.

Transcript excerpt (trimmed to the fields that matter):

```text
→ {"id":1,"method":"session.new","params":{"capabilities":{"alwaysMatch":{"browserName":"firefox","webSocketUrl":true}}}}
← {"type":"success","id":1,"result":{"sessionId":"ebe38d01-7ea3-4860-9cbf-ac63cf8be680",
   "capabilities":{"browserName":"firefox","browserVersion":"159.0-beta.43","platformName":"mac",
   "userAgent":"Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:159.0) Gecko/20100101 Firefox/159.0",
   "moz:buildID":"20261122212729","moz:headless":true,"moz:platformVersion":"27.2.0"}}}
→ {"id":2,"method":"browsingContext.create","params":{"type":"tab"}}
← {"type":"success","id":2,"result":{"context":"f082c410-ecd1-4981-978f-8df8066a7804","userContext":"default"}}
→ {"id":3,"method":"script.evaluate","params":{"expression":"…navigator.webdriver…","target":{"context":"f082c410-…"}}}
← {"type":"success","id":3,"result":{"type":"success","result":{"type":"object","value":[["webdriver",{"type":"boolean","value":false}], …]}}}
```

### 2. Does an active BiDi session undo the spoofing?

**No, on the surfaces this harness can measure.** `navigator.webdriver` is `false`
before and after `session.new`, in a tab created over BiDi, and after a BiDi
navigation (`docs/bot-detection/2026-12-12-camoufox-headless.json`:
`navigator.webdriver: false`, `automation.globals: []`). BotD reports `bot: false`
with no firing component. The adapter's own preload script (#1560) registers
successfully and is redundant there — it is not undone, it simply finds the property
already `false`.

Limit: the run was **unconfigured** (no `CAMOU_CONFIG`). Camoufox's per-profile
fingerprint spoofing (UA, platform, locale, screen, WebGL, fonts, …) is driven by the
`CAMOU_CONFIG` JSON environment variable read at startup; without it the patches fall
through to stock Firefox behaviour. Only `navigator.webdriver` and a few defaults
(en-US locale, WebGL renderer string without the ANGLE wrapper) differed here.
A configured Camoufox was out of scope for the spike and is not what the engine ships.

### 3. Which canonical Firefox-engine capabilities pass unchanged?

All of them that the engine implements, on both binaries. Engine corpus
(`cargo test -p symbrowse-engine-firefox --test native`, `SYMBROWSE_E2E=1`,
8 tests: 6 unit + 2 native): lifecycle/version, navigation through a redirect with
`wait: complete`, `script.evaluate` (values and exceptions), cookies (HTTP
`Set-Cookie`, script cookie, a BiDi-written cookie echoed back by the browser,
deletion), `localStorage`/`sessionStorage`, `network.responseCompleted` capture,
typed unsupported operations, typed timeout, and process cleanup. The daemon corpus
(`-p symbrowse-daemon --test engine_native_corpus … corpus_firefox`) passes the same
way through the daemon with `SYMBROWSE_FIREFOX_EXECUTABLE` pointing at Camoufox.

CLI parity (throwaway `HOME`, loopback fixture, same commands on stock Firefox and
Camoufox) is identical, including the gaps: `open`, `eval`, `cookies list`,
`get text`, `click`, `screenshot` (base64 PNG) and `read` succeed on both;
`snapshot` (`@refs`), `tab.list` and `frame.tree` return the same typed
`unsupported` error on both, because the *daemon's* Firefox command surface does not
implement them — that is an existing engine limit, not a Camoufox difference.

### 4. Distribution

User-installed binary only. Opt-in is an explicit engine selection plus an explicit
executable: `executable_path` in the config, or `SYMBROWSE_FIREFOX_EXECUTABLE` in the
environment (the daemon now honours that variable when `executable_path` is unset —
that is the only change this spike needed, see below). No bundling, no download, no
auto-update, and no fallback: a failed Chrome run stays a failed Chrome run. Risk
guard, SSRF guard, allowlist and journal are the shared daemon paths and are unchanged.

## Before/after and comparison

Same harness command, same fixture, same host; only the browser differs:

| Run | Browser | Leaks | BotD | CreepJS (`like headless` / `headless` / `stealth`) |
|---|---|---|---|---|
| before (#1560 base) | Mozilla Firefox 161.0.1 | `navigator.webdriver` | `bot: true` — `detectWebDriver` | `6% / 33% / 0%` — `leak` |
| after (#1560) | Mozilla Firefox 161.0.1 | — | `bot: false` | `6% / 33% / 0%` — `leak` |
| Camoufox (opt-in, #1549) | Camoufox 159.0-beta.43 | — | `bot: false` | `6% / 33% / 0%` — `leak` |

Reports: [`2026-12-12-firefox-headless-before.json`](bot-detection/2026-12-12-firefox-headless-before.json),
[`2026-12-12-firefox-headless-after.json`](bot-detection/2026-12-12-firefox-headless-after.json),
[`2026-12-12-camoufox-headless.json`](bot-detection/2026-12-12-camoufox-headless.json).

Hardened stock Firefox reaches the same harness verdict as Camoufox on this fixture.
The difference left is the *layer*: stock Firefox shadows a non-native getter on
`Navigator.prototype` (a page can read `get.toString()` and see script), Camoufox
returns `false` from patched C++. CreepJS' numbers do not move for either, so nothing
here is "stealth" in CreepJS' sense, and no signal regressed.

## Why prefs cannot do this on stock Firefox (#1560)

`navigator.webdriver` is not preference-controlled in Firefox 161. The pref the issue
names, `dom.webdriver.enabled`, **does not exist in the binary any more**
(`strings …/Contents/MacOS/XUL | grep -c dom.webdriver.enabled` → `0`), and the
W3C flag is raised by the Remote Agent itself when it starts listening
(`chrome/remote/content/components/RemoteAgent.sys.mjs`: `updateWebdriverActiveFlag(true)`
right after `this.server._start(port, host)`), before any session exists. The
recommended-preference list applied for BiDi contains no `webdriver` pref at all
(`RecommendedPreferences.sys.mjs`, 112 keys, the only `webdriver` match is a comment
about Windows occlusion).

Attempts, each measured with a raw BiDi probe using the engine's launch line (one
pref at a time in `user.js`):

| # | Change | `navigator.webdriver` | BiDi `session.new` | `browsingContext.create` |
|---|---|---|---|---|
| 1 | none (foundation) | `true` | ok | ok |
| 2 | `dom.webdriver.enabled=false` | `true` | ok | ok — pref no longer read |
| 3 | `remote.prefs.recommended=false` | `true` | ok | **never returns** (180 s timeout); the whole recommended set is off, including `focusmanager.testmode`, and headless tab creation stalls |
| 4 | `privacy.resistFingerprinting=true` | `true` | ok | ok — no effect on the flag |
| 5 | `remote.enabled=false` | `true` | ok | ok — the `--remote-debugging-port` flag wins |
| 6 | no `--remote-debugging-port` | `false` | not available | not available — no BiDi |
| 7 | BiDi `script.addPreloadScript` (chosen) | `false` | ok | ok |

So the engine keeps `dom.webdriver.enabled=false` in the `user.js` it writes into the
profile it creates (forward-compatible if a build reintroduces the pref, harmless if
not) and clears the flag with a preload script:

```js
// crates/symbrowse-engine-firefox/src/lib.rs, WEBDRIVER_FLAG_PRELOAD
() => {
  const descriptor = Object.getOwnPropertyDescriptor(Navigator.prototype, "webdriver");
  if (!descriptor || !descriptor.get) { return; }
  Object.defineProperty(Navigator.prototype, "webdriver", {
    configurable: true,
    enumerable: descriptor.enumerable,
    get: () => false,
  });
}
```

Boundaries that follow from the measurement: the preload must be registered before the
session's first tab is created; a browser whose BiDi lacks `script.addPreloadScript`
fails the launch with a typed error instead of silently leaking; and the property is
`configurable`, so a page that re-defines it keeps its own value.

## Code change

`crates/symbrowse-engine-firefox`:

- `profile_user_js()` / `PROFILE_PREFS` — the profile the engine creates now carries a
  `user.js`; `FirefoxSession::launch` writes it before starting the browser.
- `WEBDRIVER_FLAG_PRELOAD` — registered over BiDi right after `session.new`;
  `FirefoxSession::webdriver_flag_suppressed()` reports it.
- `firefox_executable_override()` / `EXECUTABLE_ENV` — an explicit executable is
  `executable_path` first, then `SYMBROWSE_FIREFOX_EXECUTABLE`, then discovery;
  empty values never become a path. `crates/symbrowse-daemon/src/runtime/engine_info.rs`
  uses it, which is what makes `--firefox <camoufox>` (and the harness variable) real.

## Terms note

Bypassing bot detection can conflict with the terms of the sites being visited, and
Camoufox exists for that purpose. Selecting it is the user's decision, documented here
so it is an informed one; the engine does not download it, does not enable it by
default and does not hide that a browser is being automated.

## Recommendation

- **Build** the opt-in path (already done: explicit executable, no Camoufox-specific
  code, shared guards and journal).
- **Do not bundle, download or default to Camoufox.** It is an unsigned third-party
  build with its own update cadence and a 1.3 GB archive.
- **Keep the #1560 preload** for stock Firefox: it removes the only measured leak and
  costs nothing in CreepJS' scores. Anyone who needs native-level spoofing installs
  Camoufox and selects it.
- **Re-measure** when upstream ships a stable (non-beta) macOS arm64 release or when
  Firefox reintroduces a pref for the flag; the harness command is in
  [`docs/bot-detection/README.md`](bot-detection/README.md).
