//! Replays the frozen Go CLI observations (`fixtures/cli/cli_oracle.json`,
//! recorded by `fixtures/cli/record_oracle.py` from the Go binary) against the
//! Rust `symbrowse` binary: same argv/stdin/env/files, a recording fake daemon
//! on the session socket, compared on sent frames, stdout, stderr, exit code
//! and written files. No Go is needed at test time.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::Value;

const ORACLE: &str = include_str!("fixtures/cli/cli_oracle.json");

fn is_ts(bytes: &[u8]) -> Option<usize> {
    // dddd-dd-ddTdd:dd:dd(.d+)?(Z|[+-]dd:dd)
    let pattern = b"dddd-dd-ddTdd:dd:dd";
    if bytes.len() < pattern.len() {
        return None;
    }
    for (index, expected) in pattern.iter().enumerate() {
        let ok = if *expected == b'd' {
            bytes[index].is_ascii_digit()
        } else {
            bytes[index] == *expected
        };
        if !ok {
            return None;
        }
    }
    let mut end = pattern.len();
    if bytes.get(end) == Some(&b'.') {
        let digits = bytes[end + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits > 0 {
            end += 1 + digits;
        }
    }
    match bytes.get(end) {
        Some(b'Z') => Some(end + 1),
        Some(b'+' | b'-') => {
            let tail = &bytes[end + 1..];
            (tail.len() >= 5
                && tail[0].is_ascii_digit()
                && tail[1].is_ascii_digit()
                && tail[2] == b':'
                && tail[3].is_ascii_digit()
                && tail[4].is_ascii_digit())
            .then_some(end + 6)
        }
        _ => None,
    }
}

fn is_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

/// Mirrors `mask_text` of `record_oracle.py`.
fn mask(text: &str, kinds: &[String]) -> String {
    let has = |kind: &str| kinds.iter().any(|k| k == kind);
    let mut out = text.to_owned();
    if has("time") {
        let bytes = out.as_bytes().to_vec();
        let mut result = String::new();
        let mut index = 0;
        while index < bytes.len() {
            if let Some(len) = is_ts(&bytes[index..]) {
                result.push_str("<TIMESTAMP>");
                index += len;
            } else {
                let width = out[index..].chars().next().map_or(1, char::len_utf8);
                result.push_str(&out[index..index + width]);
                index += width;
            }
        }
        out = result;
    }
    if has("hex16") {
        let bytes = out.as_bytes().to_vec();
        let mut result = String::new();
        let mut index = 0;
        while index < bytes.len() {
            if is_hex(bytes[index]) {
                let run = bytes[index..].iter().take_while(|b| is_hex(**b)).count();
                if run == 16 {
                    result.push_str("<HEX16>");
                } else {
                    result.push_str(&out[index..index + run]);
                }
                index += run;
            } else {
                let width = out[index..].chars().next().map_or(1, char::len_utf8);
                result.push_str(&out[index..index + width]);
                index += width;
            }
        }
        out = result;
    }
    if has("duration") {
        // JSON/text carry `duration_ms`; yaml.v3 names the same field `durationms`.
        for needle in ["duration_ms", "durationms"] {
            let mut result = String::new();
            let mut rest = out.as_str();
            while let Some(position) = rest.find(needle) {
                let (head, tail) = rest.split_at(position + needle.len());
                result.push_str(head);
                let after_quote = tail.strip_prefix('"').unwrap_or(tail);
                if let Some(after_colon) = after_quote.strip_prefix(':') {
                    let value = after_colon.strip_prefix(' ').unwrap_or(after_colon);
                    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
                    if digits > 0 {
                        result.push_str(&tail[..tail.len() - value.len()]);
                        result.push('0');
                        rest = &value[digits..];
                        continue;
                    }
                }
                rest = tail;
            }
            result.push_str(rest);
            out = result;
        }
        let mut result = String::new();
        let mut rest = out.as_str();
        while let Some(position) = rest.find("tokens_est: ") {
            let (head, tail) = rest.split_at(position + "tokens_est: ".len());
            result.push_str(head);
            let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 {
                result.push('0');
            }
            rest = &tail[digits..];
        }
        result.push_str(rest);
        out = result;
    }
    out
}

struct FakeDaemon {
    stop: Arc<AtomicBool>,
    frames: Arc<Mutex<Vec<Value>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeDaemon {
    fn start(path: &Path, responses: Value) -> Self {
        fs::create_dir_all(path.parent().expect("socket dir")).expect("socket dir");
        let listener = UnixListener::bind(path).expect("bind fake daemon socket");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(Mutex::new(Vec::new()));
        let (stop_flag, frame_log) = (stop.clone(), frames.clone());
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() {
                            continue;
                        }
                        let frame: Value = serde_json::from_str(&line)
                            .unwrap_or_else(|_| serde_json::json!({"_raw": line}));
                        let response = frame
                            .get("cmd")
                            .and_then(Value::as_str)
                            .and_then(|cmd| responses.get(cmd))
                            .or_else(|| responses.get("*"))
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!({"success": true}));
                        frame_log.lock().expect("frames").push(frame);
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

fn session_of(argv: &[String]) -> String {
    argv.iter()
        .position(|a| a == "--session")
        .and_then(|i| argv.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "default".to_owned())
}

fn socket_path(home: &Path, session: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/symbrowse/run")
            .join(format!("{session}.sock"))
    } else {
        home.join("run/symbrowse").join(format!("{session}.sock"))
    }
}

fn short_root() -> tempfile::TempDir {
    let base = std::env::temp_dir();
    let builder = |dir: &Path| tempfile::Builder::new().prefix("c").tempdir_in(dir);
    if base.as_os_str().len() > 40 {
        builder(Path::new("/tmp")).expect("short temp root")
    } else {
        builder(&base).expect("temp root")
    }
}

struct Outcome {
    exit: i64,
    stdout: String,
    stderr: String,
    frames: Vec<Value>,
    files_after: BTreeMap<String, String>,
}

fn run_scenario(scenario: &Value) -> Outcome {
    let root = short_root();
    let rootp = root.path().canonicalize().expect("root");
    let home = rootp.join("h");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    if let Some(files) = scenario.get("files").and_then(Value::as_object) {
        let exec: Vec<&str> = scenario
            .get("exec_files")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        for (rel, content) in files {
            let relative = rel.strip_prefix("home/").unwrap_or(rel);
            let target = home.join(relative);
            fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
            fs::write(&target, content.as_str().expect("file content")).expect("write");
            if exec.contains(&rel.as_str()) {
                fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod");
            }
        }
    }
    let argv: Vec<String> = scenario["argv"]
        .as_array()
        .expect("argv")
        .iter()
        .map(|v| v.as_str().expect("arg").to_owned())
        .collect();
    let mut command = Command::new(env!("CARGO_BIN_EXE_symbrowse"));
    command
        .args(&argv)
        .current_dir(&cwd)
        .env_clear()
        .env("HOME", &home)
        .env(
            "PATH",
            scenario
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("/usr/bin:/bin"),
        )
        .env("TMPDIR", home.join("tmp"))
        .env("LANG", "C")
        .env("SYMBROWSE_NO_AUTOSTART", "1")
        // The recordings have no external risk decider. symbrowse looks for
        // symbrain beside its own executable, and a shared cargo target
        // directory puts one there; pin the guard off (a scenario env still
        // overrides it).
        .env("SYMBROWSE_SYMGUARD", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !cfg!(target_os = "macos") {
        command.env("XDG_RUNTIME_DIR", home.join("run"));
    }
    fs::create_dir_all(home.join("tmp")).expect("tmp");
    if let Some(env) = scenario.get("env").and_then(Value::as_object) {
        for (key, value) in env {
            command.env(
                key,
                value
                    .as_str()
                    .expect("env")
                    .replace("$HOME", &home.to_string_lossy()),
            );
        }
    }
    let daemon = (scenario["daemon"] == "up").then(|| {
        FakeDaemon::start(
            &socket_path(&home, &session_of(&argv)),
            scenario["responses"].clone(),
        )
    });
    let mut child = command.spawn().expect("spawn symbrowse");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let input = scenario.get("stdin").and_then(Value::as_str).unwrap_or("");
        let _ = stdin.write_all(input.as_bytes());
    }
    let output = child.wait_with_output().expect("wait");
    let frames = daemon.map(FakeDaemon::finish).unwrap_or_default();
    let kinds: Vec<String> = scenario
        .get("mask")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let norm = |bytes: &[u8]| -> String {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let text = text
            .replace(&rootp.to_string_lossy().into_owned(), "$ROOT")
            .replace(&root.path().to_string_lossy().into_owned(), "$ROOT");
        mask(&text, &kinds)
    };
    let mut files_after = BTreeMap::new();
    for rel in scenario
        .get("files_after")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if let Ok(bytes) = fs::read(cwd.join(rel)) {
            files_after.insert(rel.to_owned(), norm(&bytes));
        }
    }
    let frames_text = norm(&serde_json::to_vec(&frames).expect("frames"));
    Outcome {
        exit: i64::from(output.status.code().unwrap_or(-1)),
        stdout: norm(&output.stdout),
        stderr: norm(&output.stderr),
        frames: serde_json::from_str::<Vec<Value>>(&frames_text).expect("frames json"),
        files_after,
    }
}

/// Go marshals integral float64 values as `2`, serde_json as `2.0`; compare
/// numbers by value.
fn canonical_numbers(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| value.clone(), Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(canonical_numbers).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), canonical_numbers(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `compat-sidecar` is retired on purpose (browser-transport-contract.md): the
/// Go help and completion listings mention it, the Rust ones must not.
fn strip_retired(text: &str) -> String {
    text.split_inclusive('\n')
        .filter(|line| !line.trim_start().starts_with("compat-sidecar"))
        .collect()
}

/// The oracle was recorded on macOS, so untagged scenarios that report the
/// daemon socket carry the macOS default. Elsewhere the CLI uses
/// `$XDG_RUNTIME_DIR/symbrowse`, which `run_scenario` points at `$ROOT/h/run`
/// (see `socket_path`).
fn localize_socket_dir(text: &str) -> String {
    if cfg!(target_os = "macos") {
        return text.to_owned();
    }
    text.replace(
        "$ROOT/h/Library/Caches/symbrowse/run/",
        "$ROOT/h/run/symbrowse/",
    )
}

/// `symbrowse mcp --list-profiles` renders the registered surface, so it is
/// longer than the Go recording, which advertised `0 tools` for state, network,
/// debug and flows (#1552). The recorded bytes stay frozen: this collapses the
/// profile block on both sides (raw text and JSON-escaped batch output) so the
/// rest of the stdout still compares exactly. `mcp --list-profiles` content is
/// pinned separately in the CLI unit tests against the registry.
fn normalize_profile_list(text: &str) -> String {
    const TOKEN: &str = "<PROFILE_LIST>";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("core     ") {
        out.push_str(&rest[..start]);
        let block = &rest[start..];
        let Some(flows) = block.find("flows     ") else {
            break;
        };
        let tail = &block[flows..];
        let Some((at, width)) = line_end(tail) else {
            break;
        };
        // The block ends with the `flows` header line plus its `tools:`
        // continuation line, exactly like every other profile.
        let mut stop = at + width;
        if tail[stop..].starts_with("           tools: ")
            && let Some((relative, width)) = line_end(&tail[stop..])
        {
            stop += relative + width;
        }
        out.push_str(TOKEN);
        rest = &tail[stop..];
    }
    out.push_str(rest);
    out
}

/// Offset and width of the first line break in `text`, accepting both the raw
/// newline and its JSON-escaped form used inside batch output.
fn line_end(text: &str) -> Option<(usize, usize)> {
    let real = text.find('\n').map(|at| (at, 1));
    let escaped = text.find("\\n").map(|at| (at, 2));
    match (real, escaped) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}

/// The recordings predate the `webkit-helper` engine (#1570), so every text
/// they hold that names the closed engine list is extended by the declared
/// substitution before it is compared. The same substitution is what
/// `symbrowse-cli` renders into help and what the config error now prints; the
/// recording stays byte-frozen.
fn with_engine_choices(text: &str) -> String {
    text.replace(
        symbrowse_core::advertise::RECORDED_ENGINE_CHOICES,
        symbrowse_core::advertise::ENGINE_CHOICES,
    )
    .replace(
        symbrowse_core::advertise::RECORDED_ENGINE_FLAG_HELP,
        symbrowse_core::advertise::ENGINE_FLAG_HELP,
    )
    .replace(
        symbrowse_core::advertise::RECORDED_COMMAND_ENGINE_FLAG_HELP,
        symbrowse_core::advertise::COMMAND_ENGINE_FLAG_HELP,
    )
}

/// `--engine` is a Rust-only flag on `open`, `goto`, `read` and `snapshot`
/// (#1556), so the recorded help and completion rows cannot mention it. Drop
/// flag and completion lines on both sides; the flag's presence in help and in
/// completion is pinned in `search_cli.rs`.
fn strip_rust_only_flags(text: &str) -> String {
    const HELP: &str = "      --engine string";
    const COMPLETION: &str = "--engine\t";
    let mut out = text.to_owned();
    for line_break in ["\n", "\\n"] {
        for needle in [HELP, COMPLETION] {
            let needle = format!("{line_break}{needle}");
            while let Some(at) = out.find(&needle) {
                let start = at + line_break.len();
                let end = line_end(&out[start..])
                    .map_or(out.len(), |(relative, width)| start + relative + width);
                out.replace_range(start..end, "");
            }
        }
    }
    out
}

/// `state check` is a Rust-only subcommand (#1548) and `search` a Rust-only
/// root command (#1556), so the Go recording cannot list them. Drop their
/// listing lines from both sides, keeping every other byte of the recorded
/// help; the commands' own help and output are pinned in `state_check.rs` and
/// `search_cli.rs`. `search` is shorter than the widest name of its group, so
/// removing the line leaves the recorded column layout untouched.
fn strip_rust_only_commands(text: &str) -> String {
    const NESTED: &str = "  check       ";
    const ROOT: &str = "  search         ";
    const COMPLETION: &str = "search\t";
    let mut out = text.to_owned();
    for (line_break, tab) in [("\n", "\t"), ("\\n", "\\t")] {
        for needle in [NESTED, ROOT, COMPLETION] {
            let needle = format!("{line_break}{}", needle.replace('\t', tab));
            while let Some(at) = out.find(&needle) {
                let start = at + line_break.len();
                let end = line_end(&out[start..])
                    .map_or(out.len(), |(relative, width)| start + relative + width);
                out.replace_range(start..end, "");
            }
        }
    }
    out
}

/// Untagged scenarios whose recorded outcome depends on a macOS-only facility.
/// `state-key-init-env` expects the Keychain lookup through `security` to
/// fail; other platforms have no Keychain step and report the environment key.
/// `home-empty-open` expects Go's darwin socket directory error: only macOS
/// derives the daemon socket from `$HOME`; elsewhere `$XDG_RUNTIME_DIR` or the
/// user cache directory is used (`spec::socket_base_dir` covers both branches).
const UNTAGGED_DARWIN_ONLY: &[&str] = &["state-key-init-env", "home-empty-open"];

/// A frozen Go row that records the inspection decode bug of #1547, with the
/// documented corrected observation.
struct TextInspectionDeviation {
    id: &'static str,
    exit: i64,
    stdout: &'static str,
    stderr: &'static str,
}

/// Frozen rows whose text mode read `data["value"]` although the daemon answers
/// an inspection under the kind's own key (`{"url": …}`, `{"count": 3}`,
/// `{"visible": true}`) or as a bare scalar, so the recorded stderr is
/// `decode inspection value: unexpected end of JSON input`. The oracle binary
/// that recorded the corpus cannot be re-run and the bytes stay frozen; the
/// Rust CLI prints the answered value (`get`/`is` text mode, #1547) and the
/// rows below pin that corrected observation instead. `args-get-text-dd`
/// pins `--` argument acceptance and answered the recorder's generic
/// `{"ok": true}` payload, which now prints as a Go value like any other.
const TEXT_INSPECTION_DEVIATIONS: &[TextInspectionDeviation] = &[
    TextInspectionDeviation {
        id: "get-url.text",
        exit: 0,
        stdout: "https://example.com/\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "get-title.text",
        exit: 0,
        stdout: "T\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "get-count.text",
        exit: 0,
        stdout: "3\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "get-text.text",
        exit: 0,
        stdout: "hello\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "get-html.text",
        exit: 0,
        stdout: "<b>x</b>\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "get-box.text",
        exit: 0,
        stdout: "map[height:4 width:3 x:1 y:2]\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "get-styles.text",
        exit: 0,
        stdout: "map[color:red]\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "args-get-text-dd",
        exit: 0,
        stdout: "map[ok:true]\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "is-visible.text",
        exit: 0,
        stdout: "true\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "is-enabled.text",
        exit: 0,
        stdout: "true\n",
        stderr: "",
    },
    TextInspectionDeviation {
        id: "is-checked.text",
        exit: 1,
        stdout: "false\n",
        stderr: "state checked is false\n",
    },
];

fn platform_mismatch(scenario: &Value) -> bool {
    let darwin_only = scenario
        .get("platform")
        .and_then(Value::as_str)
        .is_some_and(|p| p == "darwin")
        || scenario
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| UNTAGGED_DARWIN_ONLY.contains(&id));
    darwin_only && !cfg!(target_os = "macos")
}

/// Doctor gained Safari automation checks after the Go oracle was recorded:
/// which safaridriver processes hold Safari's single automation session and
/// which Safari engine is therefore usable (#1550, #1553). The recorded bytes
/// stay frozen, so these newer checks are removed from both sides before the
/// comparison; their own behaviour is covered by the Safari engine and doctor
/// unit tests. JSON mode is compared canonically because `serde_json` without
/// `preserve_order` cannot reproduce Go's field order.
const DOCTOR_ADDITION_NAMES: &[&str] = &["safari_driver", "safari_automation", "safari_engine"];

fn strip_doctor_additions(text: &str) -> String {
    let mut output = String::new();
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n');
        if body.trim_start().starts_with('{') {
            let Ok(mut value) = serde_json::from_str::<Value>(body) else {
                return text.to_owned();
            };
            if let Some(checks) = value
                .pointer_mut("/data/checks")
                .and_then(Value::as_array_mut)
            {
                checks.retain(|check| {
                    !DOCTOR_ADDITION_NAMES
                        .contains(&check.get("name").and_then(Value::as_str).unwrap_or(""))
                });
                let status = if checks.iter().any(|check| check["status"] == "fail") {
                    "fail"
                } else if checks.iter().any(|check| check["status"] == "warn") {
                    "warn"
                } else {
                    "pass"
                };
                if let Some(data) = value.get_mut("data").and_then(Value::as_object_mut) {
                    data.insert("status".to_owned(), serde_json::json!(status));
                }
            }
            output.push_str(&serde_json::to_string(&value).unwrap_or_default());
            output.push('\n');
            continue;
        }
        let check_name = body
            .strip_prefix('[')
            .and_then(|rest| rest.split_once("] "))
            .and_then(|(_, rest)| rest.split_once(':'))
            .map(|(name, _)| name);
        if check_name.is_some_and(|name| DOCTOR_ADDITION_NAMES.contains(&name)) {
            continue;
        }
        output.push_str(line);
    }
    output
}

#[test]
fn rust_cli_matches_frozen_go_cli_observations() {
    let oracle: Value = serde_json::from_str(ORACLE).expect("oracle json");
    let scenarios = oracle["scenarios"].as_array().expect("scenarios");
    assert!(
        scenarios.len() > 500,
        "oracle corpus shrank: {}",
        scenarios.len()
    );
    let only = std::env::var("CLI_ORACLE_ONLY").ok();
    let mut report = Vec::new();
    let mut json_report = serde_json::Map::new();
    let mut compared = 0usize;
    for scenario in scenarios {
        let id = scenario["id"].as_str().expect("id");
        if only.as_deref().is_some_and(|needle| !id.contains(needle)) || platform_mismatch(scenario)
        {
            continue;
        }
        compared += 1;
        let got = run_scenario(scenario);
        let want = &scenario["expected"];
        let mut want_exit = want["exit"].as_i64();
        let mut want_stdout =
            with_engine_choices(&strip_rust_only_commands(&normalize_profile_list(
                &localize_socket_dir(&strip_retired(want["stdout"].as_str().unwrap_or_default())),
            )));
        let mut want_stderr = want["stderr"]
            .as_str()
            .map(|text| with_engine_choices(&localize_socket_dir(text)));
        if let Some(row) = TEXT_INSPECTION_DEVIATIONS.iter().find(|row| row.id == id) {
            want_exit = Some(row.exit);
            want_stdout = row.stdout.to_owned();
            want_stderr = Some(row.stderr.to_owned());
        }
        let want_stdout = strip_rust_only_flags(&want_stdout);
        let got_stdout = strip_rust_only_commands(&normalize_profile_list(&got.stdout));
        let got_stdout = strip_rust_only_flags(&got_stdout);
        let (want_stdout, got_stdout) = if id.starts_with("doctor-") {
            (
                strip_doctor_additions(&want_stdout),
                strip_doctor_additions(&got_stdout),
            )
        } else {
            (want_stdout, got_stdout)
        };
        let mut diffs = Vec::new();
        if want_exit != Some(got.exit) {
            diffs.push(format!("exit: want {want_exit:?} got {}", got.exit));
        }
        if want_stdout != got_stdout {
            diffs.push(format!(
                "stdout:\n  want {want_stdout:?}\n  got  {:?}",
                got_stdout
            ));
        }
        if want_stderr.as_deref() != Some(got.stderr.as_str()) {
            diffs.push(format!(
                "stderr:\n  want {want_stderr:?}\n  got  {:?}",
                got.stderr
            ));
        }
        let want_frames = canonical_numbers(&want["frames"])
            .as_array()
            .cloned()
            .unwrap_or_default();
        let got_frames = canonical_numbers(&Value::Array(got.frames.clone()))
            .as_array()
            .cloned()
            .unwrap_or_default();
        if want_frames != got_frames {
            diffs.push(format!(
                "frames:\n  want {}\n  got  {}",
                Value::Array(want_frames),
                Value::Array(got.frames.clone())
            ));
        }
        let want_files: BTreeMap<String, String> = want
            .get("files_after")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        if want_files != got.files_after {
            diffs.push(format!(
                "files_after:\n  want {want_files:?}\n  got  {:?}",
                got.files_after
            ));
        }
        if !diffs.is_empty() {
            json_report.insert(
                id.to_owned(),
                serde_json::json!({
                    "argv": scenario["argv"],
                    "want": {"exit": want_exit, "stdout": want_stdout, "stderr": want_stderr, "frames": want["frames"]},
                    "got": {"exit": got.exit, "stdout": got.stdout, "stderr": got.stderr, "frames": got.frames},
                }),
            );
            report.push(format!(
                "## {id} {}\n{}",
                scenario["argv"],
                diffs.join("\n")
            ));
        }
    }
    if let Ok(path) = std::env::var("CLI_ORACLE_REPORT") {
        fs::write(
            path,
            serde_json::to_string_pretty(&json_report).expect("report"),
        )
        .expect("write report");
    }
    assert!(compared > 0, "no scenario selected");
    assert!(
        report.is_empty(),
        "{} of {compared} scenarios differ from the Go oracle (first 40 shown):\n{}",
        report.len(),
        report
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n")
    );
}

/// The deviations above are only legitimate while the frozen rows really
/// record the #1547 decode failure; a re-recorded corpus must drop them.
#[test]
fn inspection_deviations_still_describe_the_frozen_bug() {
    let oracle: Value = serde_json::from_str(ORACLE).expect("oracle json");
    let scenarios = oracle["scenarios"].as_array().expect("scenarios");
    for row in TEXT_INSPECTION_DEVIATIONS {
        let scenario = scenarios
            .iter()
            .find(|scenario| scenario["id"] == row.id)
            .unwrap_or_else(|| panic!("{} is not a frozen scenario", row.id));
        let expected = &scenario["expected"];
        assert_eq!(
            expected["stdout"].as_str(),
            Some(""),
            "{} no longer records the #1547 decode bug; drop the deviation",
            row.id
        );
        assert_eq!(
            expected["stderr"].as_str(),
            Some("decode inspection value: unexpected end of JSON input\n"),
            "{} no longer records the #1547 decode bug; drop the deviation",
            row.id
        );
    }
}
