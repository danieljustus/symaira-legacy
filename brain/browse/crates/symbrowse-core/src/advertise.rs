//! Which browser engines the product advertises on which operating system.
//!
//! An engine is advertised on a platform only after its own native gate has
//! passed there (RUST-013, `docs/rust-port/work-items.json`). Advertising is
//! about what is offered to users (`--engine` validation, capability
//! handshakes, docs); an explicitly requested engine that is not advertised
//! still fails with a typed error and never becomes another engine.

use crate::config::BrowserEngine;

/// Safari needs Remote Automation on the user's real Safari, so its native gate
/// is a maintainer step. Receipt: `port/harness/run.py --suite safari --native
/// macos` passed on macOS 27.2.1 arm64 with Safari 27.2 on 2026-11-15
/// (launch, BiDi session, evaluation, bounded cleanup; #777).
pub const SAFARI_NATIVE_GATE_PASSED: bool = true;

/// Operating systems whose native Firefox BiDi gate has passed
/// (`.github/workflows/browse-firefox-native.yml`: linux-amd64, darwin-arm64).
const FIREFOX_GATED_OS: [&str; 2] = ["macos", "linux"];

/// Names `--engine` accepts, in the order the error text and the help list
/// them (#1570). One source for every user-facing enumeration: the config
/// error, the CLI validation and the `--help` flag description of `daemon`,
/// `mcp`, `open`, `goto`, `read`, `snapshot` and `search`.
pub const ENGINE_CHOICES: &str = "chrome, static, safari-attach, safari-bidi, webkit-helper";

/// `--engine` value of the offscreen WebKit helper engine (#1570).
pub const WEBKIT_HELPER_ENGINE: &str = "webkit-helper";

/// The same list as the frozen Go recordings carry it (`config-contract.json`,
/// `cli_oracle.json`). Tests replaying those recordings substitute this for
/// [`ENGINE_CHOICES`] on the expectation side instead of editing them.
pub const RECORDED_ENGINE_CHOICES: &str = "chrome, static, safari-attach, safari-bidi";

/// Description of the `--engine` flag as this build renders it.
pub const ENGINE_FLAG_HELP: &str = "engine implementation: chrome (default), static (JS-free HTML reader), safari-attach (live Safari session via Apple Events), safari-bidi (isolated Safari via safaridriver --bidi), or webkit-helper (offscreen WKWebView helper child process; opt-in, macOS only)";

/// The same description as the frozen Go tree recorded it.
///
/// `testdata/port/cli/tree.json` is a byte-frozen Go recording, so webkit-helper
/// cannot be added to it. `symbrowse-cli` replaces this recorded text with
/// [`ENGINE_FLAG_HELP`] when it renders a recorded command's help, and the help
/// and CLI oracle tests apply the same substitution to the expectation — the
/// only drift they accept, mirroring the declared Rust-only flag additions.
pub const RECORDED_ENGINE_FLAG_HELP: &str = "engine implementation: chrome (default), static (JS-free HTML reader), safari-attach (live Safari session via Apple Events), or safari-bidi (isolated Safari via safaridriver --bidi)";

/// Description of the per-command `--engine` flag (Rust-only since #1556).
pub const COMMAND_ENGINE_FLAG_HELP: &str = "browser engine for the session daemon: chrome, firefox, safari-attach, safari-bidi or webkit-helper";

/// The recorded per-command description this build extends (#1570).
pub const RECORDED_COMMAND_ENGINE_FLAG_HELP: &str =
    "browser engine for the session daemon: chrome, firefox, safari-attach or safari-bidi";

/// Whether `engine` is advertised on `os` (a `std::env::consts::OS` value).
#[must_use]
pub fn is_advertised(engine: BrowserEngine, os: &str) -> bool {
    match engine {
        BrowserEngine::Chrome => true,
        BrowserEngine::Firefox => FIREFOX_GATED_OS.contains(&os),
        BrowserEngine::Safari => SAFARI_NATIVE_GATE_PASSED && os == "macos",
        // macOS-only and opt-in: the helper binary ships beside `symbrowse`
        // there, and the engine is never anyone's default (#1570).
        BrowserEngine::WebKitHelper => os == "macos",
    }
}

/// Engines advertised on `os`, in stable order.
#[must_use]
pub fn advertised_engines(os: &str) -> Vec<BrowserEngine> {
    [
        BrowserEngine::Chrome,
        BrowserEngine::Safari,
        BrowserEngine::Firefox,
        BrowserEngine::WebKitHelper,
    ]
    .into_iter()
    .filter(|engine| is_advertised(*engine, os))
    .collect()
}

/// Engine names (as accepted by `--engine`) that map to an engine kind.
#[must_use]
pub fn engine_kind(name: &str) -> Option<BrowserEngine> {
    match name {
        "chrome" => Some(BrowserEngine::Chrome),
        "safari" | "safari-attach" | "safari-bidi" => Some(BrowserEngine::Safari),
        "webkit-helper" => Some(BrowserEngine::WebKitHelper),
        "firefox" => Some(BrowserEngine::Firefox),
        _ => None,
    }
}

/// Typed refusal for an engine that is requested but not advertised on `os`.
#[must_use]
pub fn not_advertised_message(name: &str, os: &str) -> String {
    format!(
        "engine_not_advertised: engine {name:?} is not advertised on {os}: its native gate has not passed there"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firefox_is_advertised_only_on_macos_and_linux() {
        for (os, expected) in [
            ("macos", true),
            ("linux", true),
            ("windows", false),
            ("freebsd", false),
        ] {
            assert_eq!(is_advertised(BrowserEngine::Firefox, os), expected, "{os}");
        }
    }

    #[test]
    fn safari_is_advertised_only_on_macos() {
        for (os, expected) in [("macos", true), ("linux", false), ("windows", false)] {
            assert_eq!(is_advertised(BrowserEngine::Safari, os), expected, "{os}");
            assert_eq!(
                advertised_engines(os).contains(&BrowserEngine::Safari),
                expected
            );
        }
        for name in ["safari", "safari-attach", "safari-bidi"] {
            assert_eq!(engine_kind(name), Some(BrowserEngine::Safari));
        }
    }

    #[test]
    fn chrome_stays_advertised_everywhere() {
        for os in ["macos", "linux", "windows"] {
            assert!(advertised_engines(os).contains(&BrowserEngine::Chrome));
        }
    }

    #[test]
    fn advertised_lists_are_exact() {
        assert_eq!(
            advertised_engines("macos"),
            [
                BrowserEngine::Chrome,
                BrowserEngine::Safari,
                BrowserEngine::Firefox,
                BrowserEngine::WebKitHelper
            ]
        );
        assert_eq!(
            advertised_engines("linux"),
            [BrowserEngine::Chrome, BrowserEngine::Firefox]
        );
        assert_eq!(advertised_engines("windows"), [BrowserEngine::Chrome]);
    }

    #[test]
    fn webkit_helper_is_offered_on_macos_only_and_never_default() {
        assert_eq!(
            engine_kind("webkit-helper"),
            Some(BrowserEngine::WebKitHelper)
        );
        for os in ["linux", "windows", "freebsd"] {
            assert!(
                !is_advertised(BrowserEngine::WebKitHelper, os),
                "{os} has no helper binary"
            );
            assert!(
                !advertised_engines(os).contains(&BrowserEngine::WebKitHelper),
                "{os}"
            );
        }
        assert!(!advertised_engines("macos").is_empty());
        // Opt-in: the first advertised engine is still Chrome everywhere.
        for os in ["macos", "linux", "windows"] {
            assert_eq!(advertised_engines(os).first(), Some(&BrowserEngine::Chrome));
        }
    }

    #[test]
    fn the_engine_choices_are_the_closed_set_in_one_place() {
        assert_eq!(
            ENGINE_CHOICES,
            "chrome, static, safari-attach, safari-bidi, webkit-helper"
        );
        for name in ENGINE_CHOICES.split(", ") {
            assert!(
                engine_kind(name).is_some() || name == "static",
                "{name} is listed but not an engine name"
            );
        }
        assert!(!RECORDED_ENGINE_FLAG_HELP.contains("webkit-helper"));
        assert!(ENGINE_FLAG_HELP.contains("webkit-helper"));
        // The rendered description is the recorded one with the new engine as
        // the last alternative: every recorded engine description survives.
        for part in RECORDED_ENGINE_FLAG_HELP
            .trim_start_matches("engine implementation: ")
            .split(", ")
        {
            let part = part.trim_start_matches("or ");
            assert!(ENGINE_FLAG_HELP.contains(part), "{part} lost");
        }
        assert_eq!(
            ENGINE_FLAG_HELP.matches(" or ").count(),
            1,
            "one final 'or'"
        );
        assert!(ENGINE_FLAG_HELP.ends_with(
            "or webkit-helper (offscreen WKWebView helper child process; opt-in, macOS only)"
        ));
        assert!(COMMAND_ENGINE_FLAG_HELP.contains("webkit-helper"));
        assert!(!RECORDED_COMMAND_ENGINE_FLAG_HELP.contains("webkit-helper"));
    }
}
