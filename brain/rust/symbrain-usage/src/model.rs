use symbrain_core::go_time;
use time::OffsetDateTime;

use serde::{Deserialize, Serialize};

use crate::{REPORT_SCHEMA_VERSION, providers::Provider};

/// Credential resolution state exposed without credential values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    pub status: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Stable schema-v1 usage report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub providers: Vec<ProviderUsage>,
}

impl Report {
    pub(crate) fn new() -> Self {
        Self {
            schema_version: REPORT_SCHEMA_VERSION,
            providers: Vec::new(),
        }
    }
}

/// One provider's auth state and optional read result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ProviderUsage {
    pub id: String,
    pub display_name: String,
    pub configured: bool,
    pub auth_status: AuthStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<crate::LocalHistory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<UsageSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Seconds a rate-limited provider asked to wait, when it answered 429 with
    /// a parseable `Retry-After` header (#1432). The machine-readable twin of
    /// the text already carried in `error`; only populated when the caller
    /// enables it, so recorded reports stay byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
    /// Non-secret login label when the report holds one row per local account
    /// (#1434). Absent in every single-row report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// Local accounts behind this row; emitted only when more than one login
    /// exists or the credential in use cannot be tied to one (#1000).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<crate::AccountRef>,
}

impl ProviderUsage {
    /// Stable account id of this per-login row (#1600), taken from its account
    /// entry. Absent on single-row reports.
    #[must_use]
    pub fn account_id(&self) -> Option<&str> {
        self.accounts
            .iter()
            .find_map(|account| account.account_id.as_deref())
    }

    pub(crate) fn from_provider(provider: &Provider) -> Self {
        // Match Go's report boundary: explicit reference failures represent
        // configured intent, but must never enter a provider's fetch chain.
        let resolution_failed = provider
            .auth_status
            .detail
            .starts_with("credential resolution failed: ");
        Self {
            id: provider.id.clone(),
            display_name: provider.display_name.clone(),
            configured: provider.configured || resolution_failed,
            auth_status: provider.auth_status.clone(),
            history: None,
            snapshot: None,
            error: resolution_failed.then(|| provider.auth_status.detail.clone()),
            retry_after_seconds: None,
            account_label: provider.account_label.clone(),
            accounts: provider.accounts.clone(),
        }
    }
}

impl Serialize for ProviderUsage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let account_id = self.account_id();
        let len = 4
            + usize::from(self.history.is_some())
            + usize::from(self.snapshot.is_some())
            + usize::from(self.error.is_some())
            + usize::from(self.retry_after_seconds.is_some())
            + usize::from(self.account_label.is_some())
            + usize::from(account_id.is_some())
            + usize::from(!self.accounts.is_empty());
        let mut state = serializer.serialize_struct("ProviderUsage", len)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("display_name", &self.display_name)?;
        state.serialize_field("configured", &self.configured)?;
        state.serialize_field("auth_status", &self.auth_status)?;
        if let Some(history) = &self.history {
            state.serialize_field("history", history)?;
        }
        if let Some(snapshot) = &self.snapshot {
            state.serialize_field("snapshot", snapshot)?;
        }
        if let Some(error) = &self.error {
            state.serialize_field("error", error)?;
        }
        if let Some(retry_after_seconds) = &self.retry_after_seconds {
            state.serialize_field("retry_after_seconds", retry_after_seconds)?;
        }
        if let Some(account_label) = &self.account_label {
            state.serialize_field("account_label", account_label)?;
        }
        if let Some(account_id) = account_id {
            state.serialize_field("account_id", account_id)?;
        }
        if !self.accounts.is_empty() {
            state.serialize_field("accounts", &self.accounts)?;
        }
        state.end()
    }
}

/// Normalized read from one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub provider_id: String,
    pub meters: Vec<UsageMeter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(with = "go_time::serde_rfc3339")]
    pub fetched_at: OffsetDateTime,
    pub source: String,
    /// Subscription plan label (for example `Max 5x`), taken from the already
    /// resolved login rather than from an extra request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Read-only reset-grant status; absent unless the response carried a
    /// complete, well-formed block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_grants: Option<crate::ResetGrantStatus>,
    /// Copilot seats billed to an organization: what the organization billing
    /// lookup returned (#1001). Absent for personal seats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_billing: Option<crate::OrgBilling>,
}

/// One normalized quota or balance meter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageMeter {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<String>,
    pub unit: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "go_time::serde_rfc3339_option"
    )]
    pub resets_at: Option<OffsetDateTime>,
}

impl Default for UsageSnapshot {
    fn default() -> Self {
        Self {
            provider_id: String::new(),
            meters: Vec::new(),
            balance: None,
            currency: None,
            // The previous clock type defaulted to the Unix epoch.
            fetched_at: time::OffsetDateTime::UNIX_EPOCH,
            source: String::new(),
            plan: None,
            reset_grants: None,
            org_billing: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{UsageMeter, UsageSnapshot};
    use symbrain_core::go_time;

    #[test]
    fn report_timestamps_trim_fractional_zeroes_like_go_rfc3339nano() {
        let timestamp =
            go_time::parse_flexible("2026-01-09T15:23:13.716839300Z").expect("valid timestamp");
        let snapshot = UsageSnapshot {
            fetched_at: timestamp,
            ..UsageSnapshot::default()
        };
        let meter = UsageMeter {
            resets_at: Some(timestamp),
            ..UsageMeter::default()
        };
        let snapshot_json = serde_json::to_value(snapshot).expect("serialize snapshot");
        let meter_json = serde_json::to_value(meter).expect("serialize meter");
        assert_eq!(snapshot_json["fetched_at"], "2026-01-09T15:23:13.7168393Z");
        assert_eq!(meter_json["resets_at"], "2026-01-09T15:23:13.7168393Z");
        let offset = go_time::parse_flexible("2026-01-09T17:53:13.716839300+02:30")
            .expect("valid offset timestamp");
        let offset_meter = UsageMeter {
            resets_at: Some(offset),
            ..UsageMeter::default()
        };
        assert_eq!(
            serde_json::to_value(offset_meter).expect("serialize offset meter")["resets_at"],
            "2026-01-09T17:53:13.7168393+02:30"
        );
        let decoded: UsageSnapshot =
            serde_json::from_value(snapshot_json).expect("deserialize snapshot");
        assert_eq!(decoded.fetched_at, timestamp);
        let missing_reset: UsageMeter = serde_json::from_value(serde_json::json!({
            "label": "window",
            "unit": "requests"
        }))
        .expect("missing optional reset remains accepted");
        assert_eq!(missing_reset.resets_at, None);
    }
}
