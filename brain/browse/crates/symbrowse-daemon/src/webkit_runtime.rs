#![cfg(target_os = "macos")]

//! The offscreen WebKit helper as a daemon engine (`--engine webkit-helper`,
//! #1570).
//!
//! The helper (`brain/browse/webkit-helper`, product `symbrowse-webkit-helper`)
//! is a signed Swift program that hosts one `WKWebView` in a window that is
//! never ordered front, with its own non-persistent data store. It speaks
//! line-delimited JSON over one UNIX socket; the client is
//! [`symbrowse_engine_safari::WebKitHelper`].
//!
//! This module is the daemon's supervision and command mapping:
//!
//! - **Location.** The helper is looked up as a sibling of the running
//!   `symbrowse` executable (that is where the release archive and the Homebrew
//!   keg put it), overridable with `SYMBROWSE_WEBKIT_HELPER`. A missing helper is
//!   the typed `engine_unavailable` error naming both candidates; no other
//!   engine and no static mode ever answers in its place.
//! - **One instance per session.** Exactly one helper process belongs to one
//!   daemon session; sequential commands reuse it. It is killed when the runtime
//!   is dropped and asked to `shutdown` on close.
//! - **Restart on crash.** A helper that ends unexpectedly is reaped, replaced
//!   by a fresh process, and the command that hit the dead pipe answers with a
//!   typed `operation_failed` naming the restart — the page state is gone, so
//!   silently replaying the command could duplicate its side effects.
//! - **Honest scope.** navigate, read, eval, screenshot and cookies. Every other
//!   command answers the typed `unsupported` error; the capability partition
//!   says the same.
//!
//! The engine reports `window.outerWidth`/`outerHeight` of `0`, a real property
//! of an embedded `WKWebView`: it has no window chrome of its own. That is the
//! accepted measurement signal documented in `docs/engines.md`; the values are
//! deliberately **not** patched (`outerWidth = innerWidth` is itself detectable).

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde_json::{Map, Value, json};
use symbrowse_engine::capabilities::{Capabilities, capabilities_for};
use symbrowse_engine_safari::{
    HelperOptions, Navigation, WEBKIT_HELPER_BINARY, WEBKIT_HELPER_ENGINE_KIND, WebKitHelper,
    WebKitHelperError,
};

use crate::{DaemonError, Frame, HandlerResult, SessionSpec, codes};

/// Environment override for the helper path (a test hook and a source-install
/// escape hatch; the shipped lookup is the sibling of `symbrowse`).
pub const HELPER_ENV: &str = "SYMBROWSE_WEBKIT_HELPER";

/// Viewport of the offscreen web view (the probe baseline of #1561).
const VIEWPORT: (u32, u32) = (1440, 900);

/// Largest evaluation script accepted, like the Safari runtimes.
const MAX_SCRIPT_BYTES: usize = 1024 * 1024;

static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1);

/// File name of the helper socket inside its private session directory.
const SOCKET_NAME: &str = "h.sock";

/// Resolves the helper executable for this daemon.
///
/// Order: the session's configured engine executable (`executable_path`, the
/// same override Firefox uses), else `SYMBROWSE_WEBKIT_HELPER`, else the sibling
/// of the running `symbrowse`. A path that does not exist is refused with the
/// typed `engine_unavailable` error naming every candidate — the engine never
/// falls back to Safari, Chrome or static mode.
pub fn resolve_helper(explicit: Option<&Path>) -> Result<PathBuf, DaemonError> {
    let sibling = std::env::current_exe().ok().map(|exe| {
        exe.parent()
            .unwrap_or(Path::new("."))
            .join(WEBKIT_HELPER_BINARY)
    });
    let configured = explicit
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let from_env = std::env::var_os(HELPER_ENV).map(PathBuf::from);
    for candidate in [configured.as_ref(), from_env.as_ref(), sibling.as_ref()]
        .into_iter()
        .flatten()
    {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    let mut candidates: Vec<String> = Vec::new();
    if let Some(path) = configured {
        candidates.push(format!("configured engine executable: {}", path.display()));
    }
    if let Some(path) = from_env {
        candidates.push(format!("{HELPER_ENV}={}", path.display()));
    }
    if let Some(path) = sibling {
        candidates.push(format!("beside symbrowse: {}", path.display()));
    }
    Err(DaemonError {
        code: codes::ENGINE_UNAVAILABLE.into(),
        message: format!(
            "the webkit-helper engine needs the {WEBKIT_HELPER_BINARY} executable; tried {}",
            if candidates.is_empty() {
                "no candidate (the running executable has no directory)".to_owned()
            } else {
                candidates.join(" and ")
            }
        ),
        hint: format!(
            "install the symbrain release archive or Homebrew formula symaira (the helper ships beside symbrowse), run `symbrain setup --from-source <brain> --modules browse` on macOS, or point {HELPER_ENV} at a built {WEBKIT_HELPER_BINARY}"
        ),
        ..Default::default()
    })
}

/// One supervised helper process and the last URL it loaded.
pub struct WebKitRuntime {
    helper: PathBuf,
    /// Private (0700) directory this session created for its socket.
    socket_dir: PathBuf,
    socket: PathBuf,
    command_timeout: Duration,
    session: Option<WebKitHelper>,
    /// Last navigated URL, for the policy gate's prompt target. A plain `Mutex`
    /// so the synchronous `current_page_url` can read it without the async
    /// runtime lock.
    url: Arc<Mutex<String>>,
    restarts: u32,
}

impl WebKitRuntime {
    /// Starts (or prepares to start) the helper for `spec`.
    pub fn launch(spec: &SessionSpec) -> Result<Self, DaemonError> {
        let helper = resolve_helper(Some(&spec.executable_path))?;
        let socket_dir = private_socket_dir()?;
        let socket = socket_dir.join(SOCKET_NAME);
        Ok(Self {
            helper,
            socket_dir,
            socket,
            command_timeout: spec.operation_timeout,
            session: None,
            url: Arc::new(Mutex::new(String::new())),
            restarts: 0,
        })
    }

    /// Capability partition of this engine: only what the command mapping serves.
    #[must_use]
    pub fn planned_capabilities() -> Capabilities {
        let mut capabilities = capabilities_for(
            WEBKIT_HELPER_ENGINE_KIND,
            [
                "CookieEngine",
                "InspectionEngine",
                "NavigationStateProvider",
                "ScreenshotEngine",
            ],
        );
        capabilities.launch_mode = "child".to_owned();
        capabilities
    }

    /// Path of the helper binary this runtime supervises.
    #[must_use]
    pub fn helper_path(&self) -> &Path {
        &self.helper
    }

    /// Restarts seen in this session, for the shutdown log.
    #[must_use]
    pub fn restart_count(&self) -> u32 {
        self.restarts
    }

    /// Last URL this helper loaded, for the gate's prompt target.
    #[must_use]
    pub fn current_url(&self) -> String {
        self.url
            .lock()
            .map(|url| url.clone())
            .unwrap_or_else(|_| String::new())
    }

    /// Asks the helper to exit and reaps it.
    pub async fn close(&mut self) {
        if let Some(helper) = self.session.take() {
            let _ = helper.shutdown().await;
        }
    }

    /// Helper identity for `engine.info`: Safari version and measured user agent.
    pub async fn info(&mut self) -> Result<Value, WebKitHelperError> {
        let helper = self
            .session()
            .await
            .map_err(|error| WebKitHelperError::Protocol {
                message: error.message,
            })?;
        helper.info().await
    }

    /// The single live helper, started on first use.
    async fn session(&mut self) -> Result<&mut WebKitHelper, DaemonError> {
        if self.session.is_none() {
            let mut options = HelperOptions::new(self.helper.clone(), self.socket.clone())
                .with_viewport(VIEWPORT.0, VIEWPORT.1);
            options.command_timeout = self.command_timeout;
            let helper = WebKitHelper::spawn(options)
                .await
                .map_err(|error| helper_failure(&self.helper, &self.socket, &error))?;
            self.session = Some(helper);
        }
        Ok(self.session.as_mut().expect("the helper was just ensured"))
    }

    /// Sends one command, restarting a helper whose pipe died.
    ///
    /// A restart answers with a typed error instead of replaying the command:
    /// the page is blank afterwards, and a replayed navigation or evaluation
    /// would run twice. The replacement process is already up, so the next
    /// command works.
    async fn send(
        &mut self,
        command: &str,
        fields: Map<String, Value>,
        deadline: Duration,
    ) -> Result<Value, DaemonError> {
        let helper = self.session().await?;
        match helper.request(command, fields, deadline).await {
            Ok(value) => Ok(value),
            Err(error) if is_connection_loss(&error) => {
                let details = error.to_string();
                // Drop first: `Drop` kills the child and removes the socket.
                self.session = None;
                self.restarts += 1;
                if let Ok(mut url) = self.url.lock() {
                    url.clear();
                }
                self.session().await.map_err(|restart| DaemonError {
                    message: format!(
                        "the webkit helper ended ({details}) and could not be restarted: {}",
                        restart.message
                    ),
                    ..restart
                })?;
                Err(DaemonError {
                    code: codes::OPERATION_FAILED.into(),
                    message: format!(
                        "the webkit helper process ended ({details}); it was restarted and the page state is gone"
                    ),
                    hint: "re-open the URL before continuing; the helper is a fresh, blank page"
                        .into(),
                    details: Some(json!({ "restarted": true, "restarts": self.restarts })),
                    ..Default::default()
                })
            }
            Err(error) => Err(helper_failure(&self.helper, &self.socket, &error)),
        }
    }

    /// Runs one gated daemon command against the helper.
    pub async fn command(&mut self, frame: &Frame, timeout: Duration) -> HandlerResult {
        let args = frame
            .args
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        match frame.cmd.as_str() {
            "open" | "goto" => {
                let url = required(&args, "url")?;
                let navigation = self.navigate(url, timeout).await?;
                Ok((
                    Some(serde_json::to_value(navigation).map_err(runtime_error)?),
                    Vec::new(),
                ))
            }
            "read" => {
                if let Some(url) = args
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|url| !url.is_empty())
                {
                    self.navigate(url, timeout).await?;
                }
                // The same material Chrome returns for `read` (`READ_MATERIAL`),
                // as a returning function body.
                let value = self
                    .evaluate(&evaluation_script(symbrowse_engine_chrome::READ_MATERIAL))
                    .await?;
                Ok((Some(value), Vec::new()))
            }
            "eval" => {
                let expression = required(&args, "expression")?;
                if expression.trim().is_empty() {
                    return Err(malformed("eval requires a non-empty expression"));
                }
                let value = self
                    .evaluate_reported(&evaluation_script(expression))
                    .await?;
                Ok((Some(value), Vec::new()))
            }
            "get.text" | "get.html" | "get.title" | "get.url" | "get.count" | "get.value"
            | "get.attr" | "get.box" | "get.styles" | "is.visible" | "is.enabled"
            | "is.checked" => {
                let selector = args
                    .get("selector")
                    .and_then(Value::as_str)
                    .unwrap_or("body");
                let kind = frame
                    .cmd
                    .strip_prefix("get.")
                    .or_else(|| frame.cmd.strip_prefix("is."))
                    .unwrap_or("text");
                let value = self.inspect(selector, kind).await?;
                if frame.cmd == "get.attr" {
                    let attribute = required(&args, "attribute")?;
                    Ok((
                        Some(value.get(attribute).cloned().unwrap_or(Value::Null)),
                        Vec::new(),
                    ))
                } else {
                    Ok((Some(value), Vec::new()))
                }
            }
            "screenshot" => {
                let value = self.screenshot(&args).await?;
                Ok((Some(value), Vec::new()))
            }
            "cookies.list" => {
                let cookies = self.cookies().await?;
                let value = json!({
                    "origin": self.current_url(),
                    "cookies": cookies,
                });
                Ok((Some(value), Vec::new()))
            }
            "cookies.set" => {
                let value = self.set_cookie(&args, timeout).await?;
                Ok((Some(value), Vec::new()))
            }
            "cookies.clear" => {
                let value = self.clear_cookie(&args, timeout).await?;
                Ok((Some(value), Vec::new()))
            }
            other => Err(unsupported(other)),
        }
    }

    async fn navigate(&mut self, url: &str, timeout: Duration) -> Result<Navigation, DaemonError> {
        let helper = self.session().await?;
        let navigation = helper
            .navigate(url, timeout)
            .await
            .map_err(|error| helper_failure(&self.helper, &self.socket, &error))?;
        if let Ok(mut current) = self.url.lock() {
            current.clone_from(&navigation.url);
        }
        Ok(navigation)
    }

    /// Runs `script` (an async function body) and unwraps the helper's value.
    async fn evaluate(&mut self, script: &str) -> Result<Value, DaemonError> {
        if script.len() > MAX_SCRIPT_BYTES {
            return Err(malformed("evaluation script exceeds 1 MiB"));
        }
        let mut fields = Map::new();
        fields.insert("script".to_owned(), json!(script));
        let value = self.send("evaluate", fields, self.command_timeout).await?;
        Ok(value.get("value").cloned().unwrap_or(Value::Null))
    }

    /// The `get.*`/`is.*` surface, as the same DOM questions Chrome asks.
    ///
    /// `element_lookup` and friends live inside the Chrome engine's private
    /// module, so the expressions are restated here instead of reaching into
    /// another crate's internals (crate-boundary rule). A selector that matches
    /// nothing answers the daemon's `not_found` code, like Chrome's
    /// `SelectorNotFound`.
    async fn inspect(&mut self, selector: &str, kind: &str) -> Result<Value, DaemonError> {
        let quoted = serde_json::to_string(selector).map_err(runtime_error)?;
        let found = format!("const e = document.querySelector({quoted}); if (!e) {{");
        let expression = match kind {
            "count" => format!("return document.querySelectorAll({quoted}).length;"),
            "title" => "return document.title;".to_owned(),
            "url" => "return location.href;".to_owned(),
            "text" => format!(
                "{found} return {{symbrowseMissingSelector: true}}; }} return e.innerText ?? '';"
            ),
            "html" => format!(
                "{found} return {{symbrowseMissingSelector: true}}; }} return e.innerHTML ?? '';"
            ),
            "value" => format!(
                "{found} return {{symbrowseMissingSelector: true}}; }} return e.value ?? null;"
            ),
            "attr" => format!(
                "{found} return {{symbrowseMissingSelector: true}}; }} return Object.fromEntries([...e.attributes].map(a => [a.name, a.value]));"
            ),
            "box" => format!(
                "{found} return {{symbrowseMissingSelector: true}}; }} const r = e.getBoundingClientRect(); return {{x: r.x, y: r.y, width: r.width, height: r.height}};"
            ),
            "styles" => format!(
                "{found} return {{symbrowseMissingSelector: true}}; }} const c = getComputedStyle(e); return {{display: c.display, visibility: c.visibility, opacity: c.opacity, color: c.color, backgroundColor: c.backgroundColor}};"
            ),
            "visible" | "enabled" | "checked" => format!(
                "{found} return false; }} if ({kind:?} === 'checked') return !!e.checked; if ({kind:?} === 'enabled') return !e.disabled; const r = e.getBoundingClientRect(), c = getComputedStyle(e); return c.display !== 'none' && c.visibility !== 'hidden' && c.opacity !== '0' && r.width > 0 && r.height > 0;"
            ),
            other => return Err(unsupported_kind(other)),
        };
        // `expression` is a function body (`return …`), the helper's contract.
        let value = self.evaluate(&expression).await?;
        if value.get(MISSING_SELECTOR_FIELD).and_then(Value::as_bool) == Some(true) {
            return Err(DaemonError {
                code: "not_found".into(),
                message: format!("no element matches selector {selector:?}"),
                hint: "use snapshot or find to list the elements that do match".into(),
                details: Some(json!({"selector": selector})),
                ..Default::default()
            });
        }
        Ok(value)
    }

    async fn cookies(&mut self) -> Result<Vec<Value>, DaemonError> {
        let value = self
            .send("cookies.get", Map::new(), self.command_timeout)
            .await?;
        let rows = value
            .get("cookies")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(rows
            .into_iter()
            .map(|cookie| {
                json!({
                    "name": cookie.get("name").cloned().unwrap_or(Value::Null),
                    "value": cookie.get("value").cloned().unwrap_or(Value::Null),
                    "domain": cookie.get("domain").cloned().unwrap_or(Value::Null),
                    "path": cookie.get("path").cloned().unwrap_or(Value::Null),
                    "secure": cookie.get("secure").and_then(Value::as_bool).unwrap_or(false),
                    "http_only": cookie.get("http_only").and_then(Value::as_bool).unwrap_or(false),
                    "expires": cookie.get("expires_at").cloned().unwrap_or(Value::Null),
                })
            })
            .collect())
    }

    async fn set_cookie(
        &mut self,
        args: &Map<String, Value>,
        timeout: Duration,
    ) -> Result<Value, DaemonError> {
        let cookie = args
            .get("cookie")
            .and_then(Value::as_object)
            .ok_or_else(|| malformed("cookies.set requires a cookie object"))?;
        let name = cookie
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| malformed("cookie name is required"))?;
        let mut fields = Map::new();
        fields.insert("cookies".to_owned(), json!([cookie_row(cookie, args)]));
        let value = self.send("cookies.set", fields, timeout).await?;
        let stored = value.get("stored").and_then(Value::as_u64).unwrap_or(0);
        if stored == 0 {
            return Err(DaemonError {
                code: codes::OPERATION_FAILED.into(),
                message: format!("the webkit helper stored no cookie {name:?}"),
                hint: "a cookie needs a name, a value and (for a URL) a matching domain".into(),
                ..Default::default()
            });
        }
        Ok(json!({ "set": name }))
    }

    /// Removes one cookie by overwriting it with an expired one.
    ///
    /// The helper protocol has no delete command (WebKit's cookie store mutates
    /// through `setCookie` only), so the cookie's own domain and path are reused
    /// with an expiry in the past — which is what the store deletes on.
    async fn clear_cookie(
        &mut self,
        args: &Map<String, Value>,
        timeout: Duration,
    ) -> Result<Value, DaemonError> {
        let name = required(args, "name")?;
        let existing = self
            .cookies()
            .await?
            .into_iter()
            .filter(|cookie| cookie["name"].as_str() == Some(name))
            .collect::<Vec<_>>();
        if existing.is_empty() {
            return Ok(json!({ "cleared": name, "present": false }));
        }
        let rows: Vec<Value> = existing
            .iter()
            .map(|cookie| {
                json!({
                    "name": name,
                    "value": "",
                    "domain": cookie.get("domain").cloned().unwrap_or(Value::Null),
                    "path": cookie.get("path").cloned().unwrap_or(Value::Null),
                    "expires_at": 1.0,
                })
            })
            .collect();
        let mut fields = Map::new();
        fields.insert("cookies".to_owned(), json!(rows));
        self.send("cookies.set", fields, timeout).await?;
        Ok(json!({ "cleared": name, "present": true }))
    }

    async fn screenshot(&mut self, args: &Map<String, Value>) -> Result<Value, DaemonError> {
        let format = args
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("png")
            .to_ascii_lowercase();
        if !format.is_empty() && format != "png" {
            return Err(unsupported_format(&format));
        }
        let path = output_path(args)?;
        let mut fields = Map::new();
        fields.insert("path".to_owned(), json!(path.to_string_lossy()));
        let value = self
            .send("screenshot", fields, self.command_timeout)
            .await?;
        Ok(json!({
            "path": value.get("path").cloned().unwrap_or(Value::Null),
            "format": "png",
            "width": value.get("width").cloned().unwrap_or(Value::Null),
            "height": value.get("height").cloned().unwrap_or(Value::Null),
            "bytes": value.get("bytes").cloned().unwrap_or(Value::Null),
        }))
    }

    /// Runs `script` and reports a page exception the way Chrome's runtime does.
    async fn evaluate_reported(&mut self, script: &str) -> Result<Value, DaemonError> {
        match self.evaluate(script).await {
            Ok(value) => Ok(json!({
                "type": json_type(&value),
                "value": value,
                "description": "",
                "exception_text": "",
            })),
            Err(error) if error.code == "script_error" => Ok(json!({
                "type": "",
                "value": Value::Null,
                "description": "",
                "exception_text": error.message,
            })),
            Err(error) => Err(error),
        }
    }
}

impl Drop for WebKitRuntime {
    fn drop(&mut self) {
        // `WebKitHelper`'s own `Drop` kills the child; taking it here makes the
        // ordering explicit and removes the socket, then the private directory
        // this session created goes too (non-recursive: it only ever held the
        // socket).
        self.session.take();
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_dir(&self.socket_dir);
    }
}

/// `eval` takes an expression; the helper evaluates an async function body.
///
/// A single expression becomes `return (...)`, which keeps object literals and
/// `await` working. A statement sequence (or a call that already returns) is
/// handed to the page's own `eval`, so `const a = 1; a + 1` and a trailing
/// semicolon keep working instead of turning into a syntax error.
///
/// The `eval` in the generated string is page JavaScript running in the page's
/// own world — the product's documented `eval` surface, not host code. It never
/// sees anything but the expression the caller asked the engine to evaluate.
#[must_use]
pub fn evaluation_script(expression: &str) -> String {
    let trimmed = expression.trim().trim_end_matches(';').trim_end();
    if trimmed.is_empty() {
        return "return undefined;".to_owned();
    }
    if trimmed.contains(';') || trimmed.contains('\n') {
        return format!("return eval({});", json!(expression));
    }
    format!("return ({trimmed});")
}

/// The helper's `type` name for a JSON value, mirroring `Runtime.evaluate`.
fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "undefined",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) | Value::Object(_) => "object",
    }
}

fn cookie_row(cookie: &Map<String, Value>, args: &Map<String, Value>) -> Value {
    let mut row = Map::new();
    for key in ["name", "value"] {
        if let Some(value) = cookie.get(key) {
            row.insert(key.to_owned(), value.clone());
        }
    }
    let domain = cookie
        .get("domain")
        .and_then(Value::as_str)
        .filter(|domain| !domain.is_empty())
        .map(str::to_owned)
        .or_else(|| args.get("url").and_then(Value::as_str).and_then(host_of));
    if let Some(domain) = domain {
        row.insert("domain".to_owned(), json!(domain));
    }
    if let Some(path) = cookie.get("path").and_then(Value::as_str) {
        row.insert("path".to_owned(), json!(path));
    }
    if let Some(secure) = cookie.get("secure") {
        row.insert("secure".to_owned(), secure.clone());
    }
    if let Some(http_only) = cookie.get("http_only") {
        row.insert("http_only".to_owned(), http_only.clone());
    }
    if let Some(expires) = cookie.get("expires").and_then(Value::as_f64)
        && expires > 0.0
    {
        row.insert("expires_at".to_owned(), json!(expires));
    }
    Value::Object(row)
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, rest)| rest)?;
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit_once('@')
        .map_or_else(
            || rest.split(['/', '?', '#']).next().unwrap_or_default(),
            |(_, host)| host,
        );
    let host = host.split(':').next().unwrap_or_default();
    (!host.is_empty()).then(|| host.to_owned())
}

/// Where a screenshot lands: an explicit `path`, else `dir` + a generated name,
/// else the OS temp directory.
fn output_path(args: &Map<String, Value>) -> Result<PathBuf, DaemonError> {
    if let Some(path) = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
    {
        let path = PathBuf::from(path);
        return if path.is_absolute() {
            Ok(path)
        } else {
            Err(malformed("screenshot path must be absolute"))
        };
    }
    let dir = args
        .get("dir")
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    Ok(dir.join(format!("symbrowse-{stamp}.png")))
}

/// Creates this session's private socket directory: mode 0700, a fresh name,
/// in the OS temp directory or, when that is too deep, in `/tmp`.
///
/// `sockaddr_un.sun_path` is 104 bytes on Darwin, so a deep `TMPDIR` (a build
/// directory, a per-test root) cannot hold the socket and `/tmp` is the
/// conventional fallback. `/tmp` is shared by every local user, so the socket
/// never sits there directly: a predictable socket name could be occupied by
/// another user's listener, and the client would then hand its navigation,
/// cookies and scripts to that process. `mkdir` fails on any existing name
/// (also on a planted symlink) and the mode keeps other users out, so the
/// socket inside can only be the one our helper binds. Only when no directory
/// can be created within the length budget is the engine refused, with the
/// typed error naming the paths instead of failing later inside `bind`.
fn private_socket_dir() -> Result<PathBuf, DaemonError> {
    use std::os::unix::fs::DirBuilderExt;

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    let mut tried: Vec<String> = Vec::new();
    for base in [std::env::temp_dir(), PathBuf::from("/tmp")] {
        for _ in 0..8 {
            let sequence = NEXT_SOCKET.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("sbw-{}-{sequence}-{nonce:x}", std::process::id()));
            let socket = dir.join(SOCKET_NAME);
            if !symbrowse_engine_safari::socket_path_fits(&socket) {
                tried.push(format!("{} (too long)", socket.display()));
                break;
            }
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(dir),
                // Someone else holds this name: never reuse it, take the next.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    tried.push(format!("{} ({error})", dir.display()));
                    break;
                }
            }
        }
    }
    Err(DaemonError {
        code: codes::ENGINE_UNAVAILABLE.into(),
        message: format!(
            "no private socket directory for the webkit helper fits into {} bytes: {}",
            symbrowse_engine_safari::MAX_SOCKET_PATH_BYTES,
            tried.join(", ")
        ),
        hint: "run with a shorter TMPDIR; a UNIX socket path cannot exceed 103 bytes".into(),
        ..Default::default()
    })
}

fn required<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, DaemonError> {
    args.get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| malformed(&format!("the command requires {name:?}")))
}

fn is_connection_loss(error: &WebKitHelperError) -> bool {
    matches!(
        error,
        WebKitHelperError::Closed | WebKitHelperError::Socket { .. }
    )
}

/// Maps a client error to the daemon's typed codes; a refused command keeps the
/// helper's own code in the message so an agent can see what WebKit answered.
fn helper_failure(helper: &Path, socket: &Path, error: &WebKitHelperError) -> DaemonError {
    match error {
        WebKitHelperError::Timeout { operation, timeout } => DaemonError {
            code: codes::OPERATION_TIMEOUT.into(),
            message: format!("webkit-helper {operation} timed out after {timeout:?}"),
            ..Default::default()
        },
        // Kept separate from the generic code so `eval` can report a page
        // exception as `exception_text` (Chrome's `Runtime.evaluate` shape)
        // instead of failing the command. It never reaches a client.
        WebKitHelperError::Helper { code, message } if code == "script_error" => DaemonError {
            code: "script_error".into(),
            message: message.clone(),
            ..Default::default()
        },
        WebKitHelperError::Spawn { .. } => DaemonError {
            code: codes::ENGINE_UNAVAILABLE.into(),
            message: format!(
                "the webkit helper {} could not be started: {error}",
                helper.display()
            ),
            hint: format!(
                "the helper must be a signed executable that can host a WKWebView; expected {WEBKIT_HELPER_BINARY} beside symbrowse or {HELPER_ENV}"
            ),
            ..Default::default()
        },
        WebKitHelperError::InvalidUrl { url } => DaemonError {
            code: codes::MALFORMED_REQUEST.into(),
            message: format!("webkit-helper refuses the URL {url:?}"),
            hint: "only http, https, about and data URLs are loaded".into(),
            ..Default::default()
        },
        other => DaemonError {
            code: codes::OPERATION_FAILED.into(),
            message: format!(
                "webkit-helper {} (socket {}) answered: {other}",
                helper.display(),
                socket.display()
            ),
            ..Default::default()
        },
    }
}

fn malformed(message: &str) -> DaemonError {
    DaemonError {
        code: codes::MALFORMED_REQUEST.into(),
        message: message.to_owned(),
        ..Default::default()
    }
}

fn runtime_error(error: impl std::fmt::Display) -> DaemonError {
    DaemonError {
        code: codes::OPERATION_FAILED.into(),
        message: error.to_string(),
        ..Default::default()
    }
}

/// Marker object a missing selector answers with, so the absence of an element
/// is distinguishable from an element whose text is empty.
const MISSING_SELECTOR_FIELD: &str = "symbrowseMissingSelector";

fn unsupported_kind(kind: &str) -> DaemonError {
    DaemonError {
        code: "unsupported".into(),
        message: format!("webkit-helper engine: unsupported inspection kind: {kind}"),
        hint: "text, html, value, title, url, count, attr, box, styles, visible, enabled, checked"
            .into(),
        ..Default::default()
    }
}

fn unsupported(command: &str) -> DaemonError {
    DaemonError {
        code: "unsupported".into(),
        message: format!("webkit-helper engine: unsupported operation: {command}"),
        hint: "the engine supports open, read, eval, screenshot and cookies; no dialogs, downloads, print or input".into(),
        ..Default::default()
    }
}

fn unsupported_format(format: &str) -> DaemonError {
    DaemonError {
        code: "unsupported".into(),
        message: format!("webkit-helper screenshots are PNG only, not {format:?}"),
        hint: "pass format=png (the default) or omit the flag".into(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_kind_is_the_client_constant() {
        assert_eq!(WEBKIT_HELPER_ENGINE_KIND, "webkit-helper");
        assert_eq!(
            WEBKIT_HELPER_ENGINE_KIND,
            symbrowse_core::advertise::WEBKIT_HELPER_ENGINE
        );
        assert_eq!(WEBKIT_HELPER_BINARY, "symbrowse-webkit-helper");
    }

    #[test]
    fn a_single_expression_becomes_a_returning_body() {
        assert_eq!(evaluation_script("1 + 2"), "return (1 + 2);");
        assert_eq!(
            evaluation_script("({a: 1})"),
            "return (({a: 1}));",
            "an object literal keeps its parens"
        );
        assert_eq!(
            evaluation_script("document.title;\n"),
            "return (document.title);",
            "a trailing semicolon is dropped, not doubled"
        );
        assert_eq!(
            evaluation_script("const a = 1; return a"),
            "return eval(\"const a = 1; return a\");",
            "a statement sequence keeps working"
        );
        assert_eq!(evaluation_script("   "), "return undefined;");
    }

    #[test]
    fn capabilities_name_only_what_the_command_mapping_serves() {
        let capabilities = WebKitRuntime::planned_capabilities();
        assert_eq!(capabilities.kind, "webkit-helper");
        assert_eq!(capabilities.launch_mode, "child");
        for name in [
            "CookieEngine",
            "InspectionEngine",
            "NavigationStateProvider",
            "ScreenshotEngine",
        ] {
            assert!(
                capabilities.interfaces.iter().any(|entry| entry == name),
                "{name} missing"
            );
        }
        for name in ["InteractionEngine", "DialogController", "FileTransfer"] {
            assert!(
                capabilities.unsupported.iter().any(|entry| entry == name),
                "{name} must be declared unsupported"
            );
        }
    }

    #[test]
    fn every_other_command_is_typed_unsupported() {
        let error = unsupported("download");
        assert_eq!(error.code, "unsupported");
        assert!(error.message.contains("webkit-helper"));
        assert!(error.message.contains("download"));
        assert!(!error.hint.is_empty());
    }

    #[test]
    fn a_missing_helper_names_both_candidates() {
        let explicit = PathBuf::from("/nonexistent/symbrowse-webkit-helper");
        let error = resolve_helper(Some(&explicit)).expect_err("must fail");
        assert_eq!(error.code, codes::ENGINE_UNAVAILABLE);
        assert!(
            error
                .message
                .contains("/nonexistent/symbrowse-webkit-helper"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains(WEBKIT_HELPER_BINARY),
            "{}",
            error.message
        );
        assert!(error.hint.contains(HELPER_ENV), "{}", error.hint);
    }

    #[test]
    fn an_existing_override_wins() {
        let dir = std::env::temp_dir().join(format!("sbw-helper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(WEBKIT_HELPER_BINARY);
        std::fs::write(&path, b"not a real Mach-O").expect("write");
        assert_eq!(resolve_helper(Some(&path)).expect("resolves"), path);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn screenshot_paths_must_be_absolute_or_derived() {
        let mut args = Map::new();
        args.insert("path".to_owned(), json!("relative.png"));
        assert!(output_path(&args).is_err());
        args.insert("path".to_owned(), json!("/tmp/absolute.png"));
        assert_eq!(
            output_path(&args).expect("absolute"),
            PathBuf::from("/tmp/absolute.png")
        );
        args.remove("path");
        args.insert("dir".to_owned(), json!("/tmp/shots"));
        let generated = output_path(&args).expect("generated");
        assert_eq!(generated.parent(), Some(Path::new("/tmp/shots")));
        assert_eq!(generated.extension().and_then(|e| e.to_str()), Some("png"));
    }

    #[test]
    fn the_socket_lives_in_a_fresh_private_directory() {
        use std::os::unix::fs::PermissionsExt;

        let first = private_socket_dir().expect("a short temp directory");
        let second = private_socket_dir().expect("a second session");
        assert_ne!(first, second, "every session gets its own directory");
        for dir in [&first, &second] {
            let socket = dir.join(SOCKET_NAME);
            assert!(
                symbrowse_engine_safari::socket_path_fits(&socket),
                "{}",
                socket.display()
            );
            assert!(
                dir.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("sbw-")
            );
            let mode = std::fs::metadata(dir)
                .expect("created")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "{} must be private", dir.display());
        }
        std::fs::remove_dir(&first).expect("empty directory");
        std::fs::remove_dir(&second).expect("empty directory");
    }

    #[test]
    fn a_cookie_without_a_domain_takes_the_url_host() {
        let mut cookie = Map::new();
        cookie.insert("name".to_owned(), json!("session"));
        cookie.insert("value".to_owned(), json!("abc"));
        let mut args = Map::new();
        args.insert("url".to_owned(), json!("http://127.0.0.1:8080/landing"));
        let row = cookie_row(&cookie, &args);
        assert_eq!(row["domain"], "127.0.0.1");
        assert_eq!(row["name"], "session");
        assert!(row.get("expires_at").is_none());
    }

    #[test]
    fn the_host_of_a_url_ignores_credentials_and_port() {
        assert_eq!(
            host_of("https://user:pass@example.com:8443/x"),
            Some("example.com".to_owned())
        );
        assert_eq!(host_of("http://127.0.0.1:9/"), Some("127.0.0.1".to_owned()));
        assert_eq!(host_of("about:blank"), None);
    }
}
