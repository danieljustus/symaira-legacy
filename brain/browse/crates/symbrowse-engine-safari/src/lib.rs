#![deny(unsafe_code)]
#![cfg(target_os = "macos")]

//! macOS-only Safari adapters.
//!
//! The attach adapter and the BiDi adapter intentionally have different
//! lifetimes: attach never owns Safari, while BiDi owns both safaridriver and
//! its isolated automation session. Neither adapter is available on other
//! targets, so portable crates cannot accidentally acquire a macOS privilege
//! or process dependency.

mod attach;
mod bidi;
mod webkit_helper;

pub use attach::{
    AttachEngine, AttachError, DEFAULT_COMMAND_TIMEOUT, DEFAULT_NAVIGATION_TIMEOUT,
    ENGINE_KIND as ATTACH_ENGINE_KIND, NavigationPolicy, OsascriptRunner, SESSION_MARKER_PREFIX,
    SafariPrerequisite, ScriptRunner,
};
pub use bidi::{
    BidiEngine, BidiError, BidiTransport, BoxFuture, DRIVER_PATH, DriverOptions, DriverRef,
    ENGINE_KIND as BIDI_ENGINE_KIND, ProcessAdapter, ProcessHandle, SessionCapabilities,
    SystemProcessAdapter, TransportConnector, WebSocketConnector, parse_session_response,
    require_loopback, session_request,
};
pub use webkit_helper::{
    Cookie, DEFAULT_COMMAND_TIMEOUT as WEBKIT_HELPER_COMMAND_TIMEOUT,
    DEFAULT_STARTUP_TIMEOUT as WEBKIT_HELPER_STARTUP_TIMEOUT,
    ENGINE_KIND as WEBKIT_HELPER_ENGINE_KIND, HELPER_BINARY as WEBKIT_HELPER_BINARY, HelperOptions,
    HelperResponse, MAX_SOCKET_PATH_BYTES, Navigation, Screenshot, WebKitHelper, WebKitHelperError,
    encode_request, parse_response, socket_path_fits,
};
