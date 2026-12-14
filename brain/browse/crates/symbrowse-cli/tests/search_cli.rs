//! `symbrowse search` (#1556) and per-command `--engine`.
//!
//! A recording fake daemon on the session socket shows exactly which frames the
//! CLI sends: one `search` frame carrying the query, the selected sources and
//! the limit, and for `--engine` one leading `daemon.status` so a session that
//! already runs another engine is refused instead of silently reused.

#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

struct FakeDaemon {
    stop: Arc<AtomicBool>,
    frames: Arc<Mutex<Vec<Value>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeDaemon {
    fn start(socket: &Path, responses: Value) -> Self {
        if let Some(parent) = socket.parent() {
            fs::create_dir_all(parent).expect("socket dir");
        }
        let _ = fs::remove_file(socket);
        let listener = UnixListener::bind(socket).expect("bind fake daemon");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(Mutex::new(Vec::new()));
        let stop_thread = stop.clone();
        let frames_thread = frames.clone();
        let handle = thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // macOS hands out accepted sockets with the listener's
                        // non-blocking flag; a late client frame must not read as EOF.
                        stream.set_nonblocking(false).expect("blocking stream");
                        let responses = responses.clone();
                        let frames = frames_thread.clone();
                        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            continue;
                        }
                        let frame: Value = serde_json::from_str(line.trim())
                            .unwrap_or_else(|_| json!({"_raw": line}));
                        let response = frame
                            .get("cmd")
                            .and_then(Value::as_str)
                            .and_then(|cmd| responses.get(cmd))
                            .or_else(|| responses.get("*"))
                            .cloned()
                            .unwrap_or_else(|| json!({"success": true}));
                        frames.lock().expect("frames").push(frame);
                        let mut stream = stream;
                        let _ = writeln!(stream, "{response}");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(3));
                    }
                    Err(_) => return,
                }
            }
        });
        Self {
            stop,
            frames,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> Vec<Value> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.frames.lock().expect("frames").clone()
    }
}

struct Fixture {
    root: PathBuf,
    session: String,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir();
        let base = if base.as_os_str().len() > 40 {
            PathBuf::from("/tmp")
        } else {
            base
        };
        let root = base.join(format!("sq-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("h")).expect("home");
        fs::create_dir_all(root.join("t")).expect("tmp");
        Self {
            root,
            session: "default".to_owned(),
        }
    }

    fn socket(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.root
                .join("h/Library/Caches/symbrowse/run")
                .join(format!("{}.sock", self.session))
        } else {
            self.root.join(format!("r/symbrowse/{}.sock", self.session))
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_symbrowse"))
            .args(args)
            .current_dir(&self.root)
            .env_clear()
            .env("HOME", self.root.join("h"))
            .env("TMPDIR", self.root.join("t"))
            .env("XDG_RUNTIME_DIR", self.root.join("r"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("SYMBROWSE_NO_AUTOSTART", "1")
            .env("LANG", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run symbrowse");
        (
            output.status.code().expect("exit code"),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn search_data() -> Value {
    json!({
        "query": "rust async",
        "engine": "chrome",
        "limit": 2,
        "sources": [
            {"source": "duckduckgo", "status": "ok", "count": 1, "url": "https://html.duckduckgo.com/html/?q=rust+async"},
            {"source": "mojeek", "status": "challenge", "count": 0, "url": "https://www.mojeek.com/search?q=rust+async", "challenge": "mojeek_captcha"},
            {"source": "wikipedia", "status": "ok", "count": 1, "url": "https://en.wikipedia.org/w/api.php?srsearch=rust+async"}
        ],
        "results": [
            {"title": "Async Programming in Rust", "url": "https://doc.rust-lang.org/book/ch16-00-concurrency.html", "snippet": "Asynchronous programming.", "source": "duckduckgo", "rank": 1, "engine": "chrome"},
            {"title": "Asynchronous I/O", "url": "https://en.wikipedia.org/wiki/Asynchronous_I/O", "snippet": "Asynchronous input/output.", "source": "wikipedia", "rank": 2, "engine": "chrome"}
        ]
    })
}

fn status(engine: &str) -> Value {
    json!({"success": true, "data": {"session": "default", "engine": engine}})
}

fn commands(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|frame| frame.get("cmd").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

#[test]
fn search_sends_one_frame_with_query_sources_and_limit() {
    let fixture = Fixture::new("frame");
    let daemon = FakeDaemon::start(
        &fixture.socket(),
        json!({"search": {"success": true, "data": search_data()}}),
    );
    let (code, stdout, stderr) = fixture.run(&[
        "search",
        "rust async",
        "--sources",
        "duckduckgo,mojeek",
        "--limit",
        "2",
        "--json",
    ]);
    let frames = daemon.finish();
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(commands(&frames), vec!["search"]);
    assert_eq!(
        frames[0]["args"],
        json!({"query": "rust async", "sources": ["duckduckgo", "mojeek"], "limit": 2})
    );
    assert_eq!(frames[0]["session"], "default");
    assert_eq!(frames[0]["retrieval_surface"], "cli");
    let envelope: Value = serde_json::from_str(&stdout).expect("json envelope");
    assert_eq!(envelope["success"], true);
    assert_eq!(envelope["data"], search_data());
}

#[test]
fn search_text_mode_lists_every_source_status_and_the_results() {
    let fixture = Fixture::new("text");
    let daemon = FakeDaemon::start(
        &fixture.socket(),
        json!({"search": {"success": true, "data": search_data()}}),
    );
    let (code, stdout, stderr) = fixture.run(&["search", "rust async"]);
    daemon.finish();
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("search \"rust async\" (engine chrome, limit 2)"));
    assert!(stdout.contains("sources:"));
    assert!(stdout.contains("duckduckgo  ok"), "{stdout}");
    assert!(stdout.contains("challenge (mojeek_captcha)"), "{stdout}");
    assert!(stdout.contains(" 1. Async Programming in Rust"), "{stdout}");
    assert!(stdout.contains("[duckduckgo]"), "{stdout}");
}

#[test]
fn search_with_engine_probes_the_session_before_searching() {
    let fixture = Fixture::new("engine-same");
    let daemon = FakeDaemon::start(
        &fixture.socket(),
        json!({
            "daemon.status": status("chrome"),
            "search": {"success": true, "data": search_data()},
        }),
    );
    let (code, _stdout, stderr) =
        fixture.run(&["search", "rust async", "--engine", "chrome", "--json"]);
    let frames = daemon.finish();
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(commands(&frames), vec!["daemon.status", "search"]);
}

#[test]
fn search_with_another_running_engine_is_a_typed_conflict() {
    let fixture = Fixture::new("engine-mismatch");
    let daemon = FakeDaemon::start(
        &fixture.socket(),
        json!({
            "daemon.status": status("safari-attach"),
            "search": {"success": true, "data": search_data()},
        }),
    );
    let (code, stdout, stderr) =
        fixture.run(&["search", "rust async", "--engine", "chrome", "--json"]);
    let frames = daemon.finish();
    assert_eq!(code, 6, "stderr={stderr}");
    // The session daemon is never replaced behind the person's back.
    assert_eq!(commands(&frames), vec!["daemon.status"]);
    let envelope: Value = serde_json::from_str(&stdout).expect("json envelope");
    assert_eq!(envelope["error"]["code"], "conflict");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("served by the safari-attach engine"),
        "{envelope}"
    );
    assert!(
        envelope["error"]["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("symbrowse daemon stop --session default")
    );
}

#[test]
fn an_unknown_engine_name_is_a_config_error_before_any_frame() {
    let fixture = Fixture::new("engine-bad");
    let daemon = FakeDaemon::start(&fixture.socket(), json!({"*": {"success": true}}));
    let (code, _stdout, stderr) = fixture.run(&["search", "rust async", "--engine", "wat"]);
    let frames = daemon.finish();
    assert_eq!(code, 9, "stderr={stderr}");
    assert!(stderr.contains("invalid engine \"wat\""), "{stderr}");
    assert!(frames.is_empty(), "{frames:?}");
}

#[test]
fn a_daemon_error_is_reported_with_its_code() {
    let fixture = Fixture::new("error");
    let daemon = FakeDaemon::start(
        &fixture.socket(),
        json!({"*": {"success": false, "error": {"code": "operation_timeout", "message": "search timed out", "retryable": true}}}),
    );
    let (code, stdout, stderr) = fixture.run(&["search", "rust async", "--json"]);
    daemon.finish();
    assert_eq!(code, 1, "stderr={stderr}");
    let envelope: Value = serde_json::from_str(&stdout).expect("json envelope");
    assert_eq!(envelope["error"]["code"], "operation_timeout");
}

#[test]
fn search_rejects_missing_query_empty_query_and_non_positive_limit() {
    let fixture = Fixture::new("validation");
    let (code, _stdout, stderr) = fixture.run(&["search"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("accepts 1 arg(s), received 0"), "{stderr}");
    let (code, _stdout, stderr) = fixture.run(&["search", "  "]);
    assert_eq!(code, 2);
    assert!(stderr.contains("search requires a query"), "{stderr}");
    let (code, _stdout, stderr) = fixture.run(&["search", "rust", "--limit", "0"]);
    assert_eq!(code, 2);
    assert!(
        stderr.contains("--limit must be a positive integer"),
        "{stderr}"
    );
}

#[test]
fn search_help_and_root_listing_expose_the_command() {
    let fixture = Fixture::new("help");
    let (code, stdout, _stderr) = fixture.run(&["search", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.starts_with(
        "Search keyless search engines through the session engine and merge the results."
    ));
    assert!(stdout.contains("Usage:\n  symbrowse search <query> [flags]"));
    for flag in [
        "      --engine string   ",
        "      --limit int       ",
        "      --session string  ",
        "      --sources string  ",
    ] {
        assert!(stdout.contains(flag), "missing {flag} in\n{stdout}");
    }
    let (code, root, _stderr) = fixture.run(&["--help"]);
    assert_eq!(code, 0);
    assert!(
        root.contains("  search         Search keyless engines through the session engine"),
        "{root}"
    );
}

#[test]
fn every_documented_engine_flag_is_accepted_per_command() {
    for (command, args) in [
        (
            "read",
            vec!["read", "https://example.com", "--engine", "chrome"],
        ),
        (
            "open",
            vec!["open", "https://example.com", "--engine", "chrome"],
        ),
        (
            "goto",
            vec!["goto", "https://example.com", "--engine", "chrome"],
        ),
        ("snapshot", vec!["snapshot", "--engine", "chrome"]),
    ] {
        let fixture = Fixture::new(&format!("flag-{command}"));
        let daemon = FakeDaemon::start(
            &fixture.socket(),
            json!({
                "daemon.status": status("chrome"),
                "*": {"success": true, "data": {}},
            }),
        );
        let mut argv = args.clone();
        argv.push("--json");
        let (code, _stdout, stderr) = fixture.run(&argv);
        let frames = daemon.finish();
        assert_eq!(code, 0, "{command}: stderr={stderr}");
        assert_eq!(
            commands(&frames),
            vec!["daemon.status".to_owned(), command.to_owned()],
            "{command}"
        );
        // The flag the command accepts is also the flag its help documents and
        // its completion offers (the frozen Go rows cannot, see `cli_oracle`).
        let (code, help, _stderr) = fixture.run(&[args[0], "--help"]);
        assert_eq!(code, 0, "{command} --help");
        assert!(
            help.contains("      --engine string"),
            "{command} --help must document --engine:\n{help}"
        );
        let (code, completion, _stderr) = fixture.run(&["__complete", args[0], "--"]);
        assert_eq!(code, 0, "{command} __complete");
        assert!(
            completion.contains("--engine\t"),
            "{command} completion must offer --engine:\n{completion}"
        );
    }
}

/// #1558: a source left alone by the anti-bot layer is visible as `cool_down`
/// with the family that triggered it and the seconds left, in the JSON document
/// and in the text output.
#[test]
fn a_cooling_source_is_reported_with_its_retry_delay() {
    let fixture = Fixture::new("cool-down");
    let mut data = search_data();
    data["sources"] = json!([
        {
            "source": "duckduckgo",
            "status": "cool_down",
            "count": 0,
            "url": "https://html.duckduckgo.com/html/?q=rust+async",
            "challenge": "duckduckgo_anomaly",
            "retry_after_seconds": 540,
            "note": "left alone after a duckduckgo_anomaly challenge (1x in a row); the next source answers instead"
        },
        {
            "source": "wikipedia",
            "status": "ok",
            "count": 2,
            "url": "https://en.wikipedia.org/w/api.php?srsearch=rust+async"
        }
    ]);
    let daemon = FakeDaemon::start(
        &fixture.socket(),
        json!({ "search": { "success": true, "data": data.clone() } }),
    );
    let (code, stdout, stderr) = fixture.run(&["search", "rust async", "--json"]);
    daemon.finish();
    assert_eq!(code, 0, "stderr={stderr}");
    let envelope: Value = serde_json::from_str(&stdout).expect("json envelope");
    assert_eq!(envelope["data"], data);

    let daemon = FakeDaemon::start(
        &fixture.socket(),
        json!({ "search": { "success": true, "data": data } }),
    );
    let (code, stdout, stderr) = fixture.run(&["search", "rust async"]);
    daemon.finish();
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("duckduckgo  cool_down"), "{stdout}");
    assert!(
        stdout.contains("cooling down after duckduckgo_anomaly (retry in 540s)"),
        "{stdout}"
    );
    assert!(stdout.contains("wikipedia   ok"), "{stdout}");
}
