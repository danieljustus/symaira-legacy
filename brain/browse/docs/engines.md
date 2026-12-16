# Engines und die Engine-Grenze

`symbrowse` spricht nie direkt mit einem Browser, sondern immer über die
Engine-Grenze in [`crates/symbrowse-engine`](../crates/symbrowse-engine); die
Implementierungen liegen in `crates/symbrowse-engine-chrome`,
`crates/symbrowse-engine-safari` und `crates/symbrowse-engine-firefox`. Dieses
Dokument hält
fest, welche Engines es gibt, welche Fähigkeiten eine Engine haben *muss* und
warum ein Safari-Backend anders behandelt wird als ein zweiter
Chromium-Browser.

## Was eine Engine ist

Die Grenze besteht aus einem Pflicht-Interface und derzeit 19 optionalen
Erweiterungen (kanonische, sortierte Liste: `OPTIONAL_INTERFACE_NAMES` in
[`capabilities.rs`](../crates/symbrowse-engine/src/capabilities.rs), gepinnt durch
[`oracle_fixture.rs`](../crates/symbrowse-engine/tests/oracle_fixture.rs)):

- `Engine` (Pflicht): Launch, Context, Page, Navigate, Evaluate, AXTree,
  Screenshot, Close.
- Optional, je nach Fähigkeit: `NetworkEvents`, `NetworkPolicyReporter`,
  `CookieEngine`, `FileTransfer`, `A11yAuditor`, `InteractionEngine`,
  `ClickDiagnosticEngine`, `TabManager`, `FrameManager`, `DialogController`,
  `ScriptDisabler`, `OverlayHost`, `RuntimeEvents` und weitere.

Eine Engine implementiert, was sie ehrlich kann. Was sie nicht kann, darf sie
**nicht** stillschweigend zu einem Teilergebnis degradieren — der Aufruf muss
als „von dieser Engine nicht unterstützt" scheitern.

## Bestand

| Engine | Protokoll | Status |
|---|---|---|
| `chrome` | CDP über WebSocket | vollständig; Referenzimplementierung |
| `static` | HTTP ohne Browser | bewusst reduziert (Tier 0) |
| `safari-attach` | Apple Events (`do JavaScript`) | Lesen vollständig; eigene Sitzungs-Tab mit `window.name`-Marker, Navigation über `set URL of tab`; Bedienen hinter Opt-in (issue #297) |
| `safari-bidi` | WebDriver BiDi über WebSocket (`safaridriver --bidi`) | Lesen in isolierter Sitzung; **kein** Bedienen, **keine** Events, **keine** Subresource-Policy — Safari implementiert die nötigen Module nicht (issue #355); belegter Automationsplatz endet typisiert als `safari_automation_busy` |

| `firefox` | WebDriver BiDi über WebSocket (eigener Start, kein geckodriver) | Navigation, Auswerten, Cookies/Storage, Tabs/Frames, Screenshots; Netzwerk/Downloads sind typed unsupported. Wird nur auf macOS und Linux angeboten (nativer Gate bestanden, RUST-013) |
| `firefox` mit Camoufox-Binary (opt-in, #1549) | derselbe BiDi-Adapter, expliziter Fremd-Binary | wie `firefox`; Camoufox ist nicht gebündelt und kein Fallback — Details in [camoufox-spike.md](camoufox-spike.md) |
| `webkit-helper` (opt-in, #1570) | eigenes Protokoll über UNIX-Socket (zeilenweises JSON) auf einem offscreen `WKWebView` im Kindprozess | Navigation, `read`, `eval`, `get.*`/`is.*`, Cookies, Screenshot; kein Netzwerk-Capture, keine Downloads/Dialoge/Print/Eingabe, kein persistenter Store; `window.outerWidth`/`outerHeight` sind `0` — das akzeptierte Geometrie-Signal, Details unten |

Angeboten (advertised) wird eine Engine erst, wenn ihr eigener nativer Gate auf
der Plattform bestanden hat (`symbrowse-core::advertise`). Safari ist bis zum
Maintainer-Gate mit echter Remote Automation **nicht** angeboten.

### Firefox: Automationsflag und optionaler Camoufox-Start

- `FirefoxSession::launch` schreibt vor dem Start eine `user.js` in das Profil,
  das die Engine anlegt (`PROFILE_PREFS`, derzeit `dom.webdriver.enabled=false`).
  Gemessen am 2026-12-12 gegen Firefox 161.0.1 (#1560): diese Pref wird nicht
  mehr gelesen (`strings …/MacOS/XUL | grep -c dom.webdriver.enabled` → `0`).
  `navigator.webdriver` setzt der Remote Agent selbst, sobald
  `--remote-debugging-port` lauscht (`updateWebdriverActiveFlag(true)` in
  `chrome/remote/content/components/RemoteAgent.sys.mjs`), also vor jeder
  Sitzung. Keine Pref entfernt das Flag, ohne BiDi zu verlieren:
  `remote.prefs.recommended=false` lässt `browsingContext.create` hängen
  (180 s ohne Antwort), `privacy.resistFingerprinting` und
  `remote.enabled=false` ändern nichts.
- Deshalb registriert die Engine nach `session.new` ein BiDi-Preload-Skript
  (`WEBDRIVER_FLAG_PRELOAD`), das den Getter auf `Navigator.prototype` in jedem
  Dokument vor den Seitenskripten auf `false` setzt. Gemessen mit dem Harness:
  Leck `navigator.webdriver` verschwindet, BotD von `bot: true`
  (`detectWebDriver`) auf `bot: false`, CreepJS unverändert `6 % / 33 % / 0 %`,
  keine andere Signaländerung. Grenze: der Getter ist nicht nativ, ein
  `get.toString()` zeigt Skript — die ehrliche Grenze dieser Schicht.
- **Opt-in Camoufox (kein Bundle):** ein expliziter Fremd-Binary über
  `executable_path` oder `SYMBROWSE_FIREFOX_EXECUTABLE`; die Daemon-Auflösung
  nimmt `executable_path` zuerst, dann die Variable, dann die Discovery, und
  lehnt einen leeren Wert ab (`firefox_executable_override`). Kein Download,
  keine Auto-Updates, kein Fallback nach einem fehlgeschlagenen Chrome-Lauf;
  Risk-Guard, SSRF-Guard, Allowlist und Journal sind dieselben. Messung,
  Antworten auf die vier Spike-Fragen und die Version/das sha256 stehen in
  [camoufox-spike.md](camoufox-spike.md).
- `snapshot` (inkl. `@refs`), `tab.*` und `frame.tree` fehlen in der
  Daemon-Kommandofläche der Firefox-Engine und enden typisiert als
  `unsupported` — unabhängig davon, welcher Firefox-Fork läuft.

### WebKit-Helper: offscreen `WKWebView` als eigener Kindprozess (opt-in, #1570)

`--engine webkit-helper` startet `symbrowse-webkit-helper`, ein kleines
SwiftPM-Programm (macOS 15+), das eine `WKWebView` **offscreen** hält: Fenster bei
`(-20000, -20000)`, `alpha = 0`, `ordered_front = false`,
`NSApplicationActivationPolicy.prohibited`, nicht-persistenter Datenspeicher. Es
öffnet kein sichtbares Fenster, bedient keine personenbezogene Safari-Sitzung und
teilt sich mit ihr nichts. Der Daemon spricht mit dem Kind über einen UNIX-Socket
(zeilenweises JSON); jeder Helper ist genau eine Sitzung. Der Socket liegt in
einem frisch angelegten, privaten Verzeichnis (Modus 0700) im Temp-Verzeichnis,
bei zu langem `TMPDIR` unter `/tmp`; nie direkt im gemeinsamen `/tmp`, wo ein
fremder Prozess einen vorhersagbaren Socket-Namen besetzen könnte.

- **Auslieferung.** Der Helper liegt im macOS-`symbrain`-Archiv und über die
  Homebrew-Formel `symaira` direkt neben `symbrowse`, mit derselben Developer-ID
  signiert (Hardened Runtime, Identifier `com.symaira.browse.webkit-helper`) und
  notarisiert. `symbrain setup --from-source <brain> --modules browse` baut ihn
  auf macOS mit SwiftPM (`brain/browse/webkit-helper`) und installiert ihn mit
  eigenem `brain-source`-Sidecar neben `symbrowse`; fehlt die Swift-Toolchain,
  bleibt `symbrowse` installiert und `setup` meldet den Helper als nicht
  installiert. Das eigenständige `symbrowse`-Archiv trägt den Helper nicht
  (Entscheid zu #1574); dort zeigt `SYMBROWSE_WEBKIT_HELPER` auf einen selbst
  gebauten Helper
  (`swift build -c release --package-path brain/browse/webkit-helper`).

- **Angebot und Auflösung.** Die Engine ist rein opt-in und wird nicht als
  Standard angeboten. Die Helper-Suche geht `executable_path` → `SYMBROWSE_WEBKIT_HELPER`
  → Geschwisterdatei des laufenden `symbrowse` (`<dir of symbrowse>/symbrowse-webkit-helper`,
  so liegt sie im Release-Archiv). Fehlt sie, endet der Aufruf typisiert als
  `engine_unavailable` **mit beiden Kandidaten im Text** — nie als stiller
  Rückfall auf eine andere Engine.
- **Fähigkeiten.** `NavigationEngine`, `InspectionEngine`, `CookieEngine`,
  `ScreenshotEngine`, `LaunchMode = child`; `open`/`goto`, `read`, `eval`,
  `get.*`/`is.*`, `cookies.list/set/clear` und `screenshot` funktionieren.
  **Nicht** implementiert und typisiert `unsupported`: Dialoge, Downloads, Print,
  Kamera/Mikrofon, Netzwerk-Capture (`NetworkEvents`), `FileTransfer`, Tabs,
  Frames, Pointer-Eingabe und Cookies aus Safari. `storage.*` und
  `state.save/load` gibt es nicht (kein persistenter Store).
- **`eval` und `get.*` laufen wie bei Chrome.** `eval` geht durch dasselbe
  Freigabe-Gate (`confirm`, Out-of-band-Prompt) wie auf den anderen Engines; die
  `get.*`-Selektoren beantworten dieselben DOM-Fragen, ein nicht matchender
  Selektor endet als `not_found` — dieselbe Semantik wie Chrome.
- **Aufsicht.** Ein Verbindungsverlust wird als Absturz behandelt: das Kind wird
  verworfen, sofort neu gestartet und der laufende Befehl antwortet typisiert mit
  `operation_failed` und `details.restarted = true`. Die Seite wird **nicht**
  still erneut geladen; ein Neustart ist im Shutdown-Log mit `restarts=<n>`
  sichtbar. Beim Daemon-Stopp wird das Kind beendet, kein Prozess überlebt.
- **Akzeptiertes Geometrie-Signal (Owner-Entscheidung 2026-12-13).** Eine
  eingebettete `WKWebView` meldet `window.outerWidth`/`outerHeight` als `0`.
  Dieser Wert bleibt bewusst stehen: ihn auf `innerWidth`/`innerHeight` zu
  patchen ist selbst erkennbar (ein Fenster ohne Rahmen), also wäre die
  „Korrektur" der schlechtere Tausch. Der Bot-Detection-Lauf führt ihn deshalb
  als **akzeptierten** Eintrag neben den Lecks, nicht als offenen Fund:
  [`2026-12-13-webkit-helper-engine.json`](bot-detection/2026-12-13-webkit-helper-engine.json).
- **Messung dieses Stands** (dieselbe Datei, Safari 27.2 / WebKit
  22625.2.8.11.9, Viewport 1440×900): 11 Signale `clean`, 2 `info`, 3
  `not_applicable` (ua.client_hint_brands, ua.version_consistency,
  window.chrome_object), 1 akzeptiertes Leck (`window.outer_size`). CreepJS
  `like_headless 0 % / headless 0 % / stealth 0 %`; `navigator.webdriver` false,
  keine Automations-Globals, `sec-ch-ua` fehlt wie bei echtem Safari, RSS idle
  ≈ 85 MB. Über Challenge-Raten von Suchmaschinen sagt das nichts.
- **Warum `window.chrome_object` hier `not_applicable` ist.** Der Helfer antwortet
  mit einer Safari-UA; Safari hat kein `window.chrome`. Die Probe-Regel in
  [`port/bench/bot_probe_page.py`](../port/bench/bot_probe_page.py)
  (`safari_family`) markiert die Zeile deshalb für jede WebKit-/Safari-UA als
  `not_applicable` und meldet nur noch eine Chromium-UA ohne das Objekt als Leck
  — vorher flaggte sie jede echte Safari.

Die CDP-Engine ist nicht auf Google Chrome festgelegt. Die Discovery des
`doctor` (`search_paths` und `discover` in
[`extra.rs`](../crates/symbrowse-cli/src/extra.rs)) findet Chrome, Chromium
und Edge; `executable_path` bzw. `SYMBROWSE_EXECUTABLE_PATH` überschreibt sie.
Der Start der Engine selbst nutzt `discover_chrome_executable` in
[`launch.rs`](../crates/symbrowse-engine-chrome/src/launch.rs)
(Override: `SYMBROWSE_CHROME_EXECUTABLE`).
„Chrome-only" ist damit ungenau — korrekt ist **CDP-only**.

### Automationssignale im Headless-Start (issue #1559)

Ein unveränderter Headless-Chrome nennt sich selbst `HeadlessChrome/158.0.0.0`
in `navigator.userAgent`, `navigator.appVersion` und im `User-Agent`-Header —
eine eindeutige Signatur. Die Engine startet deshalb so, wie es ein Browser mit
Fenster täte:

- **Kein `--enable-automation`.** Der Schalter setzt `navigator.webdriver` auf
  `true`. chromiumoxide setzt ihn in seinen Startvorgaben; da die Crate keine
  einzelne Vorgabe entfernen kann, deaktiviert `launch.rs` die Vorgaben
  (`disable_default_args`) und übergibt die vollständige Liste selbst — ohne
  `--enable-automation`, sonst unverändert. `--disable-blink-features=AutomationControlled`
  steht zusätzlich dabei und hält `navigator.webdriver` auch dann `false`, wenn
  die Umgebung den Automationsschalter wieder einbringt.
- **Identität über CDP, nicht über einen Startschalter.** Ein
  `--user-agent`-Schalter entfernt zwar das `HeadlessChrome`-Token, lässt Chrome
  aber die High-Entropy-Client-Hints leeren (`fullVersionList: []`,
  `uaFullVersion: ""`) — ein Signal, das kein echter Browser sendet. Stattdessen
  liest
  [`identity.rs`](../crates/symbrowse-engine-chrome/src/identity.rs)
  einmal pro Sitzung die eigenen Werte des Browsers (Marken,
  `fullVersionList`, Plattform, Architektur) von einem internen
  `chrome://version`-Ziel — eine vertrauenswürdige Origin ohne Netzverkehr — und
  setzt sie mit `Emulation.setUserAgentOverride` vor der ersten Navigation jedes
  Tabs. Ersetzt werden nur das Produkt-Token und die Version; alle übrigen Bytes
  der User-Agent-Zeichenkette bleiben die des Builds. Die Client-Hints bleiben
  die nativen, `navigator.userAgent` und `navigator.userAgentData` stimmen
  überein, und **keine JavaScript-Eigenschaft wird überschrieben**. Fehlt eine
  der nativen Angaben, wird nichts gesetzt (keine erfundene Identität) — der
  Browser bleibt dann bei seiner eigenen.
- **Headless oder mit Fenster pro Profil.** Die Wahl bleibt
  `SYMBROWSE_HEADLESS`/`BrowserMode::Launch { headless }`; ein Fenster-Start und
  `attach` bekommen keine Identitätsersetzung, weil sie bereits ein echter
  Chrome sind.
- **Runtime-Domain bleibt aktiv.** `Runtime.enable` ist Voraussetzung für
  `RuntimeEvents` (Konsole, unbehandelte Ausnahmen). Der CDP-Serientest der
  Messung (`cdp.console_serialization`: ein Getter auf einem geloggten Objekt)
  bleibt dabei sauber; ein Verzicht darauf wäre ohne gemessenen Gewinn nur eine
  Verschlechterung der Fähigkeiten.

Gemessen mit `port/bench/bot_detection.py` (Chrome 158.0.8127.37, macOS 27.2.1),
Belege in [`docs/bot-detection/`](bot-detection/README.md):

| Lauf | `navigator.webdriver` | `ua.headless_marker` | Client-Hints | BotD | CreepJS (`like headless` / `headless` / `stealth`) |
|---|---|---|---|---|---|
| vorher (`2026-12-12-chrome-headless-before.json`) | `true` | `HeadlessChrome` | vollständig | `bot: true` (`detectWebDriver`, `detectAppVersion`, `detectUserAgent`) | `38% / 100% / 0%` |
| nachher (`2026-12-12-chrome-headless-after.json`) | `false` | keins | vollständig und versionsgleich | `bot: false` (keine Einzelerkennung) | `38% / 33% / 0%` |

Alle übrigen Signale bleiben unverändert sauber (Automations-Globals, Plugins,
Sprachen, Berechtigungen, WebGL-Renderer, Fenstergröße, `window.chrome`, PDF
Viewer, CDP-Serientest). Was die Ersetzung **nicht** verändert: die
Rechtslage. Bot-Erkennung zu umgehen kann den Nutzungsbedingungen einer Seite
widersprechen; der Risk-Guard, der SSRF-Guard und das Journal gelten
unverändert, und die Engine umgeht weiterhin keine Zustimmung oder
Zugriffsbeschränkung, die der Aufrufer nicht ausdrücklich erlaubt hat.

## Warum kein zweiter Browser „einfach so"

Ein zusätzlicher Browser ist keine zusätzliche `Engine`-Implementierung,
sondern eine Fähigkeitsmatrix über bis zu 20 Interfaces. Zwei Engines dürfen
sich im *Umfang* unterscheiden. Sie dürfen sich nicht in der *Wahrheit*
unterscheiden: dieselbe Aktion darf nicht in der einen Engine korrekt scheitern
und in der anderen fälschlich gelingen.

## Safari über Apple Events

Safari hat kein CDP. `safaridriver` öffnet ein isoliertes Automationsfenster
ohne die Sitzung des Menschen. Der einzige Weg zur **laufenden, eingeloggten**
Safari-Sitzung führt über Apple Events (`do JavaScript`), was zwei
Voraussetzungen hat:

- Safari → Einstellungen → Erweitert → „Funktionen für Webentwickler anzeigen"
- Safari → Einstellungen → Entwickler → „JavaScript von Apple Events erlauben"
- dazu die macOS-Automation-Freigabe für den aufrufenden Prozess

### Gemessene Fähigkeiten

Gemessen am 2026-08-27 gegen die Fixtures des damaligen Go-Testservers (mit der
Go-Entfernung, #1003, aus dem Repository verschwunden; die Routen `/form`,
`/shadow-dom`, `/iframe`, `/spa`, `/overlay` und `/static` gibt es in Rust nicht
mehr), Safari 27.0
(22625.1.29.11.25), macOS 27.0. Kein geschätztes Ergebnis.

| Fähigkeit | Fixture | Ergebnis |
|---|---|---|
| Text füllen (Native-Setter + `input`) | `/form` | ✅ |
| Select, Checkbox, Radio | `/form` | ✅ |
| Klick-Handler auslösen | `/form` | ✅ (`isTrusted: false`) |
| User Activation, `window.open` | `/form` | ✅ |
| Shadow DOM (open) | `/shadow-dom` | ✅ |
| Verschachtelte same-origin iframes | `/iframe` | ✅ Kind und Enkel |
| Auf SPA-Hydration warten (Polling) | `/spa` | ✅ |
| `text`/`source` des Tabs ohne `do JavaScript` | beliebig | ✅ |
| Datei-Upload | `/form` | ❌ `InvalidStateError` |
| Cross-Origin-iframe | injiziert | ❌ `contentDocument === null` |
| CSS-`:hover` | injiziert | ❌ `matches(":hover") === false` |
| Console-Hook über eine Navigation hinweg | `/spa` → `/static` | ❌ verworfen |
| Netzwerk-Policy (Allowlist, SSRF) | — | ❌ keine Subresource-Schicht; Navigationsziele werden vor dem Apple Event geprüft |

Anders als zunächst angenommen trägt Apple-Events-JavaScript **User
Activation**. Aktivierungsgebundene APIs (Popups, Zwischenablage, Fullscreen,
WebAuthn) sind damit nicht kategorisch gesperrt.

### Der Befund, der die Entscheidung trägt

Auf `/overlay` verdeckt ein Modal den darunterliegenden Button:

```text
document.elementFromPoint(…) → "overlay-backdrop"   (ein Mensch trifft ihn nicht)
button.click()               → "underlying clicked" (der Handler feuert trotzdem)
```

JavaScript-`click()` umgeht das Hit-Testing. Eine naive Safari-Engine meldete
damit **Erfolg für eine Aktion, die ein Mensch nicht ausführen kann** — während
die CDP-Engine dieselbe Aktion korrekt als Interception meldet. Das ist kein
fehlendes Feature, sondern eine Abweichung in der Wahrheit, und es ist das
Hauptrisiko dieses Backends.

Zwei weitere Fallen, beide in der Messung aufgetreten:

- **Fenster-Ziel:** `current tab of window 1` zeigt auf das Fenster, das der
  Mensch gerade vorne hat, nicht auf das der Sitzung. Eine Engine darf
  ausschließlich einen fixierten Tab adressieren.
- **Kein Navigations-Lifecycle:** unmittelbar nach `set URL` liefert die Seite
  noch den **alten** Pfad mit `readyState: "complete"`. Es gibt kein
  Lade-Ereignis; es muss auf den URL-Wechsel gepollt werden, nicht auf
  `readyState`.

Beides löst die Engine heute: `launch` legt eine **eigene Tab** an (und ein
Fenster, falls Safari keines hat), merkt sich die Fenster-`id` und den
Tab-Index und schreibt einen sitzungseigenen Marker nach `window.name`.
Jede Adressierung löst den Marker neu auf — der Index darf sich also ändern,
weil der Mensch Tabs öffnet oder schließt — und navigiert mit
`set URL of tab …`. Ohne die Apple-Events-JavaScript-Freigabe bleibt der
gespeicherte Index im gespeicherten Fenster als Fallback; `current tab of
window 1` und `set URL of its document` werden nie mehr verwendet. Beim
Schließen wird nur getrennt: die Sitzungs-Tab bleibt für den Menschen offen,
Safari wird weder beendet noch umgestellt.


## Safari über WebDriver BiDi

`safaridriver --bidi` öffnet eine **isolierte** Automationssitzung: die Tabs,
Cookies und Logins des Menschen sind nicht darin. `safari-bidi` ersetzt
`safari-attach` deshalb nicht, sondern steht daneben — der eine Weg führt zur
eingeloggten Sitzung, der andere zu einer sauberen.

### Zwei Voraussetzungen, die Apple nicht meldet

Die Sitzungserstellung scheitert nach 30 Sekunden mit *einem* Text für
*mehrere* Ursachen:

```text
Could not create a session: The session timed out while connecting to a Safari
instance. … Request creation of a new automation session
```

Die Unterscheidung steht ausschließlich im Unified Log, nie in der
WebDriver-Antwort:

```text
[com.apple.Safari:Automation] Rejecting session (…): Safari was not launched
for automation.
```

Das ist der Fall, in dem **Safari bereits normal läuft**: `safaridriver` hängt
sich an diese Instanz statt eine eigene zu starten, und Safari lehnt ab.
Gemessen am 2026-09-03: mit laufendem Safari scheitert die Sitzung, nach
`Cmd-Q` gelingt dieselbe Anfrage. Die zweite Ursache ist die fehlende
Automationsfreigabe (`sudo safaridriver --enable`). `doctor` erkennt beide und
nennt die jeweilige Abhilfe, statt Apples Timeout weiterzureichen.

### Zwei Fallen im Transport

- **Die Capability `webSocketUrl: true` genügt nicht.** Safari akzeptiert sie,
  spiegelt sie als Boolean zurück, setzt `safari:experimentalWebSocketUrl` auf
  `false` und öffnet **keinen** Socket. Erst
  `safari:experimentalWebSocketUrl: true` liefert eine echte `ws://`-URL.
- **Safari wählt den BiDi-Port selbst und prüft nicht, ob er frei ist.** Der
  `--bidi`-Parameter bestimmt ihn nicht; gemessen wurden für drei aufeinander
  folgende Sitzungen 8087, 8081 und 8094. In einer Messung zeigte die gemeldete
  URL auf Port 8081, den ein fremder SSH-Tunnel hielt. Die Engine verifiziert
  jeden Socket deshalb mit `session.status`, bevor sie ein Kommando sendet, und
  akzeptiert ausschließlich Loopback-Adressen.

### Gemessene Fähigkeiten

Gemessen am 2026-09-03 gegen die Fixtures des damaligen Go-Testservers (siehe
oben), Safari 27.0 (26A5425a), macOS 27.0, mit einer Enumeration der
Kommando-Oberfläche (Go-Test `ProbeSurface`, nicht nach Rust portiert). Kein
geschätztes Ergebnis.

| BiDi-Modul | Ergebnis |
|---|---|
| `session.*` (status, subscribe, unsubscribe) | ✅ Kommandos vorhanden |
| `browsingContext` navigate, getTree, create, close, activate, reload, traverseHistory, setViewport | ✅ |
| `script.*` (evaluate, callFunction, getRealms, addPreloadScript, disown) | ✅ |
| `browsingContext.captureScreenshot`, `locateNodes`, `print` | ❌ *was not found* |
| **`input.*`** (performActions, releaseActions, setFiles) | ❌ *'input' domain was not found* |
| **`network.*`** (addIntercept, continueRequest) | ❌ *'network' domain was not found* |
| `emulation.*`, `permissions.*`, `webExtension.*`, `bluetooth.*` | ❌ Domain fehlt |
| `storage.*` (getCookies, deleteCookies) | ⚠️ vorhanden, antwortet `InternalError` |
| **Event-Zustellung** (`browsingContext.load`, `log.entryAdded`, `network.*`) | ❌ `session.subscribe` meldet Erfolg und liefert **nichts** |

| Fähigkeit | Fixture | Ergebnis |
|---|---|---|
| Navigation mit echter Ladebarriere (`wait: "complete"`) | `/static` | ✅ |
| Gerenderte, hydrierte DOM lesen | `/spa` | ✅ (Unterschied zu `static`) |
| Verschachtelte iframes als eigene Browsing Contexts | `/iframe` | ✅ Kind und Enkel adressierbar |
| Titel, URL, Text, Attribute, Box, Styles | `/static`, `/form` | ✅ über `script.evaluate` |
| Klick mit echtem Hit-Testing | `/overlay` | ❌ kein `input`-Modul |
| Datei-Upload | `/form` | ❌ kein `input`-Modul |
| Screenshot | beliebig | ❌ Kommando fehlt |
| Console/Errors | `/spa` | ❌ keine Events |
| HTTP-Status, Network-Idle | beliebig | ❌ kein `network`-Modul |
| Netzwerk-Policy auf Subresources | — | ❌ kein `network`-Modul; nur Navigationsziele |

### Der Befund, der issue #355 umgeschrieben hat

Issue #355 begründete diese Engine mit einer Tabelle: BiDi sollte genau die
❌-Zeilen von `safari-attach` schließen — echtes Pointer-Input statt
`click()`, ein Navigations-Lifecycle, `log.entryAdded`, eine Netzwerkschicht
für Allowlist und SSRF, `input.setFiles`. Die Messung widerlegt **fünf der
sechs** Zeilen: Safari 27.0 liefert weder das `input`- noch das
`network`-Modul, und Events werden trotz erfolgreichem `subscribe` nicht
zugestellt. Adressierbare iframes bleiben als einzige Zeile bestehen.

Die Konsequenz für den Klick auf `/overlay` ist die wichtigste. Ohne
`input`-Modul bliebe nur ein JavaScript-`click()` — also genau der Weg, der
das Hit-Testing umgeht und in `safari-attach` **Erfolg für eine Aktion meldet,
die ein Mensch nicht ausführen kann**. `safari-bidi` implementiert deshalb
`InteractionEngine` **nicht** und meldet die Fähigkeit als nicht unterstützt,
statt sie unwahr zu erfüllen.

Ebenso ist die Netzwerk-Policy nicht weiter als in `safari-attach`: Allowlist
und SSRF-Guard prüfen Navigationsziele, Subresources bleiben ungeprüft. Die
Engine sagt das beim Start über `NetworkPolicyReporter.Limitations()`, statt
eine Durchsetzung zu suggerieren, die es nicht gibt.

### Fähigkeitsmatrix der Engine

`safari-bidi` implementiert `InspectionEngine`, `NavigationStateProvider`,
`NetworkPolicyReporter`, `FrameManager` und `TabManager`. Alles andere meldet
es als nicht unterstützt (gepinnt in
[`safari.json`](../testdata/port/engine/safari.json) und geprüft durch
`bidi_capabilities_partition_excludes_unsupported_interactions` in
[`bidi.rs`](../crates/symbrowse-engine-safari/tests/bidi.rs)). `AXTree` und `Screenshot` gehören zum
Pflicht-Interface: `AXTree` wird aus der **gerenderten** DOM synthetisiert (wie
in `static`, aber nach Skriptausführung), `Screenshot` scheitert typisiert.

### Eine Automations-Sitzung, zwei Engines (empfohlene Aufteilung)

Safari vergibt genau **eine** Automations-Sitzung. Hält ein anderer Prozess
sie — typisch Apples Safari-MCP-Server (`safaridriver --mcp`), ein hängender
`safaridriver --bidi` aus einem früheren Lauf oder ein anderes Werkzeug —,
dann beantwortet ein zweiter `safaridriver` die Sitzungsanfrage erst nach
seinem 30-Sekunden-Timeout, und die WebDriver-Antwort nennt den Grund nicht.

| Ziel | Engine | Voraussetzung |
|---|---|---|
| Eingeloggte Safari des Menschen lesen, navigieren, bedienen | `safari-attach` | Automation-Freigabe und Apple-Events-JavaScript; öffnet eine eigene Tab |
| Saubere, isolierte Sitzung ohne die Logins des Menschen | `safari-bidi` | freier Automationsplatz, `sudo safaridriver --enable` |

- `symbrowse doctor` liest die Prozessliste (nur lesend), nennt PID und Modus
  jedes laufenden `safaridriver` und sagt, welche Safari-Engine dadurch nutzbar
  ist (`safari_driver`, `safari_automation`, `safari_engine`).
- `safari-bidi` prüft den Platz **vor** dem Start und antwortet sofort mit dem
  typisierten Fehler `safari_automation_busy`, statt Apples Timeout
  abzuwarten. Läuft die Sitzungserstellung doch in den Timeout, wird die
  Prozessliste erneut geprüft und derselbe Fehler gemeldet, wenn inzwischen ein
  fremder Treiber den Platz hält.
- `symbrowse` beendet **keine fremden** Treiber und hinterlässt auch keine
  eigenen: der gestartete `safaridriver` wird auf jedem Ausstiegspfad beendet
  (Timeout, Stop, fehlgeschlagene Sitzungserstellung, abgebrochenes Future) und
  im Daemon-Shutdown-Log mit PID genannt. Wer `safari-bidi` neben Apples
  Safari-MCP-Server braucht, beendet diesen vorher; andernfalls ist
  `safari-attach` der Weg.

### Risikoklasse

Unter `safari-attach`, über `static`: die Sitzung ist isoliert und trägt keine
Logins, deshalb braucht arbiträres `Evaluate` hier kein Opt-in. Sie startet
aber einen echten Browser mit echtem Netzwerkzugang, was `static` nicht tut.

### Wann diese Messung neu zu machen ist

Die Enumeration der Kommando-Oberfläche und der Event-Zustellung gegen ein
echtes Safari (Go-Test `ProbeSurface`) wurde nicht nach Rust portiert; eine
Neumessung braucht heute eine ad-hoc-Probe gegen `safaridriver --bidi`. Offline
gepinnt ist die Fähigkeitsmatrix; gegen ein echtes Safari laufen die opt-in
Gates (aus `browse/`, nach `sudo safaridriver --enable` und mit beendetem Safari):

```text
cargo test -p symbrowse-engine-safari --test bidi
SYMBROWSE_NATIVE_TARGETS=1 cargo test -p symbrowse-engine-safari --test bidi real_safari_bidi_launch_is_opt_in_or_reports_typed_blocked_gate
SYMBROWSE_E2E=1 cargo test -p symbrowse-daemon --test safari_native
```

Wandert ein Kommando von ABSENT nach PRESENT, darf die Engine die zugehörige
Fähigkeit melden — vorher nicht — und `safari.json` samt Test ändern sich in
derselben Änderung. Eine stillschweigende Verbesserung hinter einer
unveränderten Matrix wäre genau die Art Abweichung, die dieses Dokument
verhindern soll.

## Engine pro Kommando wählen (`--engine`)

Bisher kannte nur der Daemon `--engine`; ein `symbrowse read <url> --engine
safari-attach --json` endete in `unknown flag: --engine`. Seit #1556 nehmen
`open`, `goto`, `read`, `snapshot` und `search` das Flag selbst:

1. Der Name wird vor jedem Frame validiert. Ein unbekannter Name ist ein
   `config`-Fehler (Exit 9), bevor irgendetwas den Daemon erreicht.
2. Läuft für die Session noch kein Daemon, startet das Kommando ihn mit genau
   dieser Engine; das Flag wirkt also wie `symbrowse daemon --engine <name>`.
3. Läuft bereits einer mit **derselben** Engine, geht nur das eigentliche
   Kommando raus — kein Neustart, keine zweite Sitzung.
4. Läuft einer mit einer **anderen** Engine, ist das ein typisierter
   `conflict` (Exit 6) mit dem Hinweis `symbrowse daemon stop --session <s>`.
   Eine laufende Sitzung wird nie im Hintergrund beendet: dort können
   angemeldete Zustände und eine echte Safari-Automationssitzung hängen.

`search` braucht zusätzlich eine Engine, die Seiten rendert; auf `static`
bricht es mit `operation_failed` ab, weil eine Ergebnisseite ohne Browser
nicht zu parsen ist.

## Entscheidung

1. Ein Safari-Backend wird gebaut, aber als eigene Engine `safari-attach`, die
   sich an eine **laufende** Sitzung hängt statt einen Prozess zu starten.
2. Lesen zuerst, Bedienen danach — nicht weil Bedienen unmöglich wäre
   (es ist möglich), sondern weil der Schreibpfad die Fähigkeitsaushandlung
   voraussetzt.
3. Jeder Klick prüft vor der Ausführung per `elementFromPoint`, ob das Ziel
   tatsächlich getroffen würde, und meldet bei Verdeckung denselben Fehler wie
   die CDP-Engine.
4. `safari-attach` ist im MCP-Modus **lesend** (read-only): `Evaluate` wird
   ohne Opt-in verweigert und beantwortet bei Opt-in nur die festen
   Inspektionsausdrücke `document.title` und `location.href`. Navigationen
   akzeptieren ausschließlich HTTP(S) und passieren Allowlist und SSRF-Guard
   vor dem Apple Event. Die `InteractionEngine` erscheint nur bei Opt-in und
   aktivem URL-Guard; die Capability-Meldung (`doctor` und `engine info`)
   spiegelt das pro Modus ehrlich.
5. Jede Aktion in dieser Engine läuft in der echten, authentifizierten Sitzung
   des Menschen und erhält deshalb die höchste Risikoklasse.

## Nicht-Ziele

- Playwright oder eine Node-Laufzeit als Abhängigkeit. Verstößt gegen die
  standalone-first- und CGO-freie Invariante aus [AGENTS.md](../../AGENTS.md).
- **`safaridriver --mcp` als Backend:** Der Safari-MCP-Server liefert eine
  isolierte Sitzung ohne die Logins des Menschen. Außerdem müsste symbrowse
  als MCP-Client LLM-förmige `content`-Blobs in seine stabile Engine- und
  Output-Grenze übersetzen. Das ist eine bewusste Schichtungsschranke, keine
  fehlende Funktion. Safari 27.0 auf macOS 27.0 lieferte bei der Messung am
  2026-09-02 für die laufende Automationssitzung `list_tabs: []`; die Sitzung
  ist daher auch inhaltlich nicht der eingeloggte Safari des Menschen.
- **`safaridriver --bidi` als Backend:** kein Nicht-Ziel mehr — als Engine
  `safari-bidi` gebaut (#355). Ihr Umfang ist durch die Messung oben bestimmt
  und deutlich kleiner als bei der Planung angenommen.
- **Plain WebDriver als Backend:** Auch die ursprüngliche WebDriver-Variante
  öffnet eine isolierte Sitzung ohne die Logins des Menschen und liefert damit
  nicht den Grundnutzen, für den Safari in symbrowse interessant ist.
- Apples Safari-MCP-Server ist ein legitimes Schwesterwerkzeug, das ein
  Entwickler direkt ausführen kann. Dass symbrowse es nicht als Backend
  konsumiert, ist deshalb keine Lücke im direkten MCP-Werkzeug.
- Getrennte Downloads oder Build-Tags pro Engine. `symbrowse` liefert keine
  Browser aus, sondern benutzt installierte; die Modularität gehört in die
  Fähigkeitsaushandlung und in `doctor`, nicht in die Release-Matrix.
