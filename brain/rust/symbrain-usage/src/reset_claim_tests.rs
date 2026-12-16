//! Reset-grant claim against an injected transport (#1431). No test contacts a
//! provider, and no assertion ever prints a credential.
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::{
    ClaimBinding, ClaimError, ClaimLogin, ClaimOutcome, FixtureTransport, Response, Transport,
    claim_reset, claim_reset_bound_with, claim_reset_with,
};

const TOKEN: &str = "claim-only-invalid-token";
const ORG: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

fn login() -> ClaimLogin {
    ClaimLogin {
        label: "claude-1a2b3c4d".to_owned(),
        account_id: crate::stable_account_id("claude", "keychain", "personal", "account-1"),
        token: TOKEN.to_owned(),
    }
}

#[allow(clippy::unnecessary_wraps)] // the transport reply type is Result<Response, String>.
fn ok(body: &str) -> Result<Response, String> {
    Ok(Response {
        status: 200,
        body: body.as_bytes().to_vec(),
        headers: BTreeMap::new(),
    })
}

#[allow(clippy::unnecessary_wraps)] // the transport reply type is Result<Response, String>.
fn status(status: u16) -> Result<Response, String> {
    Ok(Response {
        status,
        body: b"{}".to_vec(),
        headers: BTreeMap::new(),
    })
}

const GRANTS: &str = r#"{"five_hour":{"limit":100,"utilized":45},
 "cedar_ember":{"eligible":true,"next_grant_id":"g1",
   "grants":[{"id":"g1","resets_left":1,"ends_at":"2026-12-10T00:00:00Z",
              "clears":["five_hour","seven_day"]},
             {"id":"g2","resets_left":0,"clears":["five_hour"]}]}}"#;
const PROFILE: &str = r#"{"account":{"uuid":"acct"},"organization":{"uuid":"ORG"}}"#;

fn responses(
    replies: Vec<Result<Response, String>>,
) -> (Arc<FixtureTransport>, Arc<dyn Transport>) {
    let transport = FixtureTransport::with_sequences([("claude".to_owned(), replies)].into());
    let handle: Arc<dyn Transport> = Arc::new(transport.clone());
    (Arc::new(transport), handle)
}

#[test]
fn a_dry_run_reports_what_would_be_cleared_and_sends_nothing_else() {
    let (recorder, transport) = responses(vec![ok(GRANTS)]);
    let outcome = claim_reset_with(&login(), "g1", false, transport).expect("dry run");
    let ClaimOutcome::DryRun(plan) = outcome else {
        panic!("expected a dry run: {outcome:?}");
    };
    assert_eq!(plan.provider, "claude");
    assert_eq!(plan.account, "claude-1a2b3c4d");
    assert_eq!(plan.grant_id, "g1");
    assert_eq!(plan.resets_left, 1);
    assert_eq!(plan.clears, ["five_hour", "seven_day"]);
    let requests = recorder.requests();
    assert_eq!(requests.len(), 1, "a dry run must not claim");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].url, crate::reset_claim::CLAUDE_RESET_GRANTS_URL);
    assert_eq!(
        requests[0].headers.get("Authorization").map(String::as_str),
        Some("Bearer claim-only-invalid-token")
    );
    assert!(requests[0].body.is_none());
}

#[test]
fn the_confirm_flag_sends_exactly_one_claim_with_a_fresh_request_id() {
    let (recorder, transport) =
        responses(vec![ok(GRANTS), ok(&PROFILE.replace("ORG", ORG)), ok("{}")]);
    let outcome = claim_reset_with(&login(), "g1", true, transport).expect("claim");
    assert!(matches!(outcome, ClaimOutcome::Claimed(_)));
    let requests = recorder.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[1].url,
        "https://api.anthropic.com/api/oauth/profile"
    );
    assert_eq!(requests[2].method, "POST");
    assert_eq!(
        requests[2].url,
        format!("https://api.anthropic.com/api/organizations/{ORG}/reset_rate_limits")
    );
    let body: serde_json::Value =
        serde_json::from_slice(requests[2].body.as_deref().expect("body")).expect("json body");
    assert_eq!(body["program"], "cedar_ember");
    assert_eq!(body["grant_id"], "g1");
    let request_id = body["request_id"].as_str().expect("request id");
    assert_eq!(request_id.len(), 36);
    assert_eq!(
        request_id.as_bytes()[14],
        b'4',
        "version 4 id: {request_id}"
    );
    assert!(
        request_id
            .chars()
            .all(|c| c == '-' || c.is_ascii_hexdigit()),
        "{request_id}"
    );
    let plan_json = serde_json::to_string(outcome.plan()).expect("plan json");
    assert!(!plan_json.contains(TOKEN), "{plan_json}");
}

#[test]
fn an_unknown_grant_fails_before_any_claim_request() {
    let (recorder, transport) = responses(vec![ok(GRANTS)]);
    let error = claim_reset_with(&login(), "nope", true, transport).expect_err("unknown grant");
    assert_eq!(
        error,
        ClaimError::UnknownGrant {
            grant_id: "nope".into(),
            available: vec!["g1".into(), "g2".into()],
        }
    );
    assert!(error.to_string().contains("offered: g1, g2"), "{error}");
    assert_eq!(recorder.requests().len(), 1);
}

#[test]
fn a_spent_grant_and_an_ineligible_login_fail_before_any_claim_request() {
    let (recorder, transport) = responses(vec![ok(GRANTS)]);
    let error = claim_reset_with(&login(), "g2", true, transport).expect_err("spent grant");
    assert_eq!(error, ClaimError::NoResetsLeft("g2".into()));
    assert_eq!(recorder.requests().len(), 1);

    let ineligible = r#"{"cedar_ember":{"eligible":false,"ineligible_reason":"surface"}}"#;
    let (recorder, transport) = responses(vec![ok(ineligible)]);
    let error = claim_reset_with(&login(), "g1", true, transport).expect_err("ineligible");
    assert_eq!(error, ClaimError::Ineligible(Some("surface".into())));
    assert_eq!(recorder.requests().len(), 1);
}

#[test]
fn a_response_without_a_grant_block_is_not_claimed() {
    let (recorder, transport) = responses(vec![ok(r#"{"five_hour":{"utilized":45}}"#)]);
    let error = claim_reset_with(&login(), "g1", true, transport).expect_err("no grant block");
    assert_eq!(error, ClaimError::NoGrantBlock);
    assert_eq!(recorder.requests().len(), 1);
}

#[test]
fn a_rejected_read_or_claim_reports_the_status_and_keeps_the_token_out() {
    let (recorder, transport) = responses(vec![status(429)]);
    let error = claim_reset_with(&login(), "g1", true, transport).expect_err("rate limited");
    assert_eq!(
        error,
        ClaimError::Status {
            status: 429,
            what: "reading reset grants",
        }
    );
    assert!(!error.to_string().contains(TOKEN), "{error}");
    assert_eq!(recorder.requests().len(), 1);

    let (recorder, transport) = responses(vec![
        ok(GRANTS),
        ok(&PROFILE.replace("ORG", ORG)),
        status(500),
    ]);
    let error = claim_reset_with(&login(), "g1", true, transport).expect_err("claim rejected");
    assert_eq!(error, ClaimError::ClaimRejected { status: 500 });
    assert_eq!(recorder.requests().len(), 3);
}

#[test]
fn a_profile_without_an_organization_stops_before_the_claim() {
    let (recorder, transport) = responses(vec![ok(GRANTS), ok(r#"{"account":{"uuid":"acct"}}"#)]);
    let error = claim_reset_with(&login(), "g1", true, transport).expect_err("no org");
    assert_eq!(error, ClaimError::NoOrganization);
    assert_eq!(recorder.requests().len(), 2);
}

#[test]
fn a_transport_error_never_echoes_a_credential() {
    let (recorder, transport) = responses(vec![Err(format!("bad Authorization: Bearer {TOKEN}"))]);
    let error = claim_reset_with(&login(), "g1", true, transport).expect_err("transport");
    assert_eq!(
        error,
        ClaimError::Transport("the reset claim request failed before reaching Claude".into())
    );
    assert!(!error.to_string().contains(TOKEN), "{error}");
    assert_eq!(recorder.requests().len(), 1);
}

#[test]
fn only_claude_carries_reset_grants() {
    let error = claim_reset("codex", "g1", true).expect_err("unsupported provider");
    assert_eq!(
        error,
        ClaimError::Unsupported {
            provider: "codex".into()
        }
    );
    assert!(!error.to_string().contains(TOKEN), "{error}");
}

#[test]
fn changing_the_default_login_before_confirm_sends_no_claim() {
    let dry =
        claim_reset_with(&login(), "g1", false, responses(vec![ok(GRANTS)]).1).expect("dry run");
    let expectation = dry.plan().expectation();
    assert_eq!(
        expectation.account_id,
        crate::stable_account_id("claude", "keychain", "personal", "account-1")
    );
    assert_eq!(
        dry.plan().account_id.as_deref(),
        Some(expectation.account_id.as_str())
    );

    // The default login changed between the dry run and the confirmed call.
    let other = ClaimLogin {
        label: "claude-ffffffff".to_owned(),
        account_id: crate::stable_account_id("claude", "keychain", "personal", "account-2"),
        token: "other-account-token".to_owned(),
    };
    let (recorder, transport) =
        responses(vec![ok(GRANTS), ok(&PROFILE.replace("ORG", ORG)), ok("{}")]);
    let binding = ClaimBinding {
        expect_account_id: Some(expectation.account_id.clone()),
        expect_digest: expectation.digest.clone(),
        ..ClaimBinding::default()
    };
    let error = claim_reset_bound_with(&other, "g1", true, &binding, transport)
        .expect_err("identity changed");
    assert!(
        matches!(error, ClaimError::IdentityChanged { .. }),
        "{error:?}"
    );
    assert_eq!(error.code(), "identity_changed");
    assert!(error.to_string().contains("identity_changed"), "{error}");
    assert!(recorder.requests().is_empty(), "a claim request was sent");

    // The same login with a stale digest also stops before the claim.
    let (recorder, transport) =
        responses(vec![ok(GRANTS), ok(&PROFILE.replace("ORG", ORG)), ok("{}")]);
    let binding = ClaimBinding {
        expect_account_id: Some(other.account_id.clone()),
        expect_digest: expectation.digest.clone(),
        ..ClaimBinding::default()
    };
    let error = claim_reset_bound_with(&other, "g1", true, &binding, transport)
        .expect_err("digest changed");
    assert!(
        matches!(error, ClaimError::IdentityChanged { .. }),
        "{error:?}"
    );
    assert_eq!(recorder.requests().len(), 1, "only the grant read ran");
    assert_eq!(recorder.requests()[0].method, "GET");
    assert_ne!(recorder.requests()[0].method, "POST");
}

#[test]
fn a_bound_confirm_matching_the_dry_run_still_claims() {
    let dry =
        claim_reset_with(&login(), "g1", false, responses(vec![ok(GRANTS)]).1).expect("dry run");
    let expectation = dry.plan().expectation();
    let binding = ClaimBinding {
        account: None,
        expect_account_id: Some(expectation.account_id),
        expect_grant_id: Some("g1".into()),
        expect_clears: Some(vec!["five_hour".into(), "seven_day".into()]),
        expect_digest: expectation.digest,
    };
    let (recorder, transport) =
        responses(vec![ok(GRANTS), ok(&PROFILE.replace("ORG", ORG)), ok("{}")]);
    let outcome =
        claim_reset_bound_with(&login(), "g1", true, &binding, transport).expect("bound claim");
    assert!(matches!(outcome, ClaimOutcome::Claimed(_)));
    assert_eq!(recorder.requests().len(), 3);
    assert_eq!(recorder.requests()[2].method, "POST");
}
