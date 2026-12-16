use std::ffi::OsString;
use std::io::Write;

use symbrain_core::config::format_go_quoted;
use symbrain_core::exit;
use symbrain_core::output::{self, OutputFormat};
use symbrain_usage::{
    AccountSelection, ClaimBinding, ProviderSelection, Report, Service, UsageMeter,
};

mod args;
mod claim;
mod details;

const HELP: &str = "symbrain usage — AI subscription/token usage per provider\n\nUsage:\n  symbrain usage [--providers ID,ID] [--accounts one|all|ACCOUNT_ID,ACCOUNT_ID]\n  symbrain usage claim-reset <provider> <grant-id> [--confirm]\n      [--account LABEL|ACCOUNT_ID] [--expect-account ID] [--expect-grant GRANT]\n      [--expect-clears FAMILY,FAMILY] [--expect-digest DIGEST]\n\n--providers selects only those providers before credential discovery.\nDefault IDs: claude,codex,copilot,cursor,kimi,moonshot,nous,opencode,openrouter,antigravity.\nOpt-in IDs: zai (ZAI_API_KEY), devin (DEVIN_API_KEY, Codeium-compatible),\ngrok (GROK_ACCESS_TOKEN or GROK_HOME/auth.json), ollama (local signing key only).\n\n--accounts all reports every local login of a provider as its own row (Claude\ntoday): each row is read with its own credential, named by its non-secret\nlabel, and carries a stable account id. A comma-separated list of those ids\nreads and requests only the listed logins; unlisted logins are skipped before\ncredential discovery. The default, --accounts one, keeps one row per provider.\n\nclaim-reset reads the reset-grant block of the login this report reads and\nprints what the grant would clear, sending nothing. With --confirm it spends\nthe grant (Claude only; this is irreversible and rate limited). The confirmed\ncall can name a non-default login with --account and binds the account id,\ngrant, limit families and dry-run digest; any mismatch exits non-zero with an\nidentity_changed error and sends no claim request.\n\nThe global --output table|json flag (or --json) selects the output format.\n\nProviders: Claude, Codex, Copilot, Cursor, Kimi, Moonshot, Nous Portal,\nOpenCode, OpenRouter, Antigravity. Credential resolution: an explicit env\nvar per provider, whose value may be a symvault://<path> URI resolved\nthrough the secret store; providers with a native CLI credential file\nfall back to it read-only when the env var is unset. See each provider's\ndoc comment in internal/usage for the macOS-Keychain / local-database\nstrategies not ported from the Swift original.\n";

const CLAIM_USAGE: &str = "usage: symbrain usage claim-reset <provider> <grant-id> [--confirm] [--account LABEL|ACCOUNT_ID] [--expect-account ID] [--expect-grant GRANT] [--expect-clears FAMILY,FAMILY] [--expect-digest DIGEST]";

// Free-function entry point keeps `lib.rs` byte-identical to the inherited
// global-output owner pinned by the Skills argv oracle (novel.py).
pub fn run(
    args: &[OsString],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    format: OutputFormat,
) -> u8 {
    classify(args).run(stdout, stderr, format)
}

pub(crate) fn classify(args: &[OsString]) -> args::Invocation {
    args::classify(args)
}

impl args::Invocation {
    pub(crate) fn run(
        self,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
        format: OutputFormat,
    ) -> u8 {
        match self {
            Self::Report {
                selection,
                accounts,
            } => run_report(&selection, &accounts, stdout, stderr, format),
            Self::Claim {
                provider,
                grant_id,
                confirm,
                binding,
            } => run_claim(
                &provider, &grant_id, confirm, &binding, stdout, stderr, format,
            ),
            Self::ClaimHelp => {
                let _ = writeln!(stderr, "{CLAIM_USAGE}");
                let _ = stderr.write_all(HELP.as_bytes());
                exit::USAGE
            }
            Self::ClaimUsage => {
                let _ = writeln!(stderr, "{CLAIM_USAGE}");
                exit::USAGE
            }
            Self::ClaimMissingValue(value) => {
                flag_error(stderr, b"flag needs an argument: -", &value)
            }
            Self::SelectionError(error) => {
                let _ = writeln!(stderr, "symbrain usage: {error}");
                exit::USAGE
            }
            Self::MissingProviders => {
                flag_error(stderr, b"flag needs an argument: -", b"providers")
            }
            Self::MissingAccounts => flag_error(stderr, b"flag needs an argument: -", b"accounts"),
            Self::BadAccounts => {
                let _ = writeln!(
                    stderr,
                    "symbrain usage: --accounts must be one, all, or a list of account ids"
                );
                exit::USAGE
            }
            Self::Help => {
                let _ = stderr.write_all(HELP.as_bytes());
                exit::USAGE
            }
            Self::BadSyntax(value) => flag_error(stderr, b"bad flag syntax: ", &value),
            Self::UndefinedFlag(value) => {
                flag_error(stderr, b"flag provided but not defined: -", &value)
            }
            Self::Unexpected(arg) => {
                let _ = writeln!(
                    stderr,
                    "symbrain usage: unexpected argument {}",
                    format_go_quoted(&arg)
                );
                exit::USAGE
            }
        }
    }
}

fn run_report(
    selection: &ProviderSelection,
    accounts: &AccountSelection,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    format: OutputFormat,
) -> u8 {
    let service =
        Service::with_selection_and_accounts(selection, accounts).with_retry_after_field();
    let report = service.report();
    let result = output::render(stdout, format, &report, |writer| {
        render_report_table(writer, &report)
    });
    if result.is_err() {
        let _ = writeln!(stderr, "symbrain usage: format output");
        return exit::GENERIC;
    }
    exit::OK
}

fn run_claim(
    provider: &str,
    grant_id: &str,
    confirm: bool,
    binding: &ClaimBinding,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    format: OutputFormat,
) -> u8 {
    match symbrain_usage::claim_reset_bound(provider, grant_id, confirm, binding) {
        Ok(outcome) => claim::render(stdout, stderr, format, &outcome),
        Err(error) => {
            if matches!(format, OutputFormat::Json) {
                let payload = serde_json::json!({
                    "error": error.code(),
                    "code": error.code(),
                    "message": error.to_string(),
                });
                let _ = writeln!(stderr, "{payload}");
            } else {
                let _ = writeln!(stderr, "symbrain usage: {error}");
            }
            exit::GENERIC
        }
    }
}

fn flag_error(stderr: &mut dyn Write, prefix: &[u8], value: &[u8]) -> u8 {
    let _ = stderr.write_all(prefix);
    let _ = stderr.write_all(value);
    let _ = stderr.write_all(b"\n");
    let _ = stderr.write_all(HELP.as_bytes());
    exit::USAGE
}

fn render_report_table(writer: &mut dyn Write, report: &Report) -> std::io::Result<()> {
    for provider in &report.providers {
        write!(writer, "{}\t{}\t", provider.id, provider.display_name)?;
        if let Some(label) = &provider.account_label {
            write!(writer, "account={label}\t")?;
        }
        if !provider.configured {
            writeln!(writer, "not configured\t{}", provider.auth_status.detail)?;
        } else if let Some(error) = &provider.error {
            writeln!(writer, "error\t{error}")?;
        } else if let Some(snapshot) = &provider.snapshot {
            writeln!(writer, "ok\tsource={}", snapshot.source)?;
            details::write_details(writer, snapshot)?;
            for meter in &snapshot.meters {
                writeln!(
                    writer,
                    "  {}\t{}\t{}",
                    meter.label,
                    meter_value(meter),
                    meter.unit
                )?;
            }
        } else {
            writeln!(writer, "unknown")?;
        }
        for account in &provider.accounts {
            writeln!(
                writer,
                "  account\t{}\t{}\t{}",
                account.label, account.state, account.source
            )?;
        }
        if let Some(h) = &provider.history {
            writeln!(
                writer,
                "  local history\t{}\tscope={} attribution={}",
                h.status, h.scope, h.attribution
            )?;
            for period in &h.periods {
                for model in &period.models {
                    writeln!(
                        writer,
                        "  {}\t{}\t{} tokens",
                        period.key,
                        model.model,
                        model.tokens.as_deref().unwrap_or("?")
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn meter_value(meter: &UsageMeter) -> String {
    let used = meter.used.as_deref().unwrap_or("?");
    meter
        .limit
        .as_deref()
        .map_or_else(|| used.to_owned(), |limit| format!("{used}/{limit}"))
}

// Keep table rendering testable without making the public usage report depend
// on CLI concerns.
#[cfg(test)]
#[path = "usage_fetch_output_tests.rs"]
mod fetch_output_tests;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_is_native_without_resolving_credentials() {
        for flag in ["-h", "--help"] {
            let args = [OsString::from(flag)];
            let invocation = classify(&args);
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            assert_eq!(
                invocation.run(&mut stdout, &mut stderr, OutputFormat::Table),
                exit::USAGE
            );
            assert_eq!(stdout, [] as [u8; 0]);
            assert_eq!(stderr, HELP.as_bytes());
        }
    }

    #[test]
    fn table_matches_go_shape() {
        let report = Report {
            schema_version: 1,
            providers: vec![symbrain_usage::ProviderUsage {
                id: "x".into(),
                display_name: "X".into(),
                configured: true,
                auth_status: symbrain_usage::AuthStatus::default(),
                snapshot: Some(symbrain_usage::UsageSnapshot {
                    provider_id: "x".into(),
                    meters: vec![UsageMeter {
                        label: "quota".into(),
                        used: Some("1".into()),
                        limit: Some("2".into()),
                        unit: "%".into(),
                        resets_at: None,
                    }],
                    balance: None,
                    currency: None,
                    fetched_at: time::OffsetDateTime::UNIX_EPOCH,
                    source: "api".into(),
                    ..symbrain_usage::UsageSnapshot::default()
                }),
                history: None,
                accounts: Vec::new(),
                error: None,
                retry_after_seconds: None,
                account_label: None,
            }],
        };
        let mut out = Vec::new();
        render_report_table(&mut out, &report).expect("render");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "x\tX\tok\tsource=api\n  quota\t1/2\t%\n"
        );
    }

    #[test]
    fn an_account_label_prefixes_the_row_without_touching_the_default() {
        let row = |label: Option<&str>| symbrain_usage::ProviderUsage {
            id: "x".into(),
            display_name: "X".into(),
            configured: false,
            auth_status: symbrain_usage::AuthStatus {
                detail: "none".into(),
                ..symbrain_usage::AuthStatus::default()
            },
            account_label: label.map(str::to_owned),
            ..symbrain_usage::ProviderUsage::default()
        };
        let report = Report {
            schema_version: 1,
            providers: vec![row(None), row(Some("claude-aaaa"))],
        };
        let mut out = Vec::new();
        render_report_table(&mut out, &report).expect("render");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "x\tX\tnot configured\tnone\nx\tX\taccount=claude-aaaa\tnot configured\tnone\n"
        );
    }

    #[test]
    fn claim_usage_and_bad_accounts_are_usage_exit_codes() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        for incomplete in [vec!["claim-reset"], vec!["claim-reset", "claude"]] {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            let code =
                classify(&args(&incomplete)).run(&mut stdout, &mut stderr, OutputFormat::Table);
            assert_eq!(code, exit::USAGE, "{incomplete:?}");
            assert_eq!(stdout, [] as [u8; 0], "{incomplete:?}");
            assert!(
                String::from_utf8(stderr)
                    .expect("utf8")
                    .starts_with("usage: symbrain usage claim-reset"),
                "{incomplete:?}"
            );
        }
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        assert_eq!(
            classify(&args(&["--accounts", "many"])).run(
                &mut stdout,
                &mut stderr,
                OutputFormat::Json
            ),
            exit::USAGE
        );
        assert_eq!(
            String::from_utf8(stderr).expect("utf8"),
            "symbrain usage: --accounts must be one, all, or a list of account ids\n"
        );
    }
}
