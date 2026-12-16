//! `--accounts all` and `usage claim-reset` at the process boundary: the
//! default report keeps its bytes, the claim refuses without a login, and no
//! test path reaches a provider (every credential env var is poisoned).
#[path = "../../test-support/coverage.rs"]
mod coverage;

use std::process::{Command, Output};

const POISONED: [&str; 12] = [
    "ANTHROPIC_ADMIN_KEY",
    "ANTHROPIC_OAUTH_TOKEN",
    "CODEX_ACCESS_TOKEN",
    "COPILOT_ACCESS_TOKEN",
    "CURSOR_COOKIE",
    "KIMI_CODE_API_KEY",
    "MOONSHOT_API_KEY",
    "NOUS_PORTAL_ACCESS_TOKEN",
    "OPENCODE_COOKIE",
    "OPENROUTER_API_KEY",
    "ZAI_API_KEY",
    "GROK_ACCESS_TOKEN",
];

fn run(home: &tempfile::TempDir, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_symbrain"));
    command
        .args(args)
        .env_clear()
        .envs(coverage::profile_environment())
        .env("HOME", home.path())
        .env("CODEX_HOME", home.path())
        .env("GROK_HOME", home.path())
        .env("PATH", home.path());
    for key in POISONED {
        command.env(key, "symvault://test/excluded");
    }
    command.output().expect("run symbrain")
}

#[test]
fn all_accounts_never_changes_a_single_row_report() {
    let home = tempfile::tempdir().unwrap();
    for format in [["--output", "json"], ["--output", "table"]] {
        let default = run(
            &home,
            &["usage", "--providers", "codex", format[0], format[1]],
        );
        let all = run(
            &home,
            &[
                "usage",
                "--providers",
                "codex",
                "--accounts",
                "all",
                format[0],
                format[1],
            ],
        );
        assert_eq!(default.status.code(), Some(0), "{:?}", default.stderr);
        assert_eq!(
            String::from_utf8_lossy(&all.stderr),
            String::from_utf8_lossy(&default.stderr)
        );
        assert_eq!(
            all.stdout, default.stdout,
            "{} with --accounts all drifted",
            format[1]
        );
        assert!(!String::from_utf8_lossy(&all.stdout).contains("account_label"));
    }
}

#[test]
fn an_invalid_accounts_value_is_a_usage_error_before_discovery() {
    let home = tempfile::tempdir().unwrap();
    for args in [
        vec!["usage", "--accounts", "many"],
        vec!["usage", "--accounts"],
        vec!["usage", "--accounts=all", "--providers", "unknown"],
        vec!["usage", "--accounts", "claude:file:personal:not-hex"],
        vec![
            "usage",
            "--accounts",
            "claude:file:personal:0011223344556677,",
        ],
    ] {
        let output = run(&home, &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, [] as [u8; 0], "{args:?}");
    }
}

#[test]
fn a_valid_account_id_list_is_accepted_without_discovery() {
    let home = tempfile::tempdir().unwrap();
    let id = "claude:file:personal:0011223344556677";
    let output = run(
        &home,
        &[
            "usage",
            "--providers",
            "claude",
            "--accounts",
            id,
            "--output",
            "json",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("usage report JSON");
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["providers"], serde_json::json!([]));
}

#[test]
fn a_bound_confirm_for_a_missing_login_is_machine_readable() {
    let home = tempfile::tempdir().unwrap();
    let id = "claude:file:personal:0011223344556677";
    let output = run(
        &home,
        &[
            "usage",
            "claim-reset",
            "claude",
            "g1",
            "--confirm",
            "--account-id",
            id,
            "--output",
            "json",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let error: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("claim error JSON");
    assert_eq!(error["error"], "identity_changed");
    assert_eq!(error["code"], "identity_changed");
    assert!(error["message"].as_str().is_some_and(|m| m.contains(id)));
}

#[test]
fn claim_reset_refuses_without_a_login_and_names_its_arguments() {
    let home = tempfile::tempdir().unwrap();
    let missing_login = run(&home, &["usage", "claim-reset", "claude", "g1"]);
    assert_eq!(missing_login.status.code(), Some(1));
    assert_eq!(missing_login.stdout, [] as [u8; 0]);
    assert!(
        String::from_utf8_lossy(&missing_login.stderr)
            .contains("no Claude OAuth login on this machine"),
        "{}",
        String::from_utf8_lossy(&missing_login.stderr)
    );

    let unsupported = run(&home, &["usage", "claim-reset", "codex", "g1", "--confirm"]);
    assert_eq!(unsupported.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&unsupported.stderr)
            .contains("reset grants are only reported for claude"),
        "{}",
        String::from_utf8_lossy(&unsupported.stderr)
    );

    for args in [
        vec!["usage", "claim-reset"],
        vec!["usage", "claim-reset", "claude"],
        vec!["usage", "claim-reset", "claude", "g1", "extra"],
        vec!["usage", "claim-reset", "claude", "g1", "--bogus"],
    ] {
        let output = run(&home, &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, [] as [u8; 0], "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("excluded"),
            "{args:?}: a credential value reached the error text"
        );
    }
}
