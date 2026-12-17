# Bot-detection measurements per engine

Baseline evidence for [#1557](https://github.com/danieljustus/symaira-legacy/issues/1557), the
measurement half of epic [#1555](https://github.com/danieljustus/symaira-legacy/issues/1555).
Anti-bot work without measurement is guessing, so every hardening issue
([#1558](https://github.com/danieljustus/symaira-legacy/issues/1558)–#1561) states its before/after
numbers from this harness instead of an opinion.

The harness lives in [`port/bench/bot_detection.py`](../../port/bench/bot_detection.py) and
is a native measurement, never part of `cargo test`: the default workspace test run still
needs no browser.

```sh
cd brain/browse
export SYMBROWSE_BOT_DETECTION=1
python3 port/bench/bot_detection.py --engine chrome --engine firefox \
    --libraries botd,creepjs --binary "${CARGO_TARGET_DIR:-target}/debug/symbrowse"
```

## What it measures

A loopback fixture server (127.0.0.1, ephemeral port) serves our own probe page, the
third-party libraries and the hash-verified CreepJS site copy. The page collects raw facts
inside the engine and posts them back; no injection into a visited site and no traffic to
the sites under test.

| Category | Signals |
|---|---|
| `webdriver` | `navigator.webdriver`, `window`/`document` automation globals (`cdc_`, `$wdc_`, `__webdriver*`, `__playwright*`, …) |
| `ua` | headless markers in the UA string, User-Agent Client Hints brands, UA-vs-client-hint version, UA-vs-`navigator.platform` |
| `fingerprint` | plugin count, `navigator.mimeTypes` completeness, language consistency, `Notification.permission` vs `permissions.query` |
| `cdp_bidi` | console-getter serialization trap: a getter on a logged object fires only when the protocol serializes page objects |
| `headless_runtime` | window outer size, `window.chrome`, `navigator.pdfViewerEnabled`, WebGL vendor/renderer (software rendering), media devices, hardware/screen facts |

Verdicts: `leak`, `clean`, `info` (recorded, no pass rule), `not_applicable` (the engine
cannot have the signal), `unknown` (the page could not observe it). `unknown` never counts
as `clean` — a measurement that lost its value must not read as a fix.

## Engine matrix

| Engine | Mode | Runnable unattended | Consent |
|---|---|---|---|
| `chrome` | `headless` | yes | `SYMBROWSE_BOT_DETECTION=1` |
| `firefox` | `headless` (the engine always launches headless) | yes | same |
| `chrome` | `headed` | **no** — opens a window on the person's screen | also `SYMBROWSE_BOT_DETECTION_HEADED=1` |
| `safari-attach` | `attached` | **no** — drives the person's running Safari | also `SYMBROWSE_BOT_DETECTION_OWNER=1` |
| `safari-bidi` | `attached` | **no** — takes Safari's single automation session | also `SYMBROWSE_BOT_DETECTION_OWNER=1` |
| `webkit-helper` | `offscreen` | yes — the [#1561](https://github.com/danieljustus/symaira-legacy/issues/1561) prototype, an invisible WKWebView in its own process | `SYMBROWSE_BOT_DETECTION=1` |

Camoufox ([#1549](https://github.com/danieljustus/symaira-legacy/issues/1549)) is measured as `--engine firefox --firefox <camoufox executable>`;
it is a user-installed binary and never part of this tree ([camoufox-spike.md](../camoufox-spike.md)).

Chrome and Firefox runs get a throwaway `HOME`/XDG root under `/tmp` plus a random
per-run state key, so no profile, cookie or key of the person is reused. That root also
carries a throwaway `policy.toml` with one explicit rule — `class = "eval"`, `domain =
"127.0.0.1"`, `decision = "allow"` — because CreepJS' verdict is read with `symbrowse
eval`, which is `confirm` by default (issue #1567). The rule only exists inside the run's
root and never in a real state dir. Safari engines deliberately keep the real environment
because attaching to the person's Safari *is* the measurement; that is why they need
explicit owner consent.

Pending owner runs (not measured on 2026-12-11, they touch the desktop):

```sh
SYMBROWSE_BOT_DETECTION=1 SYMBROWSE_BOT_DETECTION_HEADED=1 \
    python3 port/bench/bot_detection.py --engine chrome --mode headed --binary <symbrowse>
SYMBROWSE_BOT_DETECTION=1 SYMBROWSE_BOT_DETECTION_OWNER=1 \
    python3 port/bench/bot_detection.py --engine safari-attach --binary <symbrowse>
SYMBROWSE_BOT_DETECTION=1 SYMBROWSE_BOT_DETECTION_OWNER=1 \
    python3 port/bench/bot_detection.py --engine safari-bidi --binary <symbrowse>
```

## Reports

One JSON file per engine and date, named `<YYYY-MM-DD>-<engine>-<mode>.json`, written to
this directory. Each report carries the exact browser version and executable sha256, the
macOS version and build, the `symbrowse` commit and binary sha256, the observed request
headers, every signal with its verdict and the evidence value, the raw observations, and
the library verdicts with the pinned artifact identity.

`port/bench/test_bot_detection.py` validates committed reports (required fields, verdict
vocabulary, leak list vs. signal verdicts) so a report cannot silently drift into a shape
nobody can compare.

### Baseline 2026-12-11 (macOS 27.2.1, 26B131)

| Engine | Browser | Leaks | BotD | CreepJS (`like headless` / `headless` / `stealth`) |
|---|---|---|---|---|
| `chrome` headless | Google Chrome 158.0.8127.37 | `navigator.webdriver`, `ua.headless_marker` | `bot: true` — `detectWebDriver`, `detectAppVersion`, `detectUserAgent` | `38% / 100% / 0%` — `leak` |
| `firefox` headless | Mozilla Firefox 161.0.1 | `navigator.webdriver` | `bot: true` — `detectWebDriver` | `6% / 33% / 0%` — `leak` |

Everything else measured clean on both engines: no automation globals, no client-hint
inconsistency, intact plugin/MIME data and languages, consistent notification permissions,
a hardware WebGL renderer, a real outer window size, and — notable for the CDP engine — no
console-argument serialization. Chrome additionally sends `HeadlessChrome/158.0.0.0` in
both the UA string and `navigator.appVersion`, which Firefox does not do in any surface.

### Hardened 2026-12-12 (macOS 27.2.1)

Before/after runs of the hardening issues, same host, same browser builds, `--libraries botd,creepjs`:

| Engine | Browser | Leaks | BotD | CreepJS (`like headless` / `headless` / `stealth`) | Report |
|---|---|---|---|---|---|
| `chrome` headless, before | Google Chrome 158.0.8127.37 | `navigator.webdriver`, `ua.headless_marker` | `bot: true` — `detectWebDriver`, `detectAppVersion`, `detectUserAgent` | `38% / 100% / 0%` — `leak` | `2026-12-12-chrome-headless-before.json` |
| `chrome` headless, after [#1559](https://github.com/danieljustus/symaira-legacy/issues/1559) | Google Chrome 158.0.8127.37 | none | `bot: false` — no detection fires | `38% / 33% / 0%` — `leak` (any non-zero ratio) | `2026-12-12-chrome-headless-after.json` |
| `firefox` headless, before | Mozilla Firefox 161.0.1 | `navigator.webdriver` | `bot: true` — `detectWebDriver` | `6% / 33% / 0%` — `leak` | `2026-12-12-firefox-headless-before.json` |
| `firefox` headless, after [#1560](https://github.com/danieljustus/symaira-legacy/issues/1560) | Mozilla Firefox 161.0.1 | none | `bot: false` | `6% / 33% / 0%` — `leak` | `2026-12-12-firefox-headless-after.json` |
| `firefox` headless via Camoufox (opt-in, [#1549](https://github.com/danieljustus/symaira-legacy/issues/1549)) | Camoufox 159.0-beta.43 | none | `bot: false` | `6% / 33% / 0%` — `leak` | `2026-12-12-camoufox-headless.json` |
| `webkit-helper` offscreen ([#1561](https://github.com/danieljustus/symaira-legacy/issues/1561)) | WebKit 22625.2.8.11.9 (Safari 27.2) | `window.outer_size`, `window.chrome_object` | `bot: false` — 18 of 18 detectors false | `0% / 0% / 0%` — `clean` | `2026-12-12-webkit-helper-offscreen.json` |

What moved: Chrome no longer launches with `--enable-automation`, disables the
`AutomationControlled` Blink feature and installs its own client-hint metadata over
`Emulation.setUserAgentOverride`, so `HeadlessChrome` disappears from the UA string,
`navigator.appVersion` and the request headers. Firefox 161 has no preference that hides
the flag any more (the Remote Agent sets it when the debugging port listens); the engine
reports it as `false` through a BiDi preload script, which `get.toString()` can still tell
apart from a native getter. The `webkit-helper` row has two probe findings: an embedded
WKWebView reports `outerWidth`/`outerHeight` of `0` (a real signal, see
[webkit-helper-spike.md](../webkit-helper-spike.md)), and `window.chrome_object` is this
probe's Chromium/Firefox rule, which a real Safari would fail the same way.

The `safari-attach` and `safari-bidi` columns of the WebKit comparison still need the owner
runs above.

## Third-party libraries

Both candidates are MIT licensed and were checked before use; neither is vendored, because
third-party code in this Apache-2.0 tree would need its own NOTICE upkeep for no gain. The
harness fetches the pinned bytes at run time, verifies the sha256 from
[`port/fixtures/bot-detection/libraries.json`](../../port/fixtures/bot-detection/libraries.json)
and refuses a mismatch. Downloads are cached in `brain/browse/.cache/bot-detection/`
(gitignored).

| Library | License | Pin | Status |
|---|---|---|---|
| [BotD](https://github.com/fingerprintjs/BotD) | MIT | `@fingerprintjs/botd@2.0.0`, ESM bundle `f438ed25…` | runs from the loopback page; `collect(sources)` + `detect()` plus per-component states are recorded |
| [CreepJS](https://github.com/abrahamjuliot/creepjs) | MIT | commit `10aa6724…`, `index.html` `e5932890…`, `creep.js` `80f43f36…` | served from the loopback fixture (`--libraries botd,creepjs`); the rendered headless-resistance block is read once it has computed |

CreepJS is a multi-file site, not a bundle: jsdelivr serves its `index.html` as
`text/plain`, so a browser pointed at that URL renders the source and never runs the
script. The harness therefore verifies both pinned artifacts and serves their bytes from
`/creepjs/index.html` and `/creepjs/creep.js` on the loopback fixture, which also keeps the
whole measurement on one origin.

The verdict is read through `symbrowse eval`, which is `confirm` by default; the run's
throwaway `policy.toml` allows that one class for the fixture host. An unapproved
confirmation now fails with the typed `approval_timeout` error naming the pending approval
and the allow rule — see [errors.md](../errors.md). The harness waits until CreepJS has
filled its headless block (`chromium:` resolved); before that the page shows `FP ID:
Computing...` with `0%` placeholders, and a premature read would record a false `clean`.

A `BotD` `botKind` is a coarse label: in BotD 2.0.0 `detectWebDriver` itself returns
`headless_chrome`, so `navigator.webdriver` on Firefox is reported as that kind. Read the
`detections` and `components` blocks, not the label alone.

## How hardening issues use this

Each of #1558–#1561 attaches two runs of the same command — one on its base commit, one on
the branch — for the engines it touches, and states the changed signals:

```sh
git switch <issue branch>
python3 port/bench/bot_detection.py --engine <engine> --binary <that build>/symbrowse
```

A hardening change is justified when a signal moves from `leak` to `clean` while no other
signal regresses and the BotD `detections` list loses the corresponding entry. A change
that only removes a `not_applicable`/`info` row is not evidence.

## Limitations

- One sample per engine. The harness records a state, not a distribution; a signal that
  flips between runs has to be measured twice deliberately.
- The loopback probe page cannot measure what a real search engine sees (IP reputation,
  TLS fingerprint, request pacing). Those belong to #1558.
- `permissions.notifications` normalizes Firefox's wording (`Notification.permission`
  `default` vs `permissions.query` `prompt`), which is a vocabulary difference, not a leak.
- Plugin/MIME consistency follows BotD's rule (every `navigator.mimeTypes` entry names its
  `enabledPlugin`); comparing plugin-entry MIME counts would flag every honest Chrome.
- `safari-attach` and `safari-bidi` are unmeasured here, and `safari-bidi` cannot be measured
  at all while another process holds Safari's automation session. `webkit-helper` is the only
  WebKit engine with a measured row so far.
