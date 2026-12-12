//! Native contract test for the offscreen WebKit helper prototype.
//!
//! It starts the real `symbrowse-webkit-helper` binary, drives it over its
//! socket and checks that a page can navigate, evaluate, keep cookies and be
//! photographed. The test is skipped unless `SYMBROWSE_WEBKIT_HELPER` names the
//! built helper, because the Swift package is built outside the Rust workspace:
//!
//! ```sh
//! SYMBROWSE_WEBKIT_HELPER=brain/browse/webkit-helper/.build/release/symbrowse-webkit-helper \
//!     /Users/daniel/.local/bin/dev-external cargo test -p symbrowse-engine-safari \
//!     --test webkit_helper -- --nocapture
//! ```
#![cfg(target_os = "macos")]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};

use symbrowse_engine_safari::{Cookie, HelperOptions, Navigation, WebKitHelper, WebKitHelperError};

const PAGE: &str = r#"<!doctype html>
<html><head><title>webkit helper probe</title></head>
<body><h1 id="headline">offscreen</h1>
<script>
document.cookie = "probe=1; path=/";
window.__probe = {headline: document.getElementById("headline").textContent, n: 6 * 7};
fetch("/collect", {method: "POST", body: JSON.stringify({
  webdriver: navigator.webdriver,
  user_agent: navigator.userAgent,
  cookie: document.cookie,
})});
</script>
</body></html>"#;

/// Minimal HTTP fixture: serves the probe page and records one POST body.
fn serve_fixture() -> (String, u16, Arc<Mutex<Option<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
    let port = listener.local_addr().expect("fixture addr").port();
    let collected = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&collected);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(clone) => clone,
                Err(_) => return,
            });
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            eprintln!("fixture: {}", request_line.trim_end());
            let mut content_length = 0usize;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 {
                let _ = reader.read_exact(&mut body);
            }
            if request_line.starts_with("POST ") {
                if let Ok(text) = String::from_utf8(body) {
                    *sink.lock().expect("sink") = Some(text);
                }
                let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
            } else {
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
                    PAGE.len(),
                    PAGE
                );
                let _ = stream.write_all(response.as_bytes());
            }
        }
    });
    (format!("http://127.0.0.1:{port}/page"), port, collected)
}

fn websocket_free_socket_path() -> PathBuf {
    // `sun_path` is 104 bytes on Darwin; `/tmp` plus the pid stays far below it
    // even when the harness TMPDIR is deep.
    PathBuf::from(format!(
        "/tmp/symbrowse-webkit-helper-{}.sock",
        std::process::id()
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn drives_the_real_offscreen_webkit_helper() {
    let Ok(helper) = std::env::var("SYMBROWSE_WEBKIT_HELPER") else {
        eprintln!("skipped: set SYMBROWSE_WEBKIT_HELPER=<path to symbrowse-webkit-helper> to run");
        return;
    };
    let helper = PathBuf::from(helper);
    assert!(helper.is_file(), "{} is not a file", helper.display());

    let (page_url, port, collected) = serve_fixture();
    println!("fixture: {page_url}");
    {
        // Sanity: prove the fixture answers a plain HTTP client before blaming
        // the helper for a stalled navigation.
        let mut sanity =
            std::net::TcpStream::connect(("127.0.0.1", port)).expect("fixture reachable");
        sanity
            .write_all(b"GET /page HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n")
            .expect("write sanity request");
        let mut response = String::new();
        sanity
            .read_to_string(&mut response)
            .expect("read sanity response");
        println!("fixture sanity: {} bytes", response.len());
        assert!(
            response.starts_with("HTTP/1.1 200"),
            "fixture did not answer: {response:.80}"
        );
    }
    let mut client = WebKitHelper::spawn(HelperOptions::new(&helper, websocket_free_socket_path()))
        .await
        .expect("helper starts");

    let info = client.info().await.expect("info");
    let user_agent = info["user_agent"].as_str().expect("user agent").to_owned();
    let default_user_agent = info["default_user_agent"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    println!("info: {info}");
    assert!(
        user_agent.starts_with("Mozilla/5.0 (Macintosh;"),
        "unexpected UA: {user_agent}"
    );
    assert!(
        user_agent.contains("Version/"),
        "UA has no Safari version token: {user_agent}"
    );
    assert!(
        user_agent.contains("Safari/605.1.15"),
        "UA has no Safari product token: {user_agent}"
    );
    assert_ne!(
        user_agent, default_user_agent,
        "the measured default UA must differ"
    );
    assert_eq!(info["activation_policy"], "prohibited");
    assert_eq!(info["data_store"], "non-persistent");
    assert_eq!(info["window"]["ordered_front"], false);

    let navigation: Navigation = match client
        .navigate(&page_url, std::time::Duration::from_secs(20))
        .await
    {
        Ok(navigation) => navigation,
        Err(error) => {
            eprintln!(
                "navigate failed: {error}\nhelper stderr: {}",
                client.stderr_text().await
            );
            panic!("navigate failed: {error}");
        }
    };
    println!("navigation: {navigation:?}");
    assert_eq!(navigation.status, Some(200));
    assert_eq!(navigation.url, page_url);
    assert_eq!(navigation.title, "webkit helper probe");

    let facts = client
        .evaluate(
            "return {webdriver: navigator.webdriver, ua: navigator.userAgent, \
             cookie: document.cookie, headline: window.__probe.headline, n: window.__probe.n};",
        )
        .await
        .expect("evaluate");
    println!("evaluate: {facts}");
    assert_eq!(
        facts["webdriver"],
        serde_json::json!(false),
        "navigator.webdriver must be false"
    );
    assert_eq!(facts["ua"], serde_json::json!(user_agent));
    assert_eq!(facts["headline"], "offscreen");
    assert_eq!(facts["n"], 42);
    assert!(
        facts["cookie"]
            .as_str()
            .unwrap_or_default()
            .contains("probe=1")
    );

    let thrown = client
        .evaluate("throw new Error('nope');")
        .await
        .expect_err("a thrown script must fail");
    assert!(matches!(thrown, WebKitHelperError::Helper { ref code, .. } if code == "script_error"));
    println!("script error surfaced as: {thrown}");

    // A second navigation, to a non-HTTP document, proves the view is not left
    // in a one-shot state by the first load.
    let ping: Navigation = client
        .navigate(
            "data:text/html,<title>ping</title><h1>ping</h1>",
            std::time::Duration::from_secs(20),
        )
        .await
        .expect("data url navigation");
    println!("data navigation: {ping:?}");
    assert_eq!(ping.title, "ping");
    assert_eq!(ping.status, Some(0));

    let visible = client.cookies().await.expect("cookies");
    println!("cookies after page script: {visible:?}");
    assert!(
        visible
            .iter()
            .any(|cookie| cookie.name == "probe" && cookie.value == "1"),
        "the page-set cookie must be in the store: {visible:?}"
    );

    let stored = client
        .set_cookies(&[Cookie {
            name: "server_set".to_owned(),
            value: "yes".to_owned(),
            domain: Some("127.0.0.1".to_owned()),
            path: Some("/".to_owned()),
            secure: false,
            http_only: true,
            expires_at: None,
        }])
        .await
        .expect("set cookies");
    assert_eq!(stored, 1);
    let after_set = client.cookies().await.expect("cookies again");
    let server_set = after_set
        .iter()
        .find(|cookie| cookie.name == "server_set")
        .expect("cookie set over the socket");
    assert!(
        server_set.http_only,
        "the store must keep the HttpOnly flag"
    );
    println!("cookie set over the socket: {server_set:?}");

    // The page's own fetch proves the script ran in a live document, not only
    // that evaluate can reach a parsed tree.
    let posted = collected
        .lock()
        .expect("sink")
        .clone()
        .expect("page posted its payload");
    println!("page POST: {posted}");
    assert!(
        posted.contains("\"webdriver\":false"),
        "page saw a webdriver flag: {posted}"
    );

    let png = std::env::temp_dir().join(format!("webkit-helper-{}.png", std::process::id()));
    let shot = client.screenshot(&png).await.expect("screenshot");
    println!("screenshot: {shot:?}");
    let bytes = std::fs::read(&png).expect("png written");
    assert!(
        bytes.len() > 1024,
        "screenshot is suspiciously small: {} bytes",
        bytes.len()
    );
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
    assert_eq!(shot.width, 1440);
    assert_eq!(shot.height, 900);
    let _ = std::fs::remove_file(&png);

    let socket = PathBuf::from(format!(
        "/tmp/symbrowse-webkit-helper-{}.sock",
        std::process::id()
    ));
    client.shutdown().await.expect("shutdown");
    assert!(
        !socket.exists(),
        "the helper must remove its socket on shutdown"
    );
}
