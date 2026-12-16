//! `search.temporal_extraction_enabled` constrains `symbrain memory search`
//! (#1429).
//!
//! A memory is written "now"; a query carrying "yesterday" must be hidden when
//! the switch is on and found when it is off (the shipped default). Both runs
//! drive the real binary, so the config load, the extractor and the windowed
//! search are exercised together.

use std::path::PathBuf;
use std::process::Command;

use symbrain_memory::{SetOptions, Store};

const BIN: &str = env!("CARGO_BIN_EXE_symbrain");
const UNREACHABLE: &str = "http://127.0.0.1:1/api/embeddings";
/// The write carries the query's words, including the temporal one, so the
/// only thing separating the two runs is the config switch.
const MEMORY: &str = "Quarzblau rollout checklist yesterday: freeze the build, verify the rollout checklist and inform support.";

struct Sandbox {
    _guard: tempfile::TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str, temporal_extraction: Option<bool>) -> Self {
        let guard = tempfile::Builder::new()
            .prefix(&format!("temporal-{name}-"))
            .tempdir()
            .expect("sandbox directory");
        let root = guard.path().canonicalize().expect("canonical sandbox");
        for dir in ["home", "work", "xdg/config", "xdg/data", "xdg/cache"] {
            std::fs::create_dir_all(root.join(dir)).expect("sandbox layout");
        }
        let config_dir = root.join("xdg/config/symmemory");
        std::fs::create_dir_all(&config_dir).expect("config directory");
        let switch = temporal_extraction.map_or_else(String::new, |enabled| {
            format!("\n[search]\ntemporal_extraction_enabled = {enabled}\n")
        });
        // Top-level keys go before the table header: after `[search]` the
        // URL would become `search.ollama.url` and a local Ollama on the
        // default port would answer the search.
        std::fs::write(
            config_dir.join("config.toml"),
            format!("ollama.url = \"{UNREACHABLE}\"\n{switch}"),
        )
        .expect("config file");

        let store = Store::open(&root.join("memory.db")).expect("open store");
        store
            .set_with_options(
                MEMORY,
                "global",
                "reference",
                serde_json::Map::new(),
                &SetOptions {
                    actor: "temporal-test".into(),
                    ..SetOptions::default()
                },
            )
            .expect("seed memory");
        Self {
            _guard: guard,
            root,
        }
    }

    fn search(&self, query: &str) -> Vec<serde_json::Value> {
        let db: PathBuf = self.root.join("memory.db");
        let mut command = Command::new(BIN);
        command
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg/config"))
            .env("XDG_DATA_HOME", self.root.join("xdg/data"))
            .env("XDG_CACHE_HOME", self.root.join("xdg/cache"))
            .env("PATH", "")
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .current_dir(self.root.join("work"))
            .args([
                "memory",
                "search",
                query,
                "--db",
                db.to_str().expect("db path"),
                "--limit",
                "10",
                "--json",
            ]);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        let output = command.output().expect("run symbrain memory search");
        assert!(
            output.status.success(),
            "search {query:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("json search output")
    }
}

#[test]
fn enabled_extraction_applies_the_recognised_window() {
    let sandbox = Sandbox::new("on", Some(true));
    let hits = sandbox.search("quarzblau rollout checklist yesterday");
    assert!(
        hits.is_empty(),
        "the window excludes today's write, got {hits:?}"
    );
}

#[test]
fn disabled_extraction_search_ignores_time_words() {
    let sandbox = Sandbox::new("off", Some(false));
    let hits = sandbox.search("quarzblau rollout checklist yesterday");
    assert_eq!(
        hits.len(),
        1,
        "with the switch off the time word is just text: {hits:?}"
    );
}

#[test]
fn the_setting_is_off_unless_configured() {
    let sandbox = Sandbox::new("unset", None);
    let hits = sandbox.search("quarzblau rollout checklist yesterday");
    assert_eq!(
        hits.len(),
        1,
        "shipped default must keep the behaviour: {hits:?}"
    );
}
