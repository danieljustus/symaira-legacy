//! `symbrain usage claim-reset` output: a dry run names what would be cleared,
//! the confirmed run reports the same facts and that the grant was spent
//! (#1431). Error texts come from the library and never carry a credential.
use std::io::Write;

use symbrain_core::exit;
use symbrain_core::output::{self, OutputFormat};
use symbrain_usage::{ClaimOutcome, ClaimPlan};

#[derive(serde::Serialize)]
struct ClaimReport<'a> {
    provider: &'a str,
    account: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_id: Option<&'a str>,
    grant_id: &'a str,
    resets_left: u64,
    clears: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    ends_at: Option<String>,
    plan_digest: String,
    claimed: bool,
    dry_run: bool,
}

fn report_json(outcome: &ClaimOutcome) -> ClaimReport<'_> {
    let plan = outcome.plan();
    ClaimReport {
        provider: &plan.provider,
        account: &plan.account,
        account_id: plan.account_id.as_deref(),
        grant_id: &plan.grant_id,
        resets_left: plan.resets_left,
        clears: &plan.clears,
        ends_at: plan.ends_at_rfc3339(),
        plan_digest: plan.digest(),
        claimed: matches!(outcome, ClaimOutcome::Claimed(_)),
        dry_run: matches!(outcome, ClaimOutcome::DryRun(_)),
    }
}

fn write_table(writer: &mut dyn Write, outcome: &ClaimOutcome) -> std::io::Result<()> {
    let plan: &ClaimPlan = outcome.plan();
    let clears = if plan.clears.is_empty() {
        "none reported".to_owned()
    } else {
        plan.clears.join(",")
    };
    writeln!(
        writer,
        "claim-reset\t{}\t{}\tgrant={}\tresets_left={}\tclears={}",
        plan.provider, plan.account, plan.grant_id, plan.resets_left, clears
    )?;
    if let Some(ends_at) = plan.ends_at_rfc3339() {
        writeln!(writer, "  ends at\t{ends_at}")?;
    }
    match outcome {
        ClaimOutcome::DryRun(_) => writeln!(
            writer,
            "  dry run\tno request was sent; rerun with --confirm to spend grant {}",
            plan.grant_id
        ),
        ClaimOutcome::Claimed(_) => writeln!(writer, "  claimed\tthe grant was spent"),
    }
}

/// Renders a claim outcome; returns the process exit code.
pub(super) fn render(
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    format: OutputFormat,
    outcome: &ClaimOutcome,
) -> u8 {
    let report = report_json(outcome);
    let result = output::render(stdout, format, &report, |writer| {
        write_table(writer, outcome)
    });
    if result.is_err() {
        let _ = writeln!(stderr, "symbrain usage: format output");
        return exit::GENERIC;
    }
    exit::OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use symbrain_core::output::OutputFormat;

    fn plan() -> ClaimPlan {
        ClaimPlan {
            provider: "claude".into(),
            account: "claude-1a2b3c4d".into(),
            account_id: Some("claude:keychain:personal:0011223344556677".into()),
            grant_id: "g1".into(),
            resets_left: 1,
            clears: vec!["five_hour".into(), "seven_day".into()],
            ends_at: None,
        }
    }

    #[test]
    fn a_dry_run_says_nothing_was_sent_and_a_claim_says_it_was() {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        assert_eq!(
            render(
                &mut stdout,
                &mut stderr,
                OutputFormat::Table,
                &ClaimOutcome::DryRun(plan())
            ),
            exit::OK
        );
        let table = String::from_utf8(stdout).expect("utf8");
        assert_eq!(
            table,
            "claim-reset\tclaude\tclaude-1a2b3c4d\tgrant=g1\tresets_left=1\tclears=five_hour,seven_day\n  dry run\tno request was sent; rerun with --confirm to spend grant g1\n"
        );
        let mut stdout = Vec::new();
        assert_eq!(
            render(
                &mut stdout,
                &mut stderr,
                OutputFormat::Table,
                &ClaimOutcome::Claimed(plan())
            ),
            exit::OK
        );
        assert!(
            String::from_utf8(stdout)
                .expect("utf8")
                .ends_with("  claimed\tthe grant was spent\n")
        );
    }

    #[test]
    fn json_carries_the_plan_and_the_outcome_without_a_credential() {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        assert_eq!(
            render(
                &mut stdout,
                &mut stderr,
                OutputFormat::Json,
                &ClaimOutcome::Claimed(plan())
            ),
            exit::OK
        );
        let json: serde_json::Value = serde_json::from_slice(&stdout).expect("claim report JSON");
        assert_eq!(json["provider"], "claude");
        assert_eq!(json["account"], "claude-1a2b3c4d");
        assert_eq!(
            json["account_id"],
            "claude:keychain:personal:0011223344556677"
        );
        assert_eq!(json["grant_id"], "g1");
        assert_eq!(json["resets_left"], 1);
        assert_eq!(
            json["clears"],
            serde_json::json!(["five_hour", "seven_day"])
        );
        assert_eq!(json["plan_digest"], plan().digest());
        assert_eq!(json["claimed"], true);
        assert_eq!(json["dry_run"], false);
        assert!(json.get("ends_at").is_none());
    }

    #[test]
    fn a_dry_run_json_names_the_account_id_and_digest_to_confirm_with() {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        assert_eq!(
            render(
                &mut stdout,
                &mut stderr,
                OutputFormat::Json,
                &ClaimOutcome::DryRun(plan())
            ),
            exit::OK
        );
        let json: serde_json::Value = serde_json::from_slice(&stdout).expect("claim report JSON");
        assert_eq!(json["dry_run"], true);
        assert_eq!(json["claimed"], false);
        assert_eq!(
            json["account_id"],
            "claude:keychain:personal:0011223344556677"
        );
        assert_eq!(json["plan_digest"], plan().digest());
        assert!(!String::from_utf8_lossy(&stdout).contains("Bearer"));
    }
}
