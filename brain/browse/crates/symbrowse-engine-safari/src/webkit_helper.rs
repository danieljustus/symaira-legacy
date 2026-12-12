//! Prototype client for the offscreen WebKit helper (`issue #1561`).
//!
//! The helper is a small signed-native Swift program that hosts one
//! `WKWebView` offscreen and speaks line-delimited JSON over a UNIX socket. It
//! is *not* an engine registration: this module proves the daemon side of the
//! spike — spawn, connect, navigate, evaluate, cookies, screenshot, shutdown —
//! without teaching the engine registry a new kind.
//!
//! Deliberate properties:
//!
//! - one helper process per client, one socket per process, no TCP listener;
//! - the helper exits when the client disconnects or sends `shutdown`, so a
//!   crashed daemon cannot leave an invisible browser behind;
//! - every request carries a deadline and a response id, so a late reply after
//!   a timeout is detected instead of being attributed to the next command.

use std::{
    fmt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf, split},
    net::UnixStream,
    process::{Child, ChildStderr, Command},
    time::{Instant, sleep, timeout},
};

/// Engine kind a future daemon registration would use.
pub const ENGINE_KIND: &str = "webkit-helper";
/// Executable product name of the Swift helper.
pub const HELPER_BINARY: &str = "symbrowse-webkit-helper";
/// How long the helper may take to create its socket.
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Per-command deadline when the caller does not name one.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// `sun_path` on Darwin is 104 bytes; a longer socket path cannot be bound.
pub const MAX_SOCKET_PATH_BYTES: usize = 103;

/// Typed failures of the helper lifecycle and protocol.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum WebKitHelperError {
    /// The helper binary could not be started or never created its socket.
    Spawn { path: PathBuf, message: String },
    /// The socket exists but could not be connected or written to.
    Socket { path: PathBuf, message: String },
    /// The helper answered within the protocol but refused the command.
    Helper { code: String, message: String },
    /// The helper answered with something that is not this protocol.
    Protocol { message: String },
    /// No answer before the deadline; the helper may still be working.
    Timeout {
        operation: String,
        timeout: Duration,
    },
    /// The connection ended (the helper exited or was killed).
    Closed,
    /// The URL is not something the helper may load.
    InvalidUrl { url: String },
}

impl fmt::Display for WebKitHelperError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { path, message } => {
                write!(
                    f,
                    "webkit-helper {} could not be started: {message}",
                    path.display()
                )
            }
            Self::Socket { path, message } => {
                write!(
                    f,
                    "webkit-helper socket {} failed: {message}",
                    path.display()
                )
            }
            Self::Helper { code, message } => {
                write!(f, "webkit-helper refused the command ({code}): {message}")
            }
            Self::Protocol { message } => write!(f, "webkit-helper protocol error: {message}"),
            Self::Timeout { operation, timeout } => {
                write!(f, "webkit-helper {operation} timed out after {timeout:?}")
            }
            Self::Closed => f.write_str("webkit-helper connection closed"),
            Self::InvalidUrl { url } => write!(f, "webkit-helper refuses the URL {url:?}"),
        }
    }
}

impl std::error::Error for WebKitHelperError {}

/// One response line: the request id (when the helper echoed it) and the
/// command's `result` object.
#[derive(Clone, Debug, PartialEq)]
pub struct HelperResponse {
    pub id: Option<u64>,
    pub result: Value,
}

/// Spawn options for one helper process.
#[derive(Clone, Debug)]
pub struct HelperOptions {
    pub helper: PathBuf,
    pub socket: PathBuf,
    pub startup_timeout: Duration,
    pub command_timeout: Duration,
    pub user_agent: Option<String>,
    pub width: u32,
    pub height: u32,
}

impl HelperOptions {
    /// Options for a helper at `helper` that will listen on `socket`.
    #[must_use]
    pub fn new(helper: impl Into<PathBuf>, socket: impl Into<PathBuf>) -> Self {
        Self {
            helper: helper.into(),
            socket: socket.into(),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            user_agent: None,
            width: 1440,
            height: 900,
        }
    }

    /// Hardening hook: pin the user agent instead of deriving it from the
    /// installed Safari.
    #[must_use]
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    /// Viewport of the offscreen web view.
    #[must_use]
    pub fn with_viewport(mut self, width: u32, height: u32) -> Self {
        self.width = width;
        self.height = height;
        self
    }
}

/// A navigation outcome as the helper reports it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Navigation {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub ready_state: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    /// HTTP status of the main-frame response; absent for `about:`/`data:`.
    #[serde(default)]
    pub status: Option<u16>,
}

/// One cookie as the helper's `WKHTTPCookieStore` reports it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<f64>,
}

/// A written PNG and its pixel size.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Screenshot {
    pub path: String,
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
}

/// Builds the request line for one command.
///
/// Framing is one JSON object per line, so a newline inside a value would split
/// one request into two; `serde_json` escapes it, and the test pins that.
pub fn encode_request(id: u64, command: &str, fields: &Map<String, Value>) -> String {
    let mut object = fields.clone();
    object.insert("id".to_owned(), json!(id));
    object.insert("cmd".to_owned(), json!(command));
    let mut line = Value::Object(object).to_string();
    line.push('\n');
    line
}

/// Parses one response line into its id and `result`.
///
/// `ok: false` becomes [`WebKitHelperError::Helper`] so a caller can match on
/// the helper's own code instead of parsing strings.
pub fn parse_response(line: &str) -> Result<HelperResponse, WebKitHelperError> {
    let value: Value = serde_json::from_str(line).map_err(|error| WebKitHelperError::Protocol {
        message: format!("response is not JSON: {error}"),
    })?;
    let object = value
        .as_object()
        .ok_or_else(|| WebKitHelperError::Protocol {
            message: "response is not a JSON object".to_owned(),
        })?;
    let id = object.get("id").and_then(Value::as_u64);
    match object.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(HelperResponse {
            id,
            result: object.get("result").cloned().unwrap_or(Value::Null),
        }),
        Some(false) => {
            let error = object.get("error").and_then(Value::as_object);
            let code = error
                .and_then(|error| error.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            let message = error
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("the helper gave no message")
                .to_owned();
            Err(WebKitHelperError::Helper { code, message })
        }
        None => Err(WebKitHelperError::Protocol {
            message: "response has no boolean `ok`".to_owned(),
        }),
    }
}

/// True when `path` fits into a Darwin `sockaddr_un.sun_path`.
#[must_use]
pub fn socket_path_fits(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_SOCKET_PATH_BYTES
}

/// One helper process and its socket connection.
pub struct WebKitHelper {
    child: Child,
    reader: BufReader<ReadHalf<UnixStream>>,
    writer: WriteHalf<UnixStream>,
    stderr: BufReader<ChildStderr>,
    socket: PathBuf,
    next_id: u64,
    command_timeout: Duration,
}

impl WebKitHelper {
    /// Starts the helper and connects to its socket.
    ///
    /// The stale socket file of a previous run is removed first: the helper
    /// refuses to share a socket with another instance.
    pub async fn spawn(options: HelperOptions) -> Result<Self, WebKitHelperError> {
        if !socket_path_fits(&options.socket) {
            return Err(WebKitHelperError::Spawn {
                path: options.socket.clone(),
                message: format!(
                    "socket path is longer than {MAX_SOCKET_PATH_BYTES} bytes; use a shorter TMPDIR"
                ),
            });
        }
        let _ = std::fs::remove_file(&options.socket);

        let mut command = Command::new(&options.helper);
        command
            .arg("--socket")
            .arg(&options.socket)
            .arg("--width")
            .arg(options.width.to_string())
            .arg("--height")
            .arg(options.height.to_string())
            .arg("--timeout-ms")
            .arg(options.command_timeout.as_millis().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(user_agent) = &options.user_agent {
            command.arg("--user-agent").arg(user_agent);
        }
        let mut child = command.spawn().map_err(|error| WebKitHelperError::Spawn {
            path: options.helper.clone(),
            message: error.to_string(),
        })?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| WebKitHelperError::Spawn {
                path: options.helper.clone(),
                message: "helper has no stderr pipe".to_owned(),
            })?;
        let mut stderr = BufReader::new(stderr);

        let deadline = Instant::now() + options.startup_timeout;
        loop {
            if options.socket.exists() {
                match UnixStream::connect(&options.socket).await {
                    Ok(stream) => {
                        let (reader, writer) = split(stream);
                        return Ok(Self {
                            child,
                            reader: BufReader::new(reader),
                            writer,
                            stderr,
                            socket: options.socket,
                            next_id: 0,
                            command_timeout: options.command_timeout,
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {}
                    Err(error) => {
                        return Err(WebKitHelperError::Socket {
                            path: options.socket.clone(),
                            message: error.to_string(),
                        });
                    }
                }
            }
            if let Some(status) = child.try_wait().ok().flatten() {
                let message = format!(
                    "helper exited with {status}: {}",
                    drain_stderr(&mut stderr).await
                );
                return Err(WebKitHelperError::Spawn {
                    path: options.helper.clone(),
                    message,
                });
            }
            if Instant::now() >= deadline {
                let message = format!(
                    "no socket after {:?}: {}",
                    options.startup_timeout,
                    drain_stderr(&mut stderr).await
                );
                return Err(WebKitHelperError::Spawn {
                    path: options.helper.clone(),
                    message,
                });
            }
            sleep(Duration::from_millis(25)).await;
        }
    }

    /// Process id of the helper, for memory measurements.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Whatever the helper wrote to stderr so far.
    ///
    /// The helper logs one `ready` line and one line per command; the read is
    /// bounded per line, because the helper only closes its stderr when it exits.
    pub async fn stderr_text(&mut self) -> String {
        let mut lines = Vec::new();
        for _ in 0..64 {
            let mut line = String::new();
            match timeout(Duration::from_millis(50), self.stderr.read_line(&mut line)).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(_)) => lines.push(line.trim_end().to_owned()),
                Ok(Err(_)) => break,
            }
        }
        lines.join("\n")
    }

    /// Sends one command and waits for its answer.
    ///
    /// A response whose id does not match the request is a protocol error, not
    /// the answer to this command.
    pub async fn request(
        &mut self,
        command: &str,
        fields: Map<String, Value>,
        deadline: Duration,
    ) -> Result<Value, WebKitHelperError> {
        self.next_id += 1;
        let id = self.next_id;
        let line = encode_request(id, command, &fields);
        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|error| WebKitHelperError::Socket {
                path: self.socket.clone(),
                message: format!("write failed: {error}"),
            })?;
        self.writer
            .flush()
            .await
            .map_err(|error| WebKitHelperError::Socket {
                path: self.socket.clone(),
                message: format!("flush failed: {error}"),
            })?;

        let mut response_line = String::new();
        let read = timeout(deadline, self.reader.read_line(&mut response_line)).await;
        let bytes = match read {
            Err(_) => {
                return Err(WebKitHelperError::Timeout {
                    operation: command.to_owned(),
                    timeout: deadline,
                });
            }
            Ok(Err(error)) => {
                return Err(WebKitHelperError::Socket {
                    path: self.socket.clone(),
                    message: format!("read failed: {error}"),
                });
            }
            Ok(Ok(bytes)) => bytes,
        };
        if bytes == 0 {
            return Err(WebKitHelperError::Closed);
        }
        let response = parse_response(response_line.trim_end())?;
        if let Some(answered) = response.id
            && answered != id
        {
            return Err(WebKitHelperError::Protocol {
                message: format!("answered id {answered} for request id {id}"),
            });
        }
        Ok(response.result)
    }

    /// Helper identity: Safari version, measured WebKit user agent, window facts.
    pub async fn info(&mut self) -> Result<Value, WebKitHelperError> {
        self.request("info", Map::new(), self.command_timeout).await
    }

    /// Loads `url` and waits for the main frame to finish.
    pub async fn navigate(
        &mut self,
        url: &str,
        deadline: Duration,
    ) -> Result<Navigation, WebKitHelperError> {
        let parsed = url::Url::parse(url).map_err(|_| WebKitHelperError::InvalidUrl {
            url: url.to_owned(),
        })?;
        if !matches!(parsed.scheme(), "http" | "https" | "about" | "data") {
            return Err(WebKitHelperError::InvalidUrl {
                url: url.to_owned(),
            });
        }
        let mut fields = Map::new();
        fields.insert("url".to_owned(), json!(parsed.as_str()));
        fields.insert("timeout_ms".to_owned(), json!(deadline.as_millis() as u64));
        let value = self.request("navigate", fields, deadline).await?;
        serde_json::from_value(value).map_err(|error| WebKitHelperError::Protocol {
            message: format!("navigate result is not a navigation: {error}"),
        })
    }

    /// Runs `script` as an async function body in the page and returns its
    /// JSON value.
    pub async fn evaluate(&mut self, script: &str) -> Result<Value, WebKitHelperError> {
        let mut fields = Map::new();
        fields.insert("script".to_owned(), json!(script));
        let value = self
            .request("evaluate", fields, self.command_timeout)
            .await?;
        Ok(value.get("value").cloned().unwrap_or(Value::Null))
    }

    /// All cookies in the helper's own (non-persistent) store.
    pub async fn cookies(&mut self) -> Result<Vec<Cookie>, WebKitHelperError> {
        let value = self
            .request("cookies.get", Map::new(), self.command_timeout)
            .await?;
        let rows = value.get("cookies").cloned().unwrap_or_else(|| json!([]));
        serde_json::from_value(rows).map_err(|error| WebKitHelperError::Protocol {
            message: format!("cookies are not a cookie list: {error}"),
        })
    }

    /// Stores cookies in the helper's store; returns how many were accepted.
    pub async fn set_cookies(&mut self, cookies: &[Cookie]) -> Result<usize, WebKitHelperError> {
        let mut fields = Map::new();
        fields.insert("cookies".to_owned(), json!(cookies));
        let value = self
            .request("cookies.set", fields, self.command_timeout)
            .await?;
        value
            .get("stored")
            .and_then(Value::as_u64)
            .map(|count| count as usize)
            .ok_or_else(|| WebKitHelperError::Protocol {
                message: "cookies.set result has no stored count".to_owned(),
            })
    }

    /// Captures the viewport to `path` (PNG, written by the helper).
    pub async fn screenshot(&mut self, path: &Path) -> Result<Screenshot, WebKitHelperError> {
        let mut fields = Map::new();
        fields.insert("path".to_owned(), json!(path.to_string_lossy()));
        let value = self
            .request("screenshot", fields, self.command_timeout)
            .await?;
        serde_json::from_value(value).map_err(|error| WebKitHelperError::Protocol {
            message: format!("screenshot result is not a screenshot: {error}"),
        })
    }

    /// Installs a document-start user script for the next navigation.
    ///
    /// The spike uses this only to prove the capability: the measured WebKit
    /// host needs no injection for `navigator.webdriver` or the user agent.
    pub async fn inject_document_start(&mut self, source: &str) -> Result<(), WebKitHelperError> {
        let mut fields = Map::new();
        fields.insert("user_script".to_owned(), json!(source));
        self.request("inject_document_start", fields, self.command_timeout)
            .await?;
        Ok(())
    }

    /// Asks the helper to exit and reaps it.
    pub async fn shutdown(mut self) -> Result<(), WebKitHelperError> {
        let _ = self
            .request("shutdown", Map::new(), self.command_timeout)
            .await;
        let _ = self.child.wait().await;
        let _ = std::fs::remove_file(&self.socket);
        Ok(())
    }
}

impl Drop for WebKitHelper {
    fn drop(&mut self) {
        // A dropped client must not leave an invisible browser running: the
        // helper also exits on disconnect, and `kill_on_drop` is the backstop
        // for a helper that is stuck before it notices.
        let _ = self.child.start_kill();
        let _ = std::fs::remove_file(&self.socket);
    }
}

async fn drain_stderr(stderr: &mut BufReader<ChildStderr>) -> String {
    let mut text = String::new();
    let _ = timeout(Duration::from_millis(500), stderr.read_to_string(&mut text)).await;
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_line_carries_id_and_command() {
        let mut fields = Map::new();
        fields.insert("url".to_owned(), json!("http://127.0.0.1:1/x"));
        fields.insert("timeout_ms".to_owned(), json!(1500));
        let line = encode_request(7, "navigate", &fields);
        assert!(line.ends_with('\n'), "framing needs exactly one newline");
        assert_eq!(line.matches('\n').count(), 1);
        let parsed: Value = serde_json::from_str(line.trim_end()).expect("valid json");
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["cmd"], "navigate");
        assert_eq!(parsed["url"], "http://127.0.0.1:1/x");
        assert_eq!(parsed["timeout_ms"], 1500);
    }

    #[test]
    fn a_script_with_newlines_stays_on_one_frame() {
        let mut fields = Map::new();
        fields.insert("script".to_owned(), json!("return 1;\nreturn 2;\n"));
        let line = encode_request(1, "evaluate", &fields);
        assert_eq!(
            line.matches('\n').count(),
            1,
            "a value must not split the frame"
        );
        let parsed: Value = serde_json::from_str(line.trim_end()).expect("valid json");
        assert_eq!(parsed["script"], "return 1;\nreturn 2;\n");
    }

    #[test]
    fn success_response_yields_the_result_object() {
        let response = parse_response(r#"{"id":3,"ok":true,"result":{"value":42}}"#).expect("ok");
        assert_eq!(response.id, Some(3));
        assert_eq!(response.result["value"], 42);
    }

    #[test]
    fn success_without_result_is_null() {
        let response = parse_response(r#"{"ok":true}"#).expect("ok");
        assert_eq!(response.id, None);
        assert_eq!(response.result, Value::Null);
    }

    #[test]
    fn helper_error_keeps_the_code() {
        let error = parse_response(
            r#"{"id":1,"ok":false,"error":{"code":"navigation_timeout","message":"too slow"}}"#,
        )
        .expect_err("must fail");
        assert_eq!(
            error,
            WebKitHelperError::Helper {
                code: "navigation_timeout".to_owned(),
                message: "too slow".to_owned(),
            }
        );
        assert!(error.to_string().contains("navigation_timeout"));
    }

    #[test]
    fn helper_error_without_fields_is_still_typed() {
        let error = parse_response(r#"{"ok":false}"#).expect_err("must fail");
        assert_eq!(
            error,
            WebKitHelperError::Helper {
                code: "unknown".to_owned(),
                message: "the helper gave no message".to_owned(),
            }
        );
    }

    #[test]
    fn non_json_and_non_object_are_protocol_errors() {
        assert!(matches!(
            parse_response("not json"),
            Err(WebKitHelperError::Protocol { .. })
        ));
        assert!(matches!(
            parse_response("[1,2,3]"),
            Err(WebKitHelperError::Protocol { .. })
        ));
    }

    #[test]
    fn response_without_ok_flag_is_a_protocol_error() {
        assert!(matches!(
            parse_response(r#"{"id":1,"result":{}}"#),
            Err(WebKitHelperError::Protocol { .. })
        ));
    }

    #[test]
    fn cookie_serialization_omits_absent_optionals() {
        let cookie = Cookie {
            name: "spike".to_owned(),
            value: "1".to_owned(),
            domain: Some("127.0.0.1".to_owned()),
            path: Some("/".to_owned()),
            secure: false,
            http_only: true,
            expires_at: None,
        };
        let value = serde_json::to_value(&cookie).expect("serializes");
        assert_eq!(value["name"], "spike");
        assert_eq!(value["domain"], "127.0.0.1");
        assert!(
            value.get("expires_at").is_none(),
            "absent optional must be omitted"
        );
        let round_trip: Cookie = serde_json::from_value(value).expect("round trips");
        assert_eq!(round_trip, cookie);
    }

    #[test]
    fn cookie_deserialization_tolerates_a_missing_secure_flag() {
        let cookie: Cookie =
            serde_json::from_str(r#"{"name":"a","value":"b"}"#).expect("minimal cookie");
        assert_eq!(cookie.name, "a");
        assert!(!cookie.secure);
        assert!(!cookie.http_only);
    }

    #[test]
    fn navigation_result_parses_the_helper_payload() {
        let navigation: Navigation = serde_json::from_str(
            r#"{"url":"http://127.0.0.1:9/x","title":"probe","ready_state":"complete","visibility":"hidden","status":200}"#,
        )
        .expect("navigation");
        assert_eq!(navigation.title, "probe");
        assert_eq!(navigation.status, Some(200));
        assert_eq!(navigation.visibility.as_deref(), Some("hidden"));
    }

    #[test]
    fn navigation_result_tolerates_a_missing_status() {
        let navigation: Navigation =
            serde_json::from_str(r#"{"url":"about:blank","title":""}"#).expect("navigation");
        assert_eq!(navigation.status, None);
    }

    #[test]
    fn long_socket_paths_are_rejected_before_spawning() {
        let long = PathBuf::from(format!("/tmp/{}", "s".repeat(120)));
        assert!(!socket_path_fits(&long));
        assert!(socket_path_fits(Path::new(
            "/tmp/symbrowse-webkit-helper.sock"
        )));
    }

    #[test]
    fn timeout_display_names_the_operation() {
        let error = WebKitHelperError::Timeout {
            operation: "navigate".to_owned(),
            timeout: Duration::from_secs(3),
        };
        assert!(error.to_string().contains("navigate"));
        assert!(error.to_string().contains("3s"));
    }
}
