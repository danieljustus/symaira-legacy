#!/usr/bin/env python3
"""Own minimal bot-detection probe page and its signal classification.

The page is our own code and always available, so a measurement never depends on
a third-party detection library. It collects raw facts inside the engine and
posts them to the loopback fixture server; :func:`classify` turns those facts
into per-signal verdicts. Keeping the rules in Python (instead of JavaScript)
makes them testable without a browser, which is what
``port/bench/test_bot_detection.py`` does.
"""
from __future__ import annotations

from typing import Any

PROBE_VERSION = 1

# Categories name the leak surface an issue has to fix:
#   webdriver            the W3C automation flag and its siblings
#   ua                   headless markers in the user agent / client hints
#   fingerprint          plugin, language and permission consistency
#   cdp_bidi             side effects of the control protocol itself
#   headless_runtime     rendering facts that only a headless browser shows
CATEGORIES = ("webdriver", "ua", "fingerprint", "cdp_bidi", "headless_runtime")

# Globals that automation frameworks of every era leave behind. Matching is
# prefix-based because the Selenium ChromeDriver key embeds a random suffix.
AUTOMATION_PREFIXES = (
    "__webdriver",
    "__selenium",
    "__fxdriver",
    "__driver",
    "__playwright",
    "__puppeteer",
    "__nightmare",
    "__phantomas",
    "_phantom",
    "_selenium",
    "calledSelenium",
    "domAutomation",
    "cdc_",
    "$cdc_",
    "$wdc_",
    "_WEBDRIVER_ELEM_CACHE",
    "wdioElectron",
)

HEADLESS_UA_MARKERS = ("HeadlessChrome", "Headless", "PhantomJS", "SlimerJS")
# A Chromium-derived user agent always names its own engine. Everything else
# that says `Safari/` on an `AppleWebKit/` UA is Safari or another WebKit
# browser (an embedded WKWebView helper, for example) — engines that have no
# `window.chrome` object by design, so that row is not a leak for them (#1570).
CHROMIUM_UA_TOKENS = ("Chrome/", "Chromium/", "CriOS/", "Edg/", "EdgiOS/", "OPR/")
SOFTWARE_RENDERER_MARKERS = (
    "swiftshader",
    "llvmpipe",
    "softpipe",
    "software rasterizer",
    "microsoft basic render",
)

# JavaScript that runs in the engine. Every value it reports is a fact observed
# in the page, never a re-encoded opinion; the verdicts live in `classify`.
_PROBE_SCRIPT = r"""
(async () => {
  const out = {probe: {version: __PROBE_VERSION__, started_at: Date.now()}, errors: []};
  const safe = (label, fn, fallback) => {
    try { return fn(); } catch (error) { out.errors.push(label + ": " + String(error)); return fallback; }
  };

  const nav = navigator;
  out.navigator = {
    webdriver: safe("navigator.webdriver", () => nav.webdriver, null),
    user_agent: nav.userAgent,
    app_version: nav.appVersion,
    platform: safe("navigator.platform", () => nav.platform, null),
    vendor: safe("navigator.vendor", () => nav.vendor, null),
    product_sub: safe("navigator.productSub", () => nav.productSub, null),
    languages: safe("navigator.languages", () => Array.from(nav.languages || []), []),
    language: safe("navigator.language", () => nav.language, null),
    hardware_concurrency: safe("navigator.hardwareConcurrency", () => nav.hardwareConcurrency, null),
    device_memory: safe("navigator.deviceMemory", () => nav.deviceMemory ?? null, null),
    pdf_viewer_enabled: safe("navigator.pdfViewerEnabled", () => nav.pdfViewerEnabled ?? null, null),
    max_touch_points: safe("navigator.maxTouchPoints", () => nav.maxTouchPoints ?? null, null),
    oscpu: safe("navigator.oscpu", () => nav.oscpu ?? null, null),
    has_user_agent_data: safe("navigator.userAgentData", () => !!nav.userAgentData, false),
  };

  if (nav.userAgentData) {
    out.ua_data = {
      brands: safe("userAgentData.brands", () => nav.userAgentData.brands.map(b => ({brand: b.brand, version: b.version})), []),
      mobile: safe("userAgentData.mobile", () => nav.userAgentData.mobile, null),
      platform: safe("userAgentData.platform", () => nav.userAgentData.platform, null),
    };
    try {
      out.ua_data.high_entropy = await nav.userAgentData.getHighEntropyValues([
        "architecture", "bitness", "fullVersionList", "model", "platformVersion", "uaFullVersion", "wow64",
      ]);
    } catch (error) {
      out.errors.push("userAgentData.getHighEntropyValues: " + String(error));
      out.ua_data.high_entropy = null;
    }
  } else {
    out.ua_data = null;
  }

  out.window = {
    outer_width: window.outerWidth, outer_height: window.outerHeight,
    inner_width: window.innerWidth, inner_height: window.innerHeight,
    screen_x: window.screenX, screen_y: window.screenY,
    device_pixel_ratio: window.devicePixelRatio,
    has_focus: safe("document.hasFocus", () => document.hasFocus(), null),
    has_chrome_object: typeof window.chrome,
    chrome_keys: safe("window.chrome keys", () => Object.keys(window.chrome || {}).slice(0, 20), []),
    origin: safe("location.origin", () => location.origin, null),
  };
  out.screen = {
    width: screen.width, height: screen.height,
    avail_width: screen.availWidth, avail_height: screen.availHeight,
    color_depth: screen.colorDepth, pixel_depth: screen.pixelDepth,
  };

  out.plugins = safe("navigator.plugins", () => {
    // navigator.mimeTypes holds one entry per type while every plugin entry may
    // declare the same types again, so a count comparison is not a consistency
    // check. Each real mimeType must name its enabledPlugin instead.
    const mimeTypes = Array.from(nav.mimeTypes || []);
    return {
      count: nav.plugins.length,
      names: Array.from(nav.plugins).map(p => p.name).slice(0, 16),
      mime_type_count: mimeTypes.length,
      mime_types_with_plugin: mimeTypes.filter(entry => !!entry.enabledPlugin).length,
      plugins_is_array: Array.isArray(nav.plugins),
    };
  }, null);

  out.permissions = await (async () => {
    const entry = {static_notification: null, query_notification: null, consistent: null, error: null};
    try { entry.static_notification = Notification.permission; } catch (error) { entry.error = "Notification.permission: " + String(error); }
    try {
      if (navigator.permissions && navigator.permissions.query) {
        const status = await navigator.permissions.query({name: "notifications"});
        entry.query_notification = status.state;
      }
    } catch (error) { entry.error = (entry.error ? entry.error + "; " : "") + "permissions.query: " + String(error); }
    entry.consistent = entry.static_notification !== null && entry.query_notification !== null
      ? entry.static_notification === entry.query_notification : null;
    return entry;
  })();

  out.webgl = safe("webgl", () => {
    const result = {context: "none", vendor: null, renderer: null, unmasked_supported: false, caveat_refused: null};
    const canvas = document.createElement("canvas");
    let gl = null;
    for (const kind of ["webgl2", "webgl", "experimental-webgl"]) {
      gl = canvas.getContext(kind);
      if (gl) { result.context = kind; break; }
    }
    if (!gl) return result;
    result.vendor = gl.getParameter(gl.VENDOR);
    result.renderer = gl.getParameter(gl.RENDERER);
    const info = gl.getExtension("WEBGL_debug_renderer_info");
    if (info) {
      result.unmasked_supported = true;
      result.vendor = gl.getParameter(info.UNMASKED_VENDOR_WEBGL);
      result.renderer = gl.getParameter(info.UNMASKED_RENDERER_WEBGL);
    }
    try {
      const strict = document.createElement("canvas").getContext("webgl", {failIfMajorPerformanceCaveat: true});
      result.caveat_refused = strict === null;
    } catch (error) { result.caveat_refused = null; }
    return result;
  }, null);

  out.media = await (async () => {
    const entry = {device_count: null, kinds: [], error: null};
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      entry.device_count = devices.length;
      entry.kinds = Array.from(new Set(devices.map(d => d.kind))).sort();
    } catch (error) { entry.error = String(error); }
    return entry;
  })();

  // Protocol side effects. Runtime.enable / Runtime.consoleAPICalled make the
  // debugger serialize console arguments, which invokes getters that a plain
  // page never touches. A getter firing here is evidence, not a heuristic.
  let consoleGetterInvoked = false;
  const consoleProbe = {label: "symbrowse-bot-detection"};
  Object.defineProperty(consoleProbe, "trigger", {
    enumerable: true,
    get() { consoleGetterInvoked = true; return "triggered"; },
  });
  try { console.debug(consoleProbe); } catch (error) { out.errors.push("console.debug probe: " + String(error)); }

  const markerHits = [];
  const scan = (target, where) => {
    let keys = [];
    try { keys = Object.keys(target); } catch (error) { return; }
    for (const key of keys) {
      for (const prefix of __AUTOMATION_PREFIXES__) {
        if (key.startsWith(prefix) || key === prefix) markerHits.push(where + "." + key);
      }
      if (/^\$?cdc_[A-Za-z0-9]+_?$/.test(key) || /^__\$?[a-f0-9]{20,}$/.test(key)) markerHits.push(where + "." + key);
    }
  };
  scan(window, "window");
  scan(document, "document");
  for (const key of ["__webdriver_evaluate", "__selenium_evaluate", "__webdriver_script_fn", "$cdc_asdjflasutopfhvcZLmcfl_"]) {
    if (key in window || key in document) markerHits.push("named." + key);
  }
  out.automation = {markers: Array.from(new Set(markerHits)).sort()};

  await new Promise(resolve => setTimeout(resolve, 400));
  out.cdp = {console_getter_invoked: consoleGetterInvoked};

  try {
    await fetch("/collect", {
      method: "POST",
      headers: {"content-type": "application/json"},
      body: JSON.stringify(out),
    });
  } catch (error) {
    document.title = "collect-failed: " + String(error);
  }
})();
"""

_PROBE_BODY = (
    "<main><h1>symbrowse bot-detection probe</h1>"
    "<p>This page collects browser automation signals and posts them to the "
    "loopback fixture server. It is our own code, loaded from 127.0.0.1.</p>"
    "<ul id=\"signals\"></ul></main>"
)


def render_probe_html(version: int = PROBE_VERSION) -> str:
    """Return the probe page as one self-contained HTML document."""
    script = (
        _PROBE_SCRIPT.replace("__PROBE_VERSION__", str(version))
        .replace("__AUTOMATION_PREFIXES__", repr(list(AUTOMATION_PREFIXES)).replace("'", '"'))
    )
    return (
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">"
        "<title>symbrowse bot-detection probe</title>"
        "<meta name=\"robots\" content=\"noindex,nofollow\">"
        "<style>body{font:14px/1.5 -apple-system,system-ui,sans-serif;margin:2rem;max-width:44rem}"
        "code{background:#f4f4f4;padding:0 .2rem}</style></head><body>"
        + _PROBE_BODY
        + "<script>" + script + "</script></body></html>"
    )


def _permission_vocabulary(value: Any) -> str:
    """Map the two permission APIs onto one vocabulary ("default" == "prompt")."""
    text = str(value)
    return "prompt" if text == "default" else text


def _major(version: str | None) -> str | None:
    if not version:
        return None
    return version.split(".", 1)[0]


def _has(value: Any) -> bool:
    return value is not None


def _signal(identifier: str, category: str, verdict: str, observed: Any, detail: str) -> dict:
    return {
        "id": identifier,
        "category": category,
        "verdict": verdict,
        "observed": observed,
        "detail": detail,
    }


def safari_family(user_agent: str) -> bool:
    """True for a WebKit/Safari user agent that is not a Chromium one."""
    ua = user_agent or ""
    if "AppleWebKit/" not in ua or "Safari/" not in ua:
        return False
    return not any(token in ua for token in CHROMIUM_UA_TOKENS)


def classify(observations: dict) -> list[dict]:
    """Turn one probe payload into per-signal verdicts.

    Verdicts: ``leak`` (a detection library can act on this), ``clean`` (the
    signal is absent or consistent), ``info`` (recorded, no pass/fail),
    ``not_applicable`` (the engine cannot have this signal) and ``unknown``
    (the page could not observe it).
    """
    nav = observations.get("navigator") or {}
    win = observations.get("window") or {}
    plugins = observations.get("plugins") or {}
    permissions = observations.get("permissions") or {}
    webgl = observations.get("webgl") or {}
    ua_data = observations.get("ua_data") or {}
    automation = observations.get("automation") or {}
    cdp = observations.get("cdp") or {}
    media = observations.get("media") or {}

    signals: list[dict] = []

    webdriver = nav.get("webdriver")
    if webdriver is None:
        signals.append(_signal("navigator.webdriver", "webdriver", "unknown", None,
                               "navigator.webdriver could not be read"))
    else:
        signals.append(_signal(
            "navigator.webdriver", "webdriver",
            "leak" if webdriver else "clean", webdriver,
            "navigator.webdriver is true" if webdriver else "navigator.webdriver is false",
        ))

    markers = list(automation.get("markers") or [])
    signals.append(_signal(
        "automation.globals", "webdriver",
        "leak" if markers else "clean", markers,
        "automation globals present: " + ", ".join(markers) if markers
        else "no known automation globals on window/document",
    ))

    user_agent = nav.get("user_agent") or ""
    ua_hits = [marker for marker in HEADLESS_UA_MARKERS if marker in user_agent]
    signals.append(_signal(
        "ua.headless_marker", "ua",
        "leak" if ua_hits else "clean", ua_hits,
        "user agent carries headless marker(s): " + ", ".join(ua_hits) if ua_hits
        else "no headless marker in the user agent string",
    ))

    brands = [str(entry.get("brand", "")) for entry in (ua_data.get("brands") or [])]
    if not nav.get("has_user_agent_data"):
        signals.append(_signal("ua.client_hint_brands", "ua", "not_applicable", None,
                               "engine exposes no User-Agent Client Hints"))
    elif not brands:
        signals.append(_signal("ua.client_hint_brands", "ua", "unknown", brands,
                               "userAgentData.brands was empty"))
    else:
        chromium_brand = any("Chrome" in brand or "Chromium" in brand for brand in brands)
        signals.append(_signal(
            "ua.client_hint_brands", "ua",
            "clean" if chromium_brand else "leak", brands,
            "client hints name a Chromium brand: " + ", ".join(brands) if chromium_brand
            else "client hints do not name the browser the UA string claims: " + ", ".join(brands),
        ))

    full_list = ((ua_data.get("high_entropy") or {}).get("fullVersionList") or [])
    ua_major = _major(user_agent.split("Chrome/", 1)[1].split(" ", 1)[0]) if "Chrome/" in user_agent else None
    hint_major = None
    for entry in full_list:
        if "Chrome" in str(entry.get("brand", "")):
            hint_major = _major(str(entry.get("version", "")))
    if ua_major is None and hint_major is None:
        signals.append(_signal("ua.version_consistency", "ua", "not_applicable", None,
                               "no Chrome major version in UA or client hints"))
    elif ua_major is None or hint_major is None:
        signals.append(_signal("ua.version_consistency", "ua", "unknown",
                               {"ua_major": ua_major, "hint_major": hint_major},
                               "version available from only one surface"))
    else:
        signals.append(_signal(
            "ua.version_consistency", "ua",
            "clean" if ua_major == hint_major else "leak",
            {"ua_major": ua_major, "hint_major": hint_major},
            "UA major " + ua_major + " vs client-hint major " + hint_major,
        ))

    platform = nav.get("platform")
    if not user_agent or not platform:
        signals.append(_signal("ua.platform_consistency", "ua", "unknown", None,
                               "user agent or navigator.platform missing"))
    else:
        expected = {"MacIntel": "Macintosh", "Win32": "Windows", "Linux x86_64": "Linux",
                    "Linux aarch64": "Linux"}.get(str(platform))
        if expected is None:
            signals.append(_signal("ua.platform_consistency", "ua", "info",
                                   {"platform": platform},
                                   "navigator.platform " + str(platform) + " has no UA-token rule"))
        else:
            agrees = expected in user_agent
            signals.append(_signal(
                "ua.platform_consistency", "ua",
                "clean" if agrees else "leak",
                {"platform": platform, "expected_token": expected},
                "navigator.platform " + str(platform) + (" matches " if agrees else " contradicts ")
                + "the UA platform token " + expected,
            ))

    count = plugins.get("count")
    if count is None:
        signals.append(_signal("plugins.count", "fingerprint", "unknown", None,
                               "navigator.plugins could not be read"))
    else:
        signals.append(_signal(
            "plugins.count", "fingerprint",
            "clean" if count > 0 else "leak", count,
            str(count) + " plugins exposed" if count > 0
            else "navigator.plugins is empty, which headless Chrome used to be",
        ))

    mime_count = plugins.get("mime_type_count")
    with_plugin = plugins.get("mime_types_with_plugin")
    if mime_count is None or with_plugin is None:
        signals.append(_signal("plugins.mime_consistency", "fingerprint", "unknown", None,
                               "plugin MIME data missing"))
    else:
        consistent = mime_count > 0 and with_plugin == mime_count
        signals.append(_signal(
            "plugins.mime_consistency", "fingerprint",
            "clean" if consistent else "leak",
            {"mime_types": mime_count, "with_enabled_plugin": with_plugin},
            "every navigator.mimeTypes entry names its enabledPlugin" if consistent
            else "navigator.mimeTypes entries are missing or incomplete",
        ))

    languages = nav.get("languages") or []
    language = nav.get("language")
    if not languages:
        signals.append(_signal("languages.consistency", "fingerprint",
                               "leak" if languages == [] else "unknown", languages,
                               "navigator.languages is empty"))
    else:
        agrees = language in languages if language else True
        signals.append(_signal(
            "languages.consistency", "fingerprint",
            "clean" if agrees else "leak", {"language": language, "languages": languages},
            "navigator.language is part of navigator.languages" if agrees
            else "navigator.language is absent from navigator.languages",
        ))

    static_permission = permissions.get("static_notification")
    query_permission = permissions.get("query_notification")
    if static_permission is None or query_permission is None:
        signals.append(_signal("permissions.notifications", "fingerprint", "unknown",
                               {"static": static_permission, "query": query_permission},
                               permissions.get("error") or "notification permission unreadable"))
    else:
        # Firefox words the "no decision yet" state differently in the two APIs
        # (Notification.permission "default" vs permissions.query "prompt").
        # Normalizing that vocabulary keeps an honest browser out of the leaks.
        agrees = _permission_vocabulary(static_permission) == _permission_vocabulary(query_permission)
        signals.append(_signal(
            "permissions.notifications", "fingerprint",
            "clean" if agrees else "leak",
            {"static": static_permission, "query": query_permission,
             "normalized": [_permission_vocabulary(static_permission),
                            _permission_vocabulary(query_permission)]},
            f"Notification.permission {static_permission!r} matches "
            f"permissions.query('notifications') {query_permission!r}" if agrees
            else f"Notification.permission {static_permission!r} contradicts "
            f"permissions.query('notifications') {query_permission!r}",
        ))

    renderer = str(webgl.get("renderer") or "")
    lowered = renderer.casefold()
    software = [marker for marker in SOFTWARE_RENDERER_MARKERS if marker in lowered]
    if webgl is None or not renderer:
        signals.append(_signal("webgl.renderer_software", "headless_runtime",
                               "unknown" if webgl is None else "info", renderer or None,
                               "no WebGL renderer string available"))
    else:
        signals.append(_signal(
            "webgl.renderer_software", "headless_runtime",
            "leak" if software else "clean", renderer,
            "WebGL renderer looks like software rendering: " + renderer if software
            else "WebGL renderer is a hardware renderer: " + renderer,
        ))

    outer_width, outer_height = win.get("outer_width"), win.get("outer_height")
    if outer_width is None or outer_height is None:
        signals.append(_signal("window.outer_size", "headless_runtime", "unknown", None,
                               "window.outerWidth/outerHeight unreadable"))
    else:
        zero = outer_width == 0 or outer_height == 0
        signals.append(_signal(
            "window.outer_size", "headless_runtime",
            "leak" if zero else "clean", {"width": outer_width, "height": outer_height},
            "outer window is 0-sized, the classic headless marker" if zero
            else "outer window has a real size",
        ))

    chrome_object = win.get("has_chrome_object")
    if chrome_object is None:
        signals.append(_signal("window.chrome_object", "headless_runtime", "unknown", None,
                               "typeof window.chrome unreadable"))
    elif chrome_object == "undefined":
        # `window.chrome` is a Chromium API. Firefox, Safari and every embedded
        # WKWebView legitimately have none, so only a Chromium *user agent*
        # without the object is a contradiction worth flagging.
        engine = ("Firefox" if "Firefox/" in user_agent
                  else "Safari/WebKit" if safari_family(user_agent) else "Chromium")
        expected_absent = engine != "Chromium"
        signals.append(_signal(
            "window.chrome_object", "headless_runtime",
            "not_applicable" if expected_absent else "leak", chrome_object,
            f"{engine} has no window.chrome object" if expected_absent
            else "window.chrome is undefined in a Chromium browser",
        ))
    else:
        signals.append(_signal("window.chrome_object", "headless_runtime", "clean", chrome_object,
                               "window.chrome exists (" + str(chrome_object) + ")"))

    pdf_viewer = nav.get("pdf_viewer_enabled")
    if pdf_viewer is None:
        signals.append(_signal("navigator.pdf_viewer", "headless_runtime", "not_applicable", None,
                               "engine exposes no navigator.pdfViewerEnabled"))
    else:
        signals.append(_signal(
            "navigator.pdf_viewer", "headless_runtime",
            "clean" if pdf_viewer else "leak", pdf_viewer,
            "built-in PDF viewer enabled" if pdf_viewer
            else "built-in PDF viewer disabled, an old headless marker",
        ))

    invoked = cdp.get("console_getter_invoked")
    if invoked is None:
        signals.append(_signal("cdp.console_serialization", "cdp_bidi", "unknown", None,
                               "console probe did not report"))
    else:
        signals.append(_signal(
            "cdp.console_serialization", "cdp_bidi",
            "leak" if invoked else "clean", invoked,
            "a console argument getter fired, so the protocol serialized page objects" if invoked
            else "no console argument getter fired",
        ))

    devices = media.get("device_count")
    signals.append(_signal(
        "runtime.media_devices", "headless_runtime", "info",
        {"count": devices, "kinds": media.get("kinds"), "error": media.get("error")},
        "enumerateDevices reported " + ("nothing" if devices is None else str(devices) + " device(s)"),
    ))
    signals.append(_signal(
        "runtime.hardware", "fingerprint", "info",
        {"hardware_concurrency": nav.get("hardware_concurrency"),
         "device_memory": nav.get("device_memory"),
         "screen": observations.get("screen")},
        "recorded hardware and screen values; no browser-independent pass rule",
    ))
    return signals


def summarize(signals: list[dict]) -> dict:
    """Aggregate verdict counts and the leak ids for the report header."""
    counts: dict[str, int] = {}
    for signal in signals:
        counts[signal["verdict"]] = counts.get(signal["verdict"], 0) + 1
    return {
        "counts": dict(sorted(counts.items())),
        "leaks": [signal["id"] for signal in signals if signal["verdict"] == "leak"],
        "clean": [signal["id"] for signal in signals if signal["verdict"] == "clean"],
    }
