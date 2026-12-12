# Ausgabeschema (Output Schema)

`symbrowse read` liefert dasselbe Ausgabeschema wie `symfetch`
(siehe [tiers.md](tiers.md) — ein Agent soll nur ein Schema lernen).

## Quelle des Schemas

Das Schema liegt seit der Repo-Konsolidierung im Code dieses Repos, nicht
mehr als kopierte Datei:

- [`Document` und `Meta` in `crates/symbrowse-fetch/src/render.rs`](../crates/symbrowse-fetch/src/render.rs)
  — JSON-Feldnamen des Fetch-Pfads (`fetch_url`, `fetch_batch`)
- `frontmatter_at` in derselben Datei — YAML-Frontmatter-Schlüssel des
  Fetch-Pfads
- [`Document::frontmatter` in `crates/symbrowse-cli/src/read.rs`](../crates/symbrowse-cli/src/read.rs)
  — Frontmatter und JSON-Felder des `read`-Pfads

Die Tests pinnen beide Wege getrennt; ein Test, der beide Antworten gegen
dieselbe Fixture vergleicht, wurde mit der Go-Entfernung nicht übernommen:

- Fetch-Pfad:
  [`frontmatter_and_output_budget_are_deterministic`](../crates/symbrowse-fetch/tests/static_controls.rs)
  und
  [`frontmatter_keeps_final_url_and_schema_type`](../crates/symbrowse-fetch/tests/pipeline_controls.rs)
  (`cargo test -p symbrowse-fetch`).
- Read-Pfad:
  [`rust_cli_matches_frozen_go_cli_observations`](../crates/symbrowse-cli/tests/cli_oracle.rs)
  vergleicht die CLI-Ausgabe (Markdown mit Frontmatter und `--json`) mit den
  eingefrorenen Beobachtungen in
  [`cli_oracle.json`](../crates/symbrowse-cli/tests/fixtures/cli/cli_oracle.json)
  (`cargo test -p symbrowse-cli --test cli_oracle`).

Beide laufen im Workspace `browse/`. Der Read-Test geht durch die verdrahtete
CLI; ein Test, der nur `frontmatter_at` aufruft, besteht auch dann, wenn kein
Aufrufer die Funktion verdrahtet.

Geprüft werden Frontmatter-Schlüssel, deren Werte (`title`, `lang`,
`schema_type`, RFC3339-`fetched_at`), die JSON-Feldnamen und der
Markdown-Körper.

## Frontmatter-Schlüssel (Markdown-Modus)

```text
---
title: …
url: …
fetched_at: …        # RFC3339 UTC
lang: …
tokens_est: …         # Zeichen / 4
schema_type: …        # JSON-LD @type, optional
---
```

Identisch zu symfetch: `title`, `url`, `final_url`, `fetched_at`, `lang`,
`tokens_est`, `schema_type` (optional: `source`, `snapshot_at` für
Wayback-Quellen; browse setzt sie nicht).

## Frontmatter bei `fetch_url`

`fetch_url` liefert denselben Block, ist aber **opt-in**: `frontmatter: true`.
Ohne die Option beginnt die Antwort direkt mit dem Inhalt. Der Block zählt
gegen `max_chars` (siehe [mcp.md](mcp.md#ausgabegrenzen)), wird also nicht
zusätzlich zum Budget ausgegeben.

## Fetch-Sicherheitsfelder

`fetch_url` und `fetch_batch` erweitern die SymFetch-Antworten optional um
`warnings` und `content_boundaries`. `warnings` folgen der Snapshot-Form
`{kind, severity, ref, excerpt}`; bei Batches stehen sie am jeweiligen
URL-Eintrag. Das Boundary-Objekt enthält `nonce`, `origin`, `start` und `end`.
In strukturierten Antworten bleibt es ein separates Feld, während Markdown
und Text den Seitenkörper zwischen `start` und `end` setzen. Frontmatter und
der Metadaten-Kopf bleiben außerhalb der Grenze.

## Cache-Handles

`cache_id`-Werte mit dem Präfix `out_` verweisen auf vollständig gespeicherte
Antworten. `cache_get` liefert sie für MCP-Clients zurück; die CLI-Variante ist
`symbrowse cache get <id> [--range a-b]`. `store_full_text` verwendet denselben
Identifier und schreibt nicht mehr unter den archivierten `~/.cache/symfetch`-
Pfad.

## JSON-Modus (`read --json`)

```json
{
  "success": true,
  "data": {
    "url": "…",
    "title": "…",
    "lang": "…",
    "fetched_at": "…",
    "tokens_est": 123,
    "schema_type": "…",
    "markdown": "…",
    "truncated": false,
    "char_count": 500,
    "meta": {"status_code": 200, "truncated": false}
  }
}
```

Die Metadaten-Feldnamen (`url`, `title`, `lang`, `fetched_at`, `tokens_est`,
`schema_type`, `truncated`, `char_count`, `status_code`) sind die
symfetch-Feldnamen. `markdown`, `raw`, `outline` und `meta` sind die
dokumentierten browse-Erweiterungen (Inhalts-Träger).

## Suche (`search`, `search --json`)

`symbrowse search` und das MCP-Tool `search` liefern **ein** Dokument:
Treffer aus mehreren keyless Quellen, dedupliziert und mit Reciprocal Rank
Fusion sortiert. Die Feldnamen sind snake_case und stabil.

```json
{
  "success": true,
  "data": {
    "query": "rust async",
    "engine": "chrome",
    "limit": 10,
    "sources": [
      {"source": "duckduckgo", "status": "cool_down", "count": 0, "url": "…", "challenge": "duckduckgo_anomaly", "retry_after_seconds": 540, "note": "left alone after a duckduckgo_anomaly challenge (1x in a row); the next source answers instead"},
      {"source": "mojeek", "status": "challenge", "count": 0, "url": "…", "challenge": "mojeek_automated_queries", "retry_after_seconds": 600, "note": "…"},
      {"source": "wikipedia", "status": "timeout", "count": 0, "url": "…", "code": "operation_timeout", "error": "…"}
    ],
    "anti_bot": {
      "locale": "de-DE",
      "accept_language": "de-DE,de;q=0.9,en;q=0.8",
      "time_zone": "Europe/Berlin",
      "profiles": [
        {"source": "duckduckgo", "state": "search-duckduckgo", "restored": true, "saved": false}
      ]
    },
    "results": [
      {
        "title": "…",
        "url": "…",
        "snippet": "…",
        "source": "duckduckgo",
        "rank": 1,
        "engine": "chrome"
      }
    ]
  }
}
```

- `sources[]` steht in der Reihenfolge der angefragten Quellen und meldet
  `status` als `ok`, `challenge`, `cool_down`, `error` oder `timeout`. `count`
  zählt die Treffer **dieser** Quelle vor dem Zusammenführen.
- `challenge` nennt die erkannte Bot-Seiten-Familie (`duckduckgo_anomaly`,
  `cloudflare_challenge`, `google_unusual_traffic`, `mojeek_captcha`,
  `mojeek_automated_queries`, `altcha_challenge`, `recaptcha_challenge`):
  die Quelle war erreichbar, hat aber Ergebnisse verweigert. Das ist kein
  Fehler und auch nicht „keine Treffer".
- `cool_down` heißt: die Quelle wurde wegen einer früheren Challenge in dieser
  Session **nicht** gefragt. `challenge` nennt die Familie, die das ausgelöst
  hat, `retry_after_seconds` die Restzeit, `note` denselben Grund als Satz.
  `url` ist die URL, die gefragt worden wäre.
- `challenge` und `cool_down` tragen zusätzlich `retry_after_seconds` und
  `note`: die Challenge nennt damit direkt, wie lange die Quelle danach in Ruhe
  gelassen wird.
- `anti_bot` beschreibt die Schicht selbst: die aus dem System abgeleitete
  Locale (`locale`, `accept_language`, `time_zone`) und, für gerenderte
  Ergebnisseiten auf einer Engine mit State-Kommandos, je Quelle das Profil
  (`state`, `restored`, `saved`). Das Feld fehlt nicht, `profiles` fehlt ohne
  Profil.
- `error`/`timeout` tragen `code` und `error` des Daemons; die übrigen
  Quellen laufen weiter. Erst wenn **keine** Quelle mit `ok` oder `challenge`
  antwortet, schlägt `search` selbst mit dem Fehler der ersten Quelle fehl und
  legt alle Quellen-Status unter `error.details.sources` ab.
- `url` in `results` ist die URL, die eine Quelle tatsächlich genannt hat. Die
  Dedupe-Normalform (ohne `www.`, ohne Fragment, ohne Tracking-Parameter, ohne
  abschließenden Slash, `http` = `https`) bestimmt nur, wann zwei Treffer
  derselben Seite zu einem verschmelzen.
- `engine` ist die Engine der Session, die die Ergebnisseiten gerendert hat.

## Truncate-Semantik

Wie symfetch gilt ein Zeichenbudget (Default 15 000 Zeichen, identisch zu
symfetch `char_limit`). Bei Überschreitung werden Kopf und Fuß des Inhalts
zurückgegeben, der mittlere Teil ist markiert:

```text
… [truncated: N runes omitted] …
```

`truncated: true` und `meta.truncated: true` signalisieren den Zustand. Das
Ablegen des Vollinhalts im Cache ist Teil des Token-Budget-Vorhabens (B-19)
und gehört nicht zu `read`.

## Engine-Capabilities (`engine.info`, Schema-Version 4)

Ab Schema-Version 4 meldet der Daemon-Frame `engine.info` den
Fähigkeits-Deskriptor der aktiven Session-Engine (Issue #295). Vor dem ersten
Launch der Session-Engine wird der geplante Engine gemeldet, danach der
tatsächlich laufende. Das Schema ist stabil und maschinenlesbar:

```json
{
  "success": true,
  "data": {
    "kind": "chrome",
    "launch_mode": "launch",
    "interfaces": ["A11yAuditor", "…", "TabManager"],
    "unsupported": []
  }
}
```

- `kind` — Engine-Implementierung (`chrome`, `static`, …).
- `launch_mode` — `launch` (eigener Browserprozess) oder `attach` (Verbindung
  zu einem bestehenden DevTools-Endpoint, Issue #296).
- `interfaces` — die implementierten optionalen Engine-Erweiterungen, aus der
  kanonischen Liste `OPTIONAL_INTERFACE_NAMES` in
  [`capabilities.rs`](../crates/symbrowse-engine/src/capabilities.rs).
- `unsupported` — die bekannten optionalen Erweiterungen, die die Engine
  nicht unterstützt. Ein Aufruf einer nicht unterstützten Operation schlägt
  mit dem typisierten
  [`UnsupportedOperation`](../crates/symbrowse-engine-chrome/src/full.rs) fehl — nie mit einem
  plausibel aussehenden Teilergebnis.

`symbrowse doctor` meldet den Deskriptor im Check `engine`
(`doctor_inner` in [`extra.rs`](../crates/symbrowse-cli/src/extra.rs)), damit
Diagnose und Laufzeit nie über die Engine-Grenze auseinanderliegen. Der Frame
`engine.info` selbst ist im Rust-Quellcode nicht implementiert (kein Treffer
unter `browse/crates/*/src`); belegt ist er nur durch die eingefrorene
Daemon-Beobachtung in
[`go_chrome.json`](../crates/symbrowse-daemon/tests/fixtures/daemon_oracle/go_chrome.json).
