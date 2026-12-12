# Keyless Suche (`symbrowse search`)

`symbrowse search <query>` und das MCP-Tool `search` fragen mehrere Suchquellen
ohne API-Key ab, führen die Treffer zusammen und melden für jede Quelle, ob sie
geantwortet hat. Der Befehl läuft im Daemon: eine Suche ist **ein** Frame, und
jede Quelle wird mit demselben Frame geholt, den `read` beziehungsweise
`fetch.url` auch allein schicken — Policy-Gate, SSRF-Guard und Action-Journal
gelten also pro Quelle.

```bash
symbrowse search "rust async runtime" --json
symbrowse search "rust async runtime" --sources duckduckgo,wikipedia --limit 5
symbrowse search "rust async runtime" --engine chrome --json
```

## Quellen

| Quelle | Endpunkt | Transport | Warum |
|---|---|---|---|
| `duckduckgo` | `https://html.duckduckgo.com/html/?q=…` | gerenderte HTML-Seite (`read`) | keyless, stabile Ergebnisstruktur, keine JS-Pflicht |
| `mojeek` | `https://www.mojeek.com/search?q=…` | gerenderte HTML-Seite (`read`) | eigener Index, keyless |
| `wikipedia` | `https://en.wikipedia.org/w/api.php?action=query&list=search&…` | keyless JSON-API (`fetch.url` mit `raw`) | offizielle API, liefert Snippets ohne Markup |

Default sind alle drei in dieser Reihenfolge. `--sources` nimmt eine
kommagetrennte Liste (oder ein Array im MCP-Aufruf); ein unbekannter Name ist
ein `malformed_request` mit der Liste der gültigen Namen.

**Lizenz- und Herkunftsentscheidung (#1555):** Alles hier ist in diesem Repo
implementiert. Es wird kein Fremdcode übernommen; SearXNG und seine
Rust-Ports sind AGPL und kommen nicht in Frage. `metasearch2` (CC0-1.0) wäre
kompatibel, wurde aber nicht gebraucht: die Parser sind kleine Baumläufe über
die Ergebnisstruktur der jeweiligen Seite.

## Ergebnis

Ein Dokument mit `query`, `engine`, `limit`, `sources[]`, `anti_bot` und
`results[]` (Feldnamen und Status: [docs/output-schema.md](output-schema.md#suche-search-search---json)).
`sources[]` steht in Anfragereihenfolge und trägt `status` = `ok`,
`challenge`, `cool_down`, `error` oder `timeout`. `results[]` ist dedupliziert
und mit Reciprocal Rank Fusion (`1 / (60 + rank)` je Quelle) sortiert; `rank`
beginnt bei 1.

Die Dedupe-Normalform entfernt `www.`, das Fragment, Tracking-Parameter
(`utm_*`, `fbclid`, `gclid`, `mc_cid`, `mc_eid`, `ref`, `ref_src`, `rut`,
`spm`) und einen abschließenden Slash; `http` und `https` gelten als dieselbe
Seite. Die **angezeigte** URL bleibt die, die eine Quelle genannt hat — eine
Seite, die nur über `http` gefunden wurde, wird nicht als `https` verlinkt.

## Challenge-Erkennung (#1557)

Eine Bot-Seite ist weder ein Fehler noch „keine Treffer". Der Klassifizierer
(`crates/symbrowse-fetch/src/search/challenge.rs`) sucht strukturelle Marker
der bekannten Familien:

| Familie | Marker (Auszug) |
|---|---|
| `duckduckgo_anomaly` | `data-testid="anomaly-modal"`, `anomaly-modal__title` |
| `cloudflare_challenge` | `cf-browser-verification`, `/cdn-cgi/challenge-platform`, `cf_chl_opt` |
| `google_unusual_traffic` | `Our systems have detected unusual traffic`, `id="captcha-form"` |
| `mojeek_automated_queries` | `appears to be sending automated queries` (die 403-Seite nach dem JS) |
| `mojeek_captcha` | `captcha-wrap`, `JavaScript is required to complete this challenge` |
| `altcha_challenge` | `altcha-widget`, `altcha.js` |
| `recaptcha_challenge` | `g-recaptcha`, `grecaptcha.execute`, `h-captcha` |

Regeln, die die Tests festhalten:

- Klassifiziert wird **nur**, wenn die Quelle keine Treffer geparst hat. Eine
  Erfolgsseite, die zufällig ein Marker-Wort enthält, bleibt `ok`.
- Lose Wörter wie „CAPTCHA" reichen nicht: ein Artikel *über* CAPTCHAs darf
  nicht als Challenge gelten (`article-captcha.html`).
- Jede aufgezeichnete Challenge-Fixture wird erkannt, jede aufgezeichnete
  Ergebnisseite nicht (`cargo test -p symbrowse-fetch --test search_sources`).

Die Fixtures unter `crates/symbrowse-fetch/tests/data/search/` sind kleine,
hand-minimierte Nachbauten der beobachteten Seiten — kein vollständiger
Seiten-Dump, keine fremden Inhalte.

## Anti-Bot-Schicht (#1558)

Die Quellen behandeln unbeaufsichtigte Browser als Bot. Die Suche antwortet
darauf mit einer eigenen Schicht, die **pro Quelle** arbeitet und nichts über
eine bestimmte Engine annimmt (`crates/symbrowse-fetch/src/search/antibot.rs`
für die Entscheidungen, `crates/symbrowse-daemon/src/runtime/search_antibot.rs`
für ihren Lebenslauf im Daemon). Sie hat **keine** neuen CLI- oder
MCP-Parameter: sie ist immer an.

| Baustein | Verhalten |
|---|---|
| Pacing | Zwischen zwei Anfragen an **dieselbe** Quelle liegt mindestens das Basisintervall (HTML-Ergebnisseite 2,5 s, JSON-API 0,8 s) plus Jitter bis 0,75 s. Ein Suchlauf fragt jede Quelle einmal, parallele Bursts gegen eine Quelle gibt es nicht. |
| Cool-down | Antwortet eine Quelle mit `challenge`, wird sie für 10 Minuten nicht mehr gefragt; jede weitere Challenge in Folge verdoppelt das bis maximal 60 Minuten. Eine beantwortete Anfrage setzt Zähler und Cool-down zurück. Die nächste Quelle antwortet statt ihrer. |
| Reihenfolge | Die angefragten Quellen bleiben in Anfragereihenfolge; cooling Quellen werden übersprungen. Sind **alle** Quellen im Cool-down, wird die probeweise gefragt, deren Cool-down zuerst endet — eine Suche fragt nie gar keine Quelle. |
| Profile | Für gerenderte Ergebnisseiten wird der Zustand der Quelle (`search-<quelle>`, z. B. `search-duckduckgo`) über die vorhandenen `state.save`/`state.load`-Kommandos in den verschlüsselten State-Store gelegt: Consent und Cookies überleben einen Daemon-Neustart. Wiederhergestellt wird höchstens einmal pro Session und Quelle, gespeichert nach einer bedienten Seite. `static` und `firefox` führen die State-Kommandos nicht aus, dort entfällt das Profil (kein Fehler). |
| Locale | Sprache, `Accept-Language` und Zeitzone werden aus dem System der Person abgeleitet (`LC_ALL` > `LC_MESSAGES` > `LANG`, `TZ` bzw. `/etc/localtime`), nicht geraten. Die JSON-API bekommt `uselang=<sprache>`; die gerenderten Seiten erben die Locale über den Browserprozess. |
| Kein Lösen | Es wird **kein** CAPTCHA gelöst und **kein** Solving-Dienst kontaktiert. Eine Challenge führt nur zu Cool-down und Quellenwechsel. |

Fraget eine Quelle nach ihrem Cool-down erneut mit einer Challenge, verdoppelt
sich die Wartezeit; die Status-Zeile nennt Familie und Restzeit
(`retry_after_seconds`). Der eingefrorene MCP-Tool-Text von `search` nennt
weiterhin nur `ok`, `challenge`, `error` und `timeout`; `cool_down` ist eine
additive Ergänzung, die kein Schema-Feld und keinen Parameter ändert.

**Handoff ist bewusst nicht automatisch.** Der bestehende Handoff
(`symbrowse handoff --reason …`, MCP-Tool `handoff`) übergibt die Kontrolle über
die **ganze Session** an die Person und wartet auf sie. Eine Suche löst ihn
deshalb nicht selbst aus — sie würde damit jeden weiteren Schritt der Session
blockieren. Wer eine Challenge persönlich lösen will, startet den Handoff
selbst und wiederholt die Suche danach.

Der Zustand der Schicht (Pacing-Slots, Cool-downs) lebt im Daemon-Prozess und
ist pro Session getrennt; ein neu gestarteter Daemon fängt sauber an. Die
Profile liegen dagegen im State-Store und überleben den Neustart.

## Live-Verhalten

Ein echter Lauf (je eine Abfrage pro Quelle, Chrome headless) ergab für diese
Maschine: `duckduckgo` → `challenge` (`duckduckgo_anomaly`), `mojeek` →
`challenge` (`mojeek_automated_queries`), `wikipedia` → `ok` mit Treffern.
DuckDuckGo und Mojeek behandeln unbeaufsichtigte Browser als Bot; die Suche
meldet das ehrlich als `challenge`, statt leere Treffer zu erfinden. Der Lauf
ist opt-in und nicht Teil der CI:

```bash
SYMBROWSE_SEARCH_E2E=1 \
SYMBROWSE_CHROME_EXECUTABLE="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  cargo test -p symbrowse-cli --test search_native -- --nocapture
```

## Gemessener Vergleich: 50 Abfragen mit und ohne Schicht (#1558)

`port/bench/search_challenge_bench.py` fragt eine feste Liste von 50 neutralen
Abfragen (`port/bench/search_challenge_queries.txt`) in **einer** Daemon-Session
durch die echte CLI ab und zählt je Quelle den `status`. Zwei Läufe, gleiche
Reihenfolge, gleiche Engine (Default `chrome`, headless), je eigener
Wegwerf-Root und zufälliger State-Key:

```bash
python3 port/bench/search_challenge_bench.py \
  --binary <symbrowse-vor-der-schicht> --label without-layer \
  --out docs/search-bench/2026-12-12-without-layer.json
python3 port/bench/search_challenge_bench.py \
  --binary <symbrowse-mit-der-schicht> --label with-layer \
  --out docs/search-bench/2026-12-12-with-layer.json
```

Rohdaten: [docs/search-bench/2026-12-12-without-layer.json](search-bench/2026-12-12-without-layer.json)
(Binary `c39c3a64…`, Commit `66446c8d5`) und
[docs/search-bench/2026-12-12-with-layer.json](search-bench/2026-12-12-with-layer.json)
(Binary `bfd23e67…`, Commit `66446c8d5` plus dieser Branch).

| Quelle | Status | ohne Schicht | mit Schicht |
|---|---|---:|---:|
| `duckduckgo` | `ok` | 2 | 28 |
| `duckduckgo` | `challenge` | 48 | 0 |
| `duckduckgo` | `error` | 0 | 22 |
| `mojeek` | `ok` | 0 | 0 |
| `mojeek` | `challenge` | 50 | 1 |
| `mojeek` | `cool_down` | 0 | 49 |
| `wikipedia` | `ok` | 50 | 50 |
| **gesamt** | `challenge` | **98** | **1** |
| **gesamt** | `cool_down` | 0 | 49 |
| **gesamt** | zusammengeführte Treffer | 103 | 258 |
| **gesamt** | Laufzeit der 50 Läufe | 19,0 s | 196,5 s |

Was die Zahlen sagen — und was nicht:

- **Weniger Challenges: 98 → 1.** Der Rückgang kommt fast vollständig daher,
  dass eine gechallenge Quelle nach der ersten Challenge **nicht mehr gefragt**
  wird: `mojeek` wurde genau einmal gefragt (`challenge`), danach 49×
  `cool_down`. Genau das ist die Absicht der Schicht — sie löst keine Challenge
  und macht die Quelle nicht vertrauenswürdiger.
- **Mehr Treffer: 103 → 258**, weil `duckduckgo` in diesem Lauf 28 echte
  Ergebnisseiten lieferte statt 2. Das ist ein echter Gewinn, aber nicht allein
  der Schicht zuzuschreiben (siehe Reihenfolge-Effekt).
- **`duckduckgo` endete 22× mit `error`** (`net::ERR_CONNECTION_RESET`,
  `net::ERR_CONNECTION_TIMED_OUT`), nicht mit einer Challenge-Seite. Ab etwa
  Abfrage 29 hat die Gegenstelle die Verbindung auf Netzwerkebene abgelehnt.
  Das Pacing hat das nicht verhindert; es ist eine ehrliche Grenze der Schicht,
  kein Erfolg.
- **Reihenfolge-Effekt:** Lauf 2 fand rund 10 Minuten nach Lauf 1 von derselben
  IP statt. Die IP-Reputation trägt also von Lauf 1 in Lauf 2 hinein, und die
  Verbindungsfehler in Lauf 2 zeigen, dass die Gegenstelle in der Zwischenzeit
  härter reagiert hat. Die Challenge-Zahlen sind deshalb **kein** sauberer
  Kausalnachweis für „die Schicht senkt Challenges um 99 %"; belastbar ist die
  Aussage „mit der Schicht werden gechallengte Quellen nicht erneut gefragt und
  die Suche liefert trotzdem Treffer" sowie der dokumentierte Unterschied der
  Statuszahlen.
- Der Lauf ohne Schicht ist schneller (19 s), weil eine Challenge-/403-Seite
  klein ist und sofort kommt — schneller heißt dort nicht besser.

Vor den beiden Messläufen lief ein 3-Abfragen-Smoke-Test desselben Skripts mit
dem Branch-Binary (4 Anfragen an die echten Quellen), um die Verdrahtung zu
prüfen: Abfrage 1 `duckduckgo`/`mojeek` = `challenge`, Abfragen 2–3 beide
`cool_down`, `wikipedia` 3× `ok`. Kein weiterer Lauf.

Die Profil-Seite ist lokal belegt statt über die echten Quellen: ein
Wegwerf-Root mit einem lokalen Fixture-Server, der ein Consent-Cookie setzt,
`state save search-local-proof` → `state show` meldet `cookie_count: 1`,
`key_source: environment` (verschlüsselter Store, keine Klartextdatei).

## Engine

`search` braucht eine Engine, die Seiten rendert (`chrome`, `firefox`,
`safari-attach`, `safari-bidi`); `--engine` gilt pro Aufruf wie bei `open`,
`read` und `snapshot`. Auf der `static`-Engine bricht das Kommando mit
`operation_failed` ab und nennt die Alternative, statt leere Quellen zu
melden. Läuft die Session bereits mit einer anderen Engine, ist `--engine`
ein typisierter `conflict` (Exit 6) mit dem Hinweis, die Session zu beenden —
sie wird nie im Hintergrund einer Person neu gestartet.

## Eine Quelle ergänzen

1. `Source` in `crates/symbrowse-fetch/src/search/mod.rs` eintragen
   (Name, Endpunkt, `SourceKind::Html` oder `Json`) und in `sources()`.
2. `search_url` und `parse` in derselben Datei um den Namen erweitern; der
   Parser ist ein Baumlauf über die Ergebnisstruktur (`dom::`).
3. Eine minimierte Fixture unter `crates/symbrowse-fetch/tests/data/search/`
   ablegen und in `tests/search_sources.rs` pinnen — inklusive der
   Challenge-Seite, falls die Quelle eine zeigt.
