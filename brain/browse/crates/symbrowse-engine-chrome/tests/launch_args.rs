//! ENG-002/#1559: the switches Chrome actually received, read back from the
//! host process table, plus the automation identity a real launch exposes.
//! Opt-in like the other real-Chrome tests (`SYMBROWSE_E2E=1`).
//!
//! `Browser.getBrowserCommandLine` is deliberately not the source: Chrome
//! answers it only when `--enable-automation` is set, and #1559 removed that
//! switch because it makes `navigator.webdriver` true. The command line is
//! therefore read from the launched browser process — the process that carries
//! this test's throwaway profile and has no `--type=` helper role.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use symbrowse_engine_chrome::{BrowserMode, ChromePage, ChromeSession};

fn chrome_executable() -> PathBuf {
    symbrowse_engine_chrome::discover_chrome_executable().expect("Chrome executable")
}

fn opted_in() -> bool {
    std::env::var_os("SYMBROWSE_E2E").as_deref() == Some(std::ffi::OsStr::new("1"))
}

async fn launch(disable_webrtc: bool) -> (ChromeSession, ChromePage, PathBuf) {
    let profile = std::env::temp_dir().join(format!(
        "symbrowse-eng002-{}-{disable_webrtc}",
        std::process::id()
    ));
    let session = ChromeSession::connect(
        BrowserMode::Launch {
            executable: chrome_executable(),
            user_data_dir: profile.clone(),
            headless: true,
            disable_webrtc,
        },
        Duration::from_secs(20),
    )
    .await
    .expect("launch Chrome");
    let page = session.new_page("about:blank").await.expect("blank page");
    (session, page, profile)
}

/// The argv of the browser process behind `profile` as one flat string. macOS
/// and Linux both print a quote-less command line; `-ww` disables truncation.
fn browser_process_command_line(profile: &Path) -> String {
    let marker = profile.to_string_lossy().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(output) = std::process::Command::new("ps")
            .args(["-axww", "-o", "command="])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(line) = text
                .lines()
                .find(|line| line.contains(&marker) && !line.contains("--type="))
            {
                return line.to_owned();
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    String::new()
}

#[tokio::test]
async fn chrome_receives_the_go_privacy_and_allowlist_switches() {
    if !opted_in() {
        return;
    }
    let (session, page, profile) = launch(true).await;
    let command_line = browser_process_command_line(&profile);
    assert!(
        !command_line.is_empty(),
        "browser process for {} not found in the process table",
        profile.display()
    );
    for switch in [
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-domain-reliability",
        "--disable-sync",
        "--disable-dev-shm-usage",
        "--disable-webrtc",
    ] {
        assert!(
            command_line.contains(switch),
            "{switch} missing from {command_line}"
        );
    }
    for feature in ["TranslateUI", "OptimizationHints", "MediaRouter"] {
        assert!(
            command_line.contains(feature),
            "{feature} missing from {command_line}"
        );
    }

    // #1559: no automation switch, and a UA that a windowed Chrome would report.
    assert!(
        !command_line.contains("--enable-automation"),
        "--enable-automation reaches the browser: {command_line}"
    );
    assert!(
        command_line.contains("--disable-blink-features=AutomationControlled"),
        "--disable-blink-features=AutomationControlled missing from {command_line}"
    );

    let identity = page
        .evaluate_expression("({webdriver: navigator.webdriver, agent: navigator.userAgent})")
        .await
        .expect("evaluate navigator identity");
    let value = &identity["value"];
    assert_eq!(value["webdriver"].as_bool(), Some(false), "{value}");
    let agent = value["agent"].as_str().expect("user agent string");
    assert!(!agent.contains("Headless"), "{agent}");
    assert!(
        !agent.contains(".0.0.0"),
        "reduced version in the UA: {agent}"
    );
    assert!(agent.contains("Chrome/"), "{agent}");

    // #1559: the client hints keep the browser's native values, so the UA
    // version and the high-entropy client hints agree (a `--user-agent` launch
    // switch would empty them instead). `navigator.userAgentData` only exists
    // on a trustworthy origin, so read it on the internal `chrome://version`
    // page of the same session.
    page.open("chrome://version")
        .await
        .expect("open chrome://version for client hints");
    let hints = page
        .evaluate_expression(
            "(async () => JSON.stringify(await navigator.userAgentData.getHighEntropyValues(\
             [\"fullVersionList\", \"uaFullVersion\", \"architecture\"])))()",
        )
        .await
        .expect("evaluate user agent client hints");
    let hints: serde_json::Value =
        serde_json::from_str(hints["value"].as_str().expect("client hint json"))
            .expect("parse hints");
    let ua_version = agent
        .split("Chrome/")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .expect("version token in the UA");
    let chrome_hint = hints["fullVersionList"]
        .as_array()
        .expect("fullVersionList")
        .iter()
        .find(|entry| entry["brand"] == "Google Chrome")
        .expect("Google Chrome brand in fullVersionList");
    assert_eq!(hints["uaFullVersion"], ua_version, "{hints}");
    assert_eq!(chrome_hint["version"], ua_version, "{hints}");
    assert!(
        !hints["architecture"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "architecture was emptied: {hints}"
    );

    drop(page);
    drop(session);
    let _ = std::fs::remove_dir_all(&profile);

    let (session, page, profile) = launch(false).await;
    let without_allowlist = browser_process_command_line(&profile);
    assert!(!without_allowlist.is_empty(), "second launch not found");
    assert!(
        !without_allowlist.contains("--disable-webrtc"),
        "{without_allowlist}"
    );
    drop(page);
    drop(session);
    let _ = std::fs::remove_dir_all(&profile);
}
