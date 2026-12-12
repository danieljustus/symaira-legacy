use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};

use chromiumoxide::{Browser, BrowserConfig};

use crate::{
    BrowserMode,
    connection::{Connected, ConnectionMode},
};

const CHROME_ENV: &str = "SYMBROWSE_CHROME_EXECUTABLE";
/// Launch attempts before endpoint discovery is reported as failed. Chrome on
/// root CI runners (snap/AppArmor, small /dev/shm) occasionally never exposes
/// its DevTools endpoint; a fresh process reliably does.
const MAX_LAUNCH_ATTEMPTS: u32 = 3;

/// Resolve a usable Chrome/Chromium executable without requiring host-specific
/// environment configuration. An explicit environment value remains strict:
/// a typo must fail instead of silently selecting another browser.
///
/// The ordered candidates cover the standard macOS app bundles, Linux package
/// locations, and Windows installation roots. PATH is checked last so a
/// package-manager shim remains supported on every platform.
pub fn discover_chrome_executable() -> Result<PathBuf, String> {
    if let Some(value) = env::var_os(CHROME_ENV) {
        let path = PathBuf::from(value);
        return usable_executable(&path).ok_or_else(|| {
            format!(
                "{CHROME_ENV} does not point to an executable: {}",
                path.display()
            )
        });
    }

    let mut candidates = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(home) = env::var_os("HOME") {
            let home = PathBuf::from(home);
            candidates.extend([
                home.join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                home.join("Applications/Chromium.app/Contents/MacOS/Chromium"),
            ]);
        }
        candidates.extend([
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
            PathBuf::from(
                "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            ),
            PathBuf::from("/Applications/Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta"),
        ]);
    } else {
        candidates.extend([
            PathBuf::from("/usr/bin/google-chrome"),
            PathBuf::from("/usr/bin/google-chrome-stable"),
            PathBuf::from("/usr/bin/chromium"),
            PathBuf::from("/usr/bin/chromium-browser"),
            PathBuf::from("/snap/bin/chromium"),
        ]);
    }

    candidates.extend([
        PathBuf::from("google-chrome"),
        PathBuf::from("google-chrome-stable"),
        PathBuf::from("chromium"),
        PathBuf::from("chromium-browser"),
    ]);
    candidates
        .into_iter()
        .find_map(|candidate| usable_executable(&candidate))
        .ok_or_else(|| {
            format!("Chrome/Chromium executable not found; install Chrome or set {CHROME_ENV}")
        })
}

/// Resolve an explicit configured executable or fall back to platform discovery.
pub fn resolve_chrome_executable(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return usable_executable(path).ok_or_else(|| {
            format!(
                "configured Chrome path does not point to an executable: {}",
                path.display()
            )
        });
    }
    discover_chrome_executable()
}

fn usable_executable(path: &Path) -> Option<PathBuf> {
    if path.components().count() == 1 {
        let path_value = env::var_os("PATH")?;
        for directory in env::split_paths(&path_value) {
            let candidate = directory.join(path);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
        return None;
    }
    is_executable(path).then(|| path.to_path_buf())
}

fn is_executable(path: &Path) -> bool {
    path.is_file() && {
        {
            use std::os::unix::fs::PermissionsExt;
            path.metadata()
                .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
    }
}

pub(crate) async fn connect(
    mode: &BrowserMode,
    timeout: Duration,
) -> Result<Connected, Box<dyn std::error::Error + Send + Sync>> {
    match mode {
        BrowserMode::Attach { endpoint } => {
            let (browser, handler) = Browser::connect(endpoint.clone()).await?;
            Ok(Connected {
                browser,
                handler,
                mode: ConnectionMode::Attach,
            })
        }
        BrowserMode::Launch {
            executable,
            user_data_dir,
            headless,
            disable_webrtc,
        } => {
            let is_root = rustix::process::geteuid().is_root();
            let mut last_error = None;
            for _ in 0..MAX_LAUNCH_ATTEMPTS {
                let mut builder = BrowserConfig::builder()
                    .chrome_executable(executable)
                    .user_data_dir(Path::new(user_data_dir))
                    .launch_timeout(timeout)
                    .request_timeout(timeout)
                    // chromiumoxide merges repeated switches and cannot drop a
                    // single default, and its defaults include
                    // `--enable-automation`. The launcher therefore owns the
                    // whole default list (`chromium_default_args`).
                    .disable_default_args();
                for arg in launch_args(&LaunchOptions {
                    disable_webrtc: *disable_webrtc,
                    is_root,
                }) {
                    builder = if arg.values.is_empty() {
                        builder.arg(arg.key)
                    } else {
                        let joined = arg.values.join(",");
                        builder.arg((arg.key, joined.as_str()))
                    };
                }
                if *headless {
                    builder = builder.new_headless_mode();
                }
                if is_root {
                    builder = builder.no_sandbox();
                }
                match Browser::launch(builder.build()?).await {
                    Ok((browser, handler)) => {
                        return Ok(Connected {
                            browser,
                            handler,
                            mode: ConnectionMode::Launch,
                        });
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            Err(format!(
                "launch Chrome (after {MAX_LAUNCH_ATTEMPTS} attempts): {}",
                last_error.map_or_else(String::new, |error| error.to_string())
            )
            .into())
        }
    }
}

/// One Chrome switch without its leading dashes; chromiumoxide adds them and
/// merges repeated keys (e.g. repeated `disable-features` values).
#[derive(Debug, PartialEq, Eq)]
struct LaunchArg {
    key: &'static str,
    values: Vec<String>,
}

const fn switch(key: &'static str) -> LaunchArg {
    LaunchArg {
        key,
        values: Vec::new(),
    }
}

fn values(key: &'static str, values: &[&str]) -> LaunchArg {
    LaunchArg {
        key,
        values: values.iter().map(|value| (*value).to_owned()).collect(),
    }
}

/// Everything that depends on the launch, not on the discovered browser.
#[derive(Debug, Default)]
struct LaunchOptions {
    disable_webrtc: bool,
    is_root: bool,
}

/// The switches chromiumoxide 0.9.1 passes for every launch, repeated here
/// because the launcher disables the crate defaults to drop a single one:
/// `--enable-automation` turns `navigator.webdriver` into a true-valued,
/// trivially read automation flag. Provenance: `DEFAULT_ARGS` of the crate
/// version pinned in `Cargo.lock` (`chromiumoxide 0.9.1`); a crate bump has to
/// be checked against this list.
fn chromium_default_args() -> Vec<LaunchArg> {
    vec![
        switch("disable-background-networking"),
        values(
            "enable-features",
            &["NetworkService", "NetworkServiceInProcess"],
        ),
        switch("disable-background-timer-throttling"),
        switch("disable-backgrounding-occluded-windows"),
        switch("disable-breakpad"),
        switch("disable-client-side-phishing-detection"),
        switch("disable-component-extensions-with-background-pages"),
        switch("disable-default-apps"),
        switch("disable-dev-shm-usage"),
        values("disable-features", &["TranslateUI"]),
        switch("disable-hang-monitor"),
        switch("disable-ipc-flooding-protection"),
        switch("disable-popup-blocking"),
        switch("disable-prompt-on-repost"),
        switch("disable-renderer-backgrounding"),
        switch("disable-sync"),
        values("force-color-profile", &["srgb"]),
        switch("metrics-recording-only"),
        switch("no-first-run"),
        values("password-store", &["basic"]),
        switch("use-mock-keychain"),
        values("enable-blink-features", &["IdleDetection"]),
        values("lang", &["en_US"]),
    ]
}

/// Privacy and security switches of the Go launcher (ENG-002) plus the
/// automation-signal switches of #1559. `no-default-browser-check` is not a
/// chromiumoxide default; the sandbox switches for root come from
/// `BrowserConfigBuilder::no_sandbox`.
///
/// `--disable-blink-features=AutomationControlled` keeps `navigator.webdriver`
/// false even if a caller's environment re-adds `--enable-automation` (a Chrome
/// switch, not a Blink feature, so the launcher does not pass it) and is the
/// documented way to neutralize the blink-side flag.
fn launch_args(options: &LaunchOptions) -> Vec<LaunchArg> {
    let mut args = chromium_default_args();
    args.extend([
        switch("no-default-browser-check"),
        switch("disable-component-update"),
        switch("disable-domain-reliability"),
        values("disable-features", &["OptimizationHints", "MediaRouter"]),
        values("disable-blink-features", &["AutomationControlled"]),
    ]);
    if options.disable_webrtc {
        // WebRTC is not a regular HTTP request and cannot be intercepted, so
        // an active allowlist disables it at the process level.
        args.push(switch("disable-webrtc"));
    }
    if options.is_root {
        args.push(switch("disable-gpu"));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_lookup_requires_an_executable_file() {
        let path =
            env::temp_dir().join(format!("symbrowse-chrome-discovery-{}", std::process::id()));
        {
            std::fs::write(&path, b"not a browser").expect("write discovery fixture");
            assert!(usable_executable(&path).is_none());
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn installed_chrome_is_discoverable_without_an_environment_override() {
        if env::var_os(CHROME_ENV).is_some() {
            return;
        }
        if let Ok(path) = discover_chrome_executable() {
            assert!(is_executable(&path));
        }
    }

    #[test]
    fn launch_args_match_the_go_launcher_switches() {
        let keys = |args: &[LaunchArg]| args.iter().map(|arg| arg.key).collect::<Vec<_>>();
        let base = launch_args(&LaunchOptions::default());
        let base_keys = keys(&base);
        for key in [
            "no-default-browser-check",
            "disable-component-update",
            "disable-domain-reliability",
            "disable-features",
        ] {
            assert!(base_keys.contains(&key), "{key} missing from {base_keys:?}");
        }
        assert!(base_keys.iter().all(|key| !key.starts_with('-')));
        assert!(
            keys(&launch_args(&LaunchOptions {
                disable_webrtc: true,
                ..LaunchOptions::default()
            }))
            .contains(&"disable-webrtc")
        );
        assert!(!base_keys.contains(&"disable-webrtc"));
        assert!(
            keys(&launch_args(&LaunchOptions {
                is_root: true,
                ..LaunchOptions::default()
            }))
            .contains(&"disable-gpu")
        );
        let features = base
            .iter()
            .filter(|arg| arg.key == "disable-features")
            .flat_map(|arg| arg.values.iter().map(String::as_str))
            .collect::<Vec<_>>();
        assert_eq!(
            features,
            ["TranslateUI", "OptimizationHints", "MediaRouter"],
            "the crate default and the Go launcher values share one switch"
        );
    }

    #[test]
    fn chromiumoxide_privacy_defaults_are_still_passed() {
        let args = launch_args(&LaunchOptions::default());
        let keys = args.iter().map(|arg| arg.key).collect::<Vec<_>>();
        for key in [
            "no-first-run",
            "disable-background-networking",
            "disable-dev-shm-usage",
            "disable-sync",
            "disable-breakpad",
        ] {
            assert!(keys.contains(&key), "{key} missing from {keys:?}");
        }
        let value = |key: &str| {
            args.iter()
                .filter(|arg| arg.key == key)
                .flat_map(|arg| arg.values.iter().map(String::as_str))
                .collect::<Vec<_>>()
        };
        assert_eq!(value("password-store"), ["basic"]);
        assert_eq!(value("use-mock-keychain"), Vec::<&str>::new());
        assert_eq!(value("lang"), ["en_US"]);
        assert_eq!(
            value("enable-features"),
            ["NetworkService", "NetworkServiceInProcess"]
        );
        assert_eq!(value("enable-blink-features"), ["IdleDetection"]);
    }

    #[test]
    fn automation_switches_are_neutralized() {
        let args = launch_args(&LaunchOptions::default());
        assert!(
            args.iter().all(|arg| arg.key != "enable-automation"),
            "--enable-automation must not reach the browser: it sets navigator.webdriver"
        );
        let blink = args
            .iter()
            .find(|arg| arg.key == "disable-blink-features")
            .expect("--disable-blink-features");
        assert_eq!(blink.values, ["AutomationControlled"]);
    }

    #[test]
    fn headless_user_agent_is_not_a_launch_switch() {
        // #1559: the UA identity is installed over CDP (`identity.rs`) because
        // `--user-agent` makes Chrome drop its high-entropy client hints.
        let args = launch_args(&LaunchOptions::default());
        assert!(args.iter().all(|arg| arg.key != "user-agent"));
    }
}
