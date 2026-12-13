//! Help text of every Go cobra command against the frozen tree
//! (`testdata/port/cli/tree.json`, recorded from the real Go binary by
//! `testdata/port/cli/gen_tree.py`; provenance is inside the file). Completion
//! scripts and `__complete` answers are replayed by `cli_oracle.rs`. No Go
//! binary, source or toolchain is needed at test time.

use std::{path::Path, process::Command};

use serde_json::Value;

const TREE: &str = include_str!("../../../testdata/port/cli/tree.json");
const RETIRED: &str = "compat-sidecar";

fn run(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(Path::new(env!("CARGO_BIN_EXE_symbrowse")))
        .args(args)
        .env_clear()
        .env("LANG", "C")
        .env("HOME", std::env::temp_dir())
        .output()
        .expect("run symbrowse");
    (
        output.status.code().expect("exit code"),
        String::from_utf8(output.stdout).expect("UTF-8 stdout"),
        String::from_utf8(output.stderr).expect("UTF-8 stderr"),
    )
}

/// Go lists the retired `compat-sidecar` command; Rust must not (the column
/// width is set by the longer `scrollintoview`, so dropping the line is exact).
fn without_retired(help: &str) -> String {
    help.split_inclusive('\n')
        .filter(|line| !line.starts_with(&format!("  {RETIRED} ")))
        .collect()
}

#[test]
fn frozen_tree_has_go_provenance() {
    let tree: Value = serde_json::from_str(TREE).expect("tree json");
    let provenance = &tree["provenance"];
    assert!(
        provenance["go_version"]
            .as_str()
            .unwrap()
            .starts_with("go version go1.")
    );
    assert!(provenance["go_binary_sha256"].as_str().unwrap().len() == 64);
    assert!(!tree["nodes"].as_array().unwrap().is_empty());
}

/// `state check` is a Rust-only subcommand (#1548) and `search` a Rust-only
/// root command (#1556): the Go tree predates both. Their names are no longer
/// than the widest sibling of their group, so the recorded column layout is
/// unchanged and the lines can be dropped exactly — the commands' own help is
/// covered by `state_check.rs` and `search_cli.rs`, not by the frozen tree.
const RUST_ONLY_SUBCOMMANDS: &[(&str, &str)] = &[("state", "check"), ("", "search")];

/// Flags the Rust CLI adds to a recorded command (#1556): `--engine` selects
/// the session engine per command. The recorded `--help` has no such line, so
/// it is dropped from both sides; the flag is pinned in `search_cli.rs`.
const RUST_ONLY_FLAGS: &[(&str, &str)] = &[
    ("open", "--engine string"),
    ("goto", "--engine string"),
    ("read", "--engine string"),
    ("snapshot", "--engine string"),
];

/// The `--engine` flag descriptions name the closed engine list. The frozen Go
/// recording predates `webkit-helper` (#1570), so the declared substitution is
/// applied to the recording here; `symbrowse-cli` renders the same substitution
/// (`cobra::with_engine_choices`). Everything else stays byte-compared.
fn with_engine_choices(help: &str) -> String {
    help.replace(
        symbrowse_core::advertise::RECORDED_ENGINE_FLAG_HELP,
        symbrowse_core::advertise::ENGINE_FLAG_HELP,
    )
    .replace(
        symbrowse_core::advertise::RECORDED_COMMAND_ENGINE_FLAG_HELP,
        symbrowse_core::advertise::COMMAND_ENGINE_FLAG_HELP,
    )
}

fn without_rust_only(path: &[&str], help: &str) -> String {
    let parent = path.last().copied().unwrap_or_default();
    let names: Vec<&str> = RUST_ONLY_SUBCOMMANDS
        .iter()
        .filter(|(owner, _)| *owner == parent)
        .map(|(_, name)| *name)
        .collect();
    let flags: Vec<&str> = RUST_ONLY_FLAGS
        .iter()
        .filter(|(command, _)| Some(*command) == path.first().copied())
        .map(|(_, flag)| *flag)
        .collect();
    if names.is_empty() && flags.is_empty() {
        return help.to_owned();
    }
    help.split_inclusive('\n')
        .filter(|line| {
            let trimmed = line.trim_start();
            !names
                .iter()
                .any(|name| trimmed.starts_with(&format!("{name} ")))
                && !flags.iter().any(|flag| trimmed.starts_with(flag))
        })
        .collect()
}

#[test]
fn help_for_every_go_command_matches_the_frozen_tree() {
    let tree: Value = serde_json::from_str(TREE).expect("tree json");
    let mut checked = 0;
    for node in tree["nodes"].as_array().expect("nodes") {
        let path: Vec<&str> = node["path"]
            .as_array()
            .expect("path")
            .iter()
            .map(|part| part.as_str().expect("part"))
            .collect();
        if path.first() == Some(&RETIRED) {
            let (code, _, _) = run(&[RETIRED, "--help"]);
            assert_eq!(
                code, 2,
                "retired command must be a typed transport_retired/unknown error"
            );
            continue;
        }
        let expected = with_engine_choices(&without_rust_only(
            &path,
            &without_retired(node["help"].as_str().expect("help")),
        ));
        let mut args = path.clone();
        args.push("--help");
        let (code, stdout, stderr) = run(&args);
        assert_eq!((code, stderr.as_str()), (0, ""), "{path:?} --help");
        // Drop the declared Rust-only subcommand lines from both sides: the
        // recording never had them, and the volume of the rest must still match.
        assert_eq!(
            without_rust_only(&path, &stdout),
            expected,
            "help drift for {path:?}"
        );
        if !path.is_empty() {
            let mut via_help = vec!["help"];
            via_help.extend(&path);
            let (code, stdout, stderr) = run(&via_help);
            assert_eq!((code, stderr.as_str()), (0, ""), "{via_help:?}");
            assert_eq!(
                without_rust_only(&path, &stdout),
                expected,
                "`help` drift for {path:?}"
            );
        }
        checked += 1;
    }
    assert!(checked > 100, "only {checked} commands checked");
}
