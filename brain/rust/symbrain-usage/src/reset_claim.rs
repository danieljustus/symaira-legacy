//! Confirmed, single-use reset-grant claim for Claude (#1431).
//!
//! Reading a grant is part of the usage report. Spending one is a separate,
//! explicitly confirmed action: this module reads the grant block, verifies the
//! grant belongs to the login this report reads, and only then sends the claim
//! request with a fresh idempotency id. Nothing here runs during a report, and
//! no test contacts a provider (every test injects a `Transport`).
//!
//! Wire contract, as Claude Code itself sends it:
//! - `GET https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1`
//! - `GET https://api.anthropic.com/api/oauth/profile`
//! - `POST https://api.anthropic.com/api/organizations/{org}/reset_rate_limits`
//!   with `{"program":"cedar_ember","grant_id":…,"request_id":…}`.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use symbrain_core::go_time;

use time::OffsetDateTime;

use serde::Serialize;

use crate::transport::{Cancellation, Request, Response, Transport};

#[path = "reset_claim_error.rs"]
mod error;
pub use error::ClaimError;

/// Grants check Claude Code runs; the plain usage read returns no grant block.
pub const CLAUDE_RESET_GRANTS_URL: &str =
    "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";
const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const CLAUDE_ORGANIZATIONS_URL: &str = "https://api.anthropic.com/api/organizations";
/// Claude decides grant eligibility per client surface; the check answers
/// `ineligible_reason: "surface"` to a User-Agent it does not know as Claude
/// Code, so the claim speaks as a Claude Code CLI would.
const CLAUDE_CODE_COMPATIBILITY_VERSION: &str = "2.1.294";
const GRANTS_TIMEOUT: Duration = Duration::from_secs(10);
const CLAIM_TIMEOUT: Duration = Duration::from_secs(25);

/// The login a claim acts on. Never serialized; the token never leaves the
/// request headers.
#[derive(Clone)]
pub struct ClaimLogin {
    /// Non-secret label, the same one the report uses.
    pub label: String,
    /// Stable non-secret account id (#1600), independent of the label.
    pub account_id: String,
    pub token: String,
}

/// Identity a confirmed claim must still have: the stable account id, the grant
/// and its limit families, plus the optional digest of the dry-run plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct ClaimExpectation {
    pub account_id: String,
    pub grant_id: String,
    pub clears: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// What a claim would do (dry run) or did. Only non-secret facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimPlan {
    pub provider: String,
    /// Non-secret login label the grant was read with.
    pub account: String,
    /// Stable non-secret account id the claim is bound to (#1600, #1599).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub grant_id: String,
    pub resets_left: u64,
    /// Meters the grant refills, as Claude names them.
    pub clears: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "symbrain_core::go_time::serde_rfc3339_option"
    )]
    pub ends_at: Option<OffsetDateTime>,
}

impl ClaimPlan {
    /// The grant deadline as RFC 3339, or `None` when the grant has none. Kept
    /// here so CLI callers do not need a date library (#1431).
    #[must_use]
    pub fn ends_at_rfc3339(&self) -> Option<String> {
        self.ends_at.map(go_time::rfc3339_secs)
    }

    /// Deterministic digest of the dry-run plan: provider, account id, label,
    /// grant, remaining resets, limit families and deadline.
    #[must_use]
    pub fn digest(&self) -> String {
        use ring::digest::{SHA256, digest};
        use std::fmt::Write as _;
        let material = format!(
            "{provider}\0{account_id}\0{account}\0{grant}\0{left}\0{clears}\0{ends}",
            provider = self.provider,
            account_id = self.account_id.as_deref().unwrap_or(""),
            account = self.account,
            grant = self.grant_id,
            left = self.resets_left,
            clears = self.clears.join(","),
            ends = self.ends_at_rfc3339().unwrap_or_default(),
        );
        let hash = digest(&SHA256, material.as_bytes());
        hash.as_ref()
            .iter()
            .fold(String::with_capacity(64), |mut out, b| {
                let _ = write!(out, "{b:02x}");
                out
            })
    }

    /// The binding a dry run names for its confirmed call.
    #[must_use]
    pub fn expectation(&self) -> ClaimExpectation {
        ClaimExpectation {
            account_id: self.account_id.clone().unwrap_or_default(),
            grant_id: self.grant_id.clone(),
            clears: self.clears.clone(),
            digest: Some(self.digest()),
        }
    }
}

/// Selector and expected identity for a claim invocation (#1599). Empty means
/// the established behavior: the current default login and positional grant.
#[derive(Debug, Clone, Default)]
pub struct ClaimBinding {
    /// Display label or stable account id of the login to address. `None`
    /// keeps the default login.
    pub account: Option<String>,
    /// Stable account id the invocation must resolve to.
    pub expect_account_id: Option<String>,
    /// Grant id that must still be offered.
    pub expect_grant_id: Option<String>,
    /// Exact limit families that must still be cleared.
    pub expect_clears: Option<Vec<String>>,
    /// Digest of the dry-run plan that must still match.
    pub expect_digest: Option<String>,
}

impl ClaimBinding {
    #[must_use]
    pub fn is_unbound(&self) -> bool {
        self.account.is_none()
            && self.expect_account_id.is_none()
            && self.expect_grant_id.is_none()
            && self.expect_clears.is_none()
            && self.expect_digest.is_none()
    }
}

/// Outcome of a claim attempt: a dry run changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    DryRun(ClaimPlan),
    Claimed(ClaimPlan),
}

impl ClaimOutcome {
    #[must_use]
    pub fn plan(&self) -> &ClaimPlan {
        match self {
            Self::DryRun(plan) | Self::Claimed(plan) => plan,
        }
    }
}

/// Claims `grant_id` on the login `symbrain usage` reads for `provider`.
///
/// # Errors
/// Fails — without sending a claim — when the provider has no reset grants, no
/// local OAuth login exists, the grant is unknown or already spent, or the
/// login is ineligible. A dry run never sends the claim.
pub fn claim_reset(
    provider: &str,
    grant_id: &str,
    confirm: bool,
) -> Result<ClaimOutcome, ClaimError> {
    claim_reset_bound(provider, grant_id, confirm, &ClaimBinding::default())
}

/// Claims `grant_id`, addressing the login named by `binding.account` and
/// checking the binding inside the same invocation before any claim request
/// (#1599).
///
/// # Errors
/// As [`claim_reset`], plus [`ClaimError::IdentityChanged`] when the selected
/// login, grant, limit families or dry-run digest no longer match.
pub fn claim_reset_bound(
    provider: &str,
    grant_id: &str,
    confirm: bool,
    binding: &ClaimBinding,
) -> Result<ClaimOutcome, ClaimError> {
    if provider != "claude" {
        return Err(ClaimError::Unsupported {
            provider: provider.to_owned(),
        });
    }
    let login =
        crate::providers::provider_config::claude_claim_login_selected(binding.account.as_deref())
            .ok_or_else(|| match binding.account.as_deref() {
                Some(selector) => ClaimError::IdentityChanged {
                    detail: format!("no Claude local login matches account {selector:?}"),
                },
                None => ClaimError::NotSignedIn,
            })?;
    if let Some(expected) = &binding.expect_account_id
        && expected != &login.account_id
    {
        return Err(ClaimError::IdentityChanged {
            detail: format!(
                "expected account id {expected:?} but the login is {:?}",
                login.account_id
            ),
        });
    }
    let transport: Arc<dyn Transport> = Arc::new(crate::go_request::GoClient(Arc::new(
        crate::UreqTransport::default(),
    )));
    claim_reset_bound_with(&login, grant_id, confirm, binding, transport)
}

/// Testable core: every request goes through the injected transport.
///
/// # Errors
/// As [`claim_reset`].
pub fn claim_reset_with(
    login: &ClaimLogin,
    grant_id: &str,
    confirm: bool,
    transport: Arc<dyn Transport>,
) -> Result<ClaimOutcome, ClaimError> {
    claim_reset_bound_with(
        login,
        grant_id,
        confirm,
        &ClaimBinding::default(),
        transport,
    )
}

/// Testable core with an explicit confirmation binding (#1599). The account
/// identity is checked before any request; the plan binding after the grant
/// read and before the profile read or claim request.
///
/// # Errors
/// As [`claim_reset_bound`].
pub fn claim_reset_bound_with(
    login: &ClaimLogin,
    grant_id: &str,
    confirm: bool,
    binding: &ClaimBinding,
    transport: Arc<dyn Transport>,
) -> Result<ClaimOutcome, ClaimError> {
    if let Some(expected) = &binding.expect_account_id
        && expected != &login.account_id
    {
        return Err(ClaimError::IdentityChanged {
            detail: format!(
                "expected account id {expected:?} but the login is {:?}",
                login.account_id
            ),
        });
    }
    let scope = ClaimScope { login, transport };
    let plan = scope.read_plan(grant_id)?;
    if confirm {
        check_binding(&plan, binding)?;
        let organization = scope.organization()?;
        scope.send_claim(&organization, &plan)?;
        return Ok(ClaimOutcome::Claimed(plan));
    }
    Ok(ClaimOutcome::DryRun(plan))
}

/// Checks the dry-run expectations against the freshly read plan. Any mismatch
/// is `identity_changed` and nothing is claimed.
fn check_binding(plan: &ClaimPlan, binding: &ClaimBinding) -> Result<(), ClaimError> {
    if let Some(expected) = &binding.expect_account_id
        && plan.account_id.as_deref() != Some(expected.as_str())
    {
        return Err(ClaimError::IdentityChanged {
            detail: format!(
                "plan account id {:?} does not match expected {expected:?}",
                plan.account_id
            ),
        });
    }
    if let Some(expected) = &binding.expect_grant_id
        && &plan.grant_id != expected
    {
        return Err(ClaimError::IdentityChanged {
            detail: format!(
                "expected grant {expected:?} but the login offers {:?}",
                plan.grant_id
            ),
        });
    }
    if let Some(expected) = &binding.expect_clears
        && &plan.clears != expected
    {
        return Err(ClaimError::IdentityChanged {
            detail: format!(
                "expected limit families {:?} but the grant clears {:?}",
                expected, plan.clears
            ),
        });
    }
    if let Some(expected) = &binding.expect_digest {
        let actual = plan.digest();
        if &actual != expected {
            return Err(ClaimError::IdentityChanged {
                detail: format!("expected plan digest {expected:?} but the plan is now {actual:?}"),
            });
        }
    }
    Ok(())
}

struct ClaimScope<'a> {
    login: &'a ClaimLogin,
    transport: Arc<dyn Transport>,
}

impl ClaimScope<'_> {
    fn read_plan(&self, grant_id: &str) -> Result<ClaimPlan, ClaimError> {
        let response = self.get(
            CLAUDE_RESET_GRANTS_URL,
            "reading reset grants",
            GRANTS_TIMEOUT,
        )?;
        let body_json: serde_json::Value =
            serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null);
        let Some(status) = crate::parser::parse_reset_grant_block(&response.body) else {
            return Err(ClaimError::NoGrantBlock);
        };
        if !status.eligible {
            let reason = body_json
                .get("cedar_ember")
                .and_then(|block| block.get("ineligible_reason"))
                .and_then(serde_json::Value::as_str)
                .filter(|reason| !reason.is_empty())
                .map(str::to_owned);
            return Err(ClaimError::Ineligible(reason));
        }
        let available: Vec<String> = status.grants.iter().map(|grant| grant.id.clone()).collect();
        let Some(grant) = status.grants.into_iter().find(|grant| grant.id == grant_id) else {
            return Err(ClaimError::UnknownGrant {
                grant_id: grant_id.to_owned(),
                available,
            });
        };
        if grant.resets_left == 0 {
            return Err(ClaimError::NoResetsLeft(grant.id));
        }
        Ok(ClaimPlan {
            provider: "claude".to_owned(),
            account: self.login.label.clone(),
            account_id: Some(self.login.account_id.clone()),
            grant_id: grant.id,
            resets_left: grant.resets_left,
            clears: grant.clears,
            ends_at: grant.ends_at,
        })
    }

    fn organization(&self) -> Result<String, ClaimError> {
        let response = self.get(
            CLAUDE_PROFILE_URL,
            "reading the Claude profile",
            GRANTS_TIMEOUT,
        )?;
        let profile: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|error| ClaimError::Unreadable(error.to_string()))?;
        profile
            .get("organization")
            .and_then(|organization| organization.get("uuid"))
            .and_then(serde_json::Value::as_str)
            .filter(|uuid| !uuid.is_empty() && !uuid.contains(['/', '?', '#']))
            .map(str::to_owned)
            .ok_or(ClaimError::NoOrganization)
    }

    fn send_claim(&self, organization: &str, plan: &ClaimPlan) -> Result<(), ClaimError> {
        let body = serde_json::to_vec(&serde_json::json!({
            "program": "cedar_ember",
            "grant_id": plan.grant_id,
            "request_id": request_id(),
        }))
        .map_err(|error| ClaimError::Unreadable(error.to_string()))?;
        let request = self.request(
            &format!("{CLAUDE_ORGANIZATIONS_URL}/{organization}/reset_rate_limits"),
            "POST",
            Some(body),
        );
        let response = transport_request(&self.transport, request, CLAIM_TIMEOUT)?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(ClaimError::ClaimRejected {
                status: response.status,
            })
        }
    }

    fn get(
        &self,
        url: &str,
        what: &'static str,
        timeout: Duration,
    ) -> Result<Response, ClaimError> {
        let request = self.request(url, "GET", None);
        let response = transport_request(&self.transport, request, timeout)?;
        if response.status == 200 {
            Ok(response)
        } else {
            Err(ClaimError::Status {
                status: response.status,
                what,
            })
        }
    }

    fn request(&self, url: &str, method: &str, body: Option<Vec<u8>>) -> Request {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_owned(),
            format!("Bearer {}", self.login.token.trim()),
        );
        headers.insert("Accept".to_owned(), "application/json".to_owned());
        headers.insert("anthropic-beta".to_owned(), "oauth-2025-04-20".to_owned());
        headers.insert(
            "User-Agent".to_owned(),
            format!("claude-cli/{CLAUDE_CODE_COMPATIBILITY_VERSION} (external, cli)"),
        );
        if body.is_some() {
            headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        }
        Request {
            header_bytes: BTreeMap::new(),
            provider_id: "claude".to_owned(),
            method: method.to_owned(),
            url: url.to_owned(),
            headers,
            body,
        }
    }
}

fn transport_request(
    transport: &Arc<dyn Transport>,
    request: Request,
    timeout: Duration,
) -> Result<Response, ClaimError> {
    transport
        .request_with_cancel(request, &Cancellation::with_timeout(timeout))
        .map_err(|error| ClaimError::Transport(redact(&error)))
}

/// Transport errors may quote a URL or header; keep them short and never echo a
/// credential-shaped value.
fn redact(value: &str) -> String {
    if value.contains("token")
        || value.contains("secret")
        || value.contains("Bearer")
        || value.contains("Authorization")
    {
        "the reset claim request failed before reaching Claude".to_owned()
    } else {
        format!(
            "the reset claim request failed: {}",
            value.chars().take(200).collect::<String>()
        )
    }
}

/// A fresh idempotency id per attempt: Claude uses it to refuse a duplicated
/// spend.
fn request_id() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_err()
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |value| value.as_nanos());
        let stack = Box::new(0u8);
        let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
        hasher.update(&now.to_le_bytes());
        hasher.update(&std::process::id().to_le_bytes());
        hasher.update(&(std::ptr::from_ref(&*stack) as usize).to_le_bytes());
        bytes.copy_from_slice(&hasher.finish().as_ref()[..16]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}
