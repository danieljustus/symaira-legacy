# Changelog

Notable changes to this repository. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.23.0] - 2026-12-17

This release changes Brain. `symbrain usage` gives every per-login row a stable `account_id`, and `usage
claim-reset --confirm` binds the spend to the confirmed login and grant. `symbrain setup --from-source --modules
browse` builds and installs the WebKit helper beside `symbrowse`, and the helper compiles in Swift 6. `symbrain skills
sync` repairs stale managed copy-mode installs and symlink installs whose render tree was deleted. `symbrowse` finds
`symbrain` next to itself, and `symbrain setup` installs `symcockpit` 0.17.0. The entries are listed under
`[v0.23.0]` in `brain/CHANGELOG.md`.

## [0.22.0] - 2026-12-13

This release changes Brain Browse: `symbrowse --engine webkit-helper` runs the offscreen WebKit helper as an opt-in
daemon engine on macOS 15+, the bot-detection probe no longer flags real Safari, and the Browse daemon suites run
locally again. On macOS the `symbrain` archive and the `symaira` Homebrew formula now carry the signed and notarized
`symbrowse-webkit-helper` next to `symbrowse`. The entries are listed under `[v0.22.0]` in `brain/CHANGELOG.md`.

## [0.21.0] - 2026-12-12

This release changes only Brain Browse: the Chrome and Firefox engines no longer expose automation markers,
`symbrowse search` paces its sources and reports `cool_down`, the Firefox engine can run a user-installed Camoufox,
and the source tree gains a prototype of an offscreen WebKit helper. The entries are listed under `[v0.21.0]` in
`brain/CHANGELOG.md`.

## [0.20.0] - 2026-12-12

The Brain and Browse changes of this release (Browse MCP tools for state, network, debug and flows, `symbrowse
search`, `state check`, the Safari engine fixes, typed `approval_timeout`, the `symbrain doctor` shadowed-worker row)
are listed under `[v0.20.0]` in `brain/CHANGELOG.md`.

### Fixed

- The Homebrew `symaira` formula installs the bundled workers next to `symaira`: it pulls the signed `symbrain`
  archive of the same release as a resource and puts `symbrowse` (plus `symoperate` and `symscope` on macOS) into
  the keg's `bin`, so `symaira agents browse` no longer falls back to an older managed or `PATH` copy. The formula
  conflicts with the retired `danieljustus/tap/symbrowse` formula and its test runs every installed worker (#1529).
- hyper-util moves to 0.1.22 in every workspace and rand to 0.10.5 in the Browse workspace.

## [0.19.0] - 2026-12-10

The Brain change of this release, `SYMBROWSE_KEY_SOURCE` for pinning the `symbrowse` state key to one source, is
listed under `[v0.19.0]` in `brain/CHANGELOG.md`.

### Changed

- The macOS and iOS apps and the Project Journal client build against Symaira CoreKit 0.31.2 (was 0.31.0), the
  CoreKit release the Rust crates already use since 0.18.0.
- unicode-segmentation moves to 1.14.0 and the fuzz harness to libfuzzer-sys 0.4.13.

## [0.18.0] - 2026-12-09

Desktop and Brain ship together again under one `v0.18.0` tag. Brain changes of this release (skills secret scan,
`skills diff`, temporal memory search, pending memory conflicts, bounded MCP list results, the memory sync fix for
missing consolidation targets) are listed under `[v0.18.0]` in `brain/CHANGELOG.md`.

### Added

- `symdesk pdf compress <input> [-o out] [--preset light|standard|strong] [--dry-run] [--json]` and the MCP tool
  `pdf_compress` (write mode) make a PDF smaller without changing its content: embedded photos above the preset
  resolution are downsampled and re-encoded as JPEG, Flate streams are recompressed, and unreachable objects, unused
  resources and (standard/strong) XMP metadata are dropped. Text, vector content, links, outlines, form fields and
  masked images are never rewritten, a re-encode is kept only when it is smaller, and the output is always a new
  file (`--force` to overwrite an existing output; the input is never overwritten) (#1408).
- `symaira migrate-layout` runs the one-time copy of the legacy `symdesk`/`symbrain` state into the `symaira`
  layout on purpose. Run it once after upgrading from 0.16.x or earlier, before MCP clients start: with a large data
  directory the copy takes minutes, longer than MCP clients wait for `initialize`. Any state command still copies
  on first use, and now prints one stderr line before a copy starts so it does not look hung (#1498).
- `SYMDESK_OLLAMA_EMBED_MODE=native` (`SYMAIRA_OLLAMA_EMBED_MODE` under `symaira`) sends local embedding requests to Ollama's
  native `/api/embed` route with `options.num_ctx` bounded to 2048 tokens (4096 for long inputs) and a 30-second
  `keep_alive`. Without it a 0.6B embedding model stayed resident at its full 32768-token context (about 4.8 GB) and
  reloaded after Ollama's five-minute keep-alive. The default request stays the recorded `/v1/embeddings` wire (#1421).

### Fixed

- serde, serde_core and serde_derive move from the yanked 1.0.229 to 1.0.230 in every lockfile, together with
  Symaira CoreKit 0.31.2, which carries the same pin. `cargo audit` refused the yanked release and blocked every
  build from source with `--locked`.

## [0.17.0] - 2026-12-02

First unified release: Symaira Desktop and Symaira Brain ship from this repository under one `v0.17.0` tag
(Homebrew formula `symaira`, cask `symaira-app`; the `symdesk`, `symbrain` and `symroom` commands stay as links).
The app accepts only a Symaira Vault binary signed as `com.symaira.symvault`, so it needs Symaira Vault 0.26.0 or
later.

### Added

- `symdesk serve --memory` (also `SYMDESK_SERVE_MEMORY` and the Home Assistant option `memory_enabled`; default off,
  plan P8) mounts Brain's memory HTTP API (the 13 `/api/status`, `/api/sync/*`, `/api/set`, ... paths) on the same
  listener, using the handler `symbrain memory serve` runs. The memory API keeps its own JWT authentication: Desktop's
  admin, worker and named-user tokens are not accepted on its paths and a memory JWT is not accepted on `/api/v1/*`.
  No memory route is public: `GET /api/status`, which `symbrain memory serve` answers without credentials, needs a memory JWT here. At most 128 memory requests are handled at once (Brain's bound). An explicit `memory_enabled: false` in the options file beats `SYMDESK_SERVE_MEMORY`, and a single `--tls-cert`/`--tls-key` is refused with the module on before anything is created. It is served on a loopback listener only (decision D6): `serve` refuses to start with the module on when the listener
  is not loopback or TLS is configured, before it creates a database or a signing secret. With the module off the
  recorded HTTP surface is byte-identical. `compose.yaml` gains the `memory` profile (`symdesk-server-memory`, host
  network, loopback). `symbrain-memory` exposes `http::Server::handle` generically over the request body and
  `symbrain-cli` exposes `memory_http_server`; `symbrain memory serve` is unchanged. See `docs/SELF_HOSTING.md`.

- `symdesk memory status [--json]` reports the memory backend in use (`embedded` Brain store, the
  `symmemory` program, or none), the resolved Brain memory database, whether it exists, its schema
  state and, when no backend is available, why. It predicts what the next memory command will do and performs no write and
  never opens the user's database with SQLite: it migrates nothing, changes no file mode and creates, removes, locks or
  changes no database, `-wal`, `-shm` or folder entry (the schema is read from a private snapshot: the database and its
  `-wal` are copied with plain reads into a `0700` directory under `TMPDIR`, at most 512 MiB, only the copy is opened and
  the directory is removed again; where no snapshot can be had, because the files are too large, keep changing or the
  copy cannot be made, the state is `unchecked`, conservatively, and the new `schema_check` field says why: `read`,
  `too_large`, `changed_during_check`, `not_readable` or `copy_unreadable`). It runs the
  same selection as a memory command, stopped before the open, sharing its existence check, Brain's own folder rule and
  schema refusals, and adds a permission-based prediction of the write access Brain's open needs; `schema_action` (`none`,
  `migrate_on_first_use`, `refuse`) says what the command will do to the schema. The prediction can differ if the
  database changes before that command. The real selection refuses nothing that Brain's own open does not refuse.
  It exits 0 when memory is unavailable. The macOS Discover card reads it. `symdesk doctor` is unchanged.

- `symdesk mcp` serves the symingest PDF tools under their legacy names: `split_pdf`,
  `merge_pdf` and `rotate_pdf` are aliases of `desk_split_pdf`, `desk_merge_pdf` and
  `desk_rotate_pdf`, and accept the legacy argument names (`input_path`, `split_at`,
  `input_paths`, `output_path`, `ingest`). Their answers are symdesk's (`parts`, `output`,
  `ingested_paths`), not Go's `output_paths`. This diverges from Go, which accepted any
  path: a call by a legacy tool name keeps its paths in the configured vault whatever
  argument names it uses, and a canonical `desk_*` call with symdesk arguments is not
  restricted, as before.

### Changed

- Memory defaults to the embedded Brain library (closes desktop#1403, plan P4): `SYMDESK_MEMORY`
  defaults to `auto` (the Brain memory database when it already exists, else `symmemory` when on
  `PATH`, else memory is unavailable; never an error, never creates a database) and the
  `embedded-memory` feature of `symdesk-cli` is on by default. `--no-default-features` builds the
  process-only configuration. The Discover card and the companion-tools list no longer point at the
  archived `symmemory` repository or Homebrew tap.

- `symdesk paperless migrate` follows a server-supplied `next` link only when its scheme
  and host are those of the configured instance; the port is set to the configured one,
  as before. Any other link is refused before a request is made, so the API token is never
  sent to another host. Each document download is bounded to 600 seconds overall, body
  included.
- `list_jobs` (MCP, the legacy alias of `desk_ingest_jobs`) reads its `limit` as the
  symingest tool did: a positive integer caps the list, and an absent, `null`, zero or
  negative `limit` lists every job. A `limit` that is neither an integer nor `null` is a
  tool error. It used to be ignored, and the first 100 jobs were listed whatever the
  argument. `desk_ingest_jobs` takes no arguments and still lists the first 100.
- The MCP `import_paperless` bounds the OCR of each document by the time left to the call's
  deadline, between 60 and 600 seconds, for tesseract and for the Ollama vision engine. A
  vision request waits no longer than that bound. A document under way at the deadline
  finishes within its 600-second download bound and an OCR of at least 60 seconds, so the call
  can end up to 660 seconds after its deadline.
- OCR children (tesseract, pdftoppm, sips) run in their own process group. A timeout or an
  OCR cancellation kills the child and every process it started, so a helper that inherits
  the output pipes no longer holds the call. This applies to the CLI and `worker` OCR too;
  the CLI OCR stays unbounded. The group is also killed after a child that ended normally,
  after it has been reaped.
- SIGINT and SIGTERM stop `symdesk mcp`, `symdesk paperless migrate`, `symdesk ingest <file>`,
  `symdesk ingest reocr` and `symdesk mail fetch` together with their OCR
  children, which a terminal's Ctrl-C no longer reaches because each one leads its own process
  group: the OCR runs are cancelled, the children are killed with their groups, and the process
  then dies by that same signal (the default action is restored and the signal raised again,
  as the frozen Go recording expects; no 130/143 exit status). `kill -9` cannot be handled and leaves a
  running OCR child to finish. A second signal ends the 10-second wait for the children at once.
  `worker` keeps its recorded graceful exit 0. A cancel does not abort a vision (Ollama) request
  already sent.
- `symdesk serve --local-worker` keeps its recorded graceful shutdown (exit 0) and now also
  stops the OCR child groups of its built-in worker before it returns: the worker thread was
  not joined, so the process could end first and leave the separately grouped OCR child
  running. The wait is bounded to 10 seconds and does not count signals, so a second signal does not
  shorten it. A second SIGINT or SIGTERM
  of the other commands waits up to 500 ms for a run that is counted but has not yet listed its
  child's group before it kills the groups (best effort: a run stalled longer than that can
  still start its child afterwards).
- `symdesk mcp` removes the download residue of killed imports (`symingest-import-<digits>.tmp`,
  optionally with an extension) older than six hours from the temporary directory at the
  start of each import. Only regular files owned by the user are removed, never links or
  foreign names. Age is the file's modification time, which is not the time of the last read
  (see docs/mcp-ingest-migration.md).
- Answers to concurrent `tools/call` requests can arrive out of request order; clients match
  them by `id`. This is documented, not changed.
