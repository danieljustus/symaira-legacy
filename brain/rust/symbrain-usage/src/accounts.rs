//! Account-safe attribution for local Claude and Codex logins (#1000).
//!
//! A usage row always belongs to exactly one credential. When more than one
//! local login exists, or the credential in use cannot be tied to one, the
//! report names each discovered account by a stable, non-secret label and says
//! which one the row reads. Usage of different accounts is never merged: only
//! the account in state `used` contributes to the row's snapshot.
//!
//! Labels are `<provider>-<8 hex of SHA-256(account id)>`, or
//! `claude-keychain-<suffix>` for a Claude Code keychain item whose owner id is
//! not on disk. They never contain a token, an e-mail address or a raw id.
//! The field is emitted only when there is something to disambiguate, so
//! single-login reports keep their frozen shape.
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Keychain service Claude Code stores its default login under.
pub(crate) const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// One discovered local account, without credential material.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRef {
    /// Stable non-secret label, or `unattributed`.
    pub label: String,
    /// Stable non-secret account id (#1600): `<provider>:<source>:<variant>:<16 hex>`.
    /// Absent on default reports so their bytes stay unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Where it was found: `claude_cli`, `claude_cli_keychain`,
    /// `claude_desktop`, `codex_auth_file` or the credential source in use.
    pub source: String,
    /// `used` (this row reads it), `not_read`, `candidate` (may be the owner of
    /// the unattributed credential) or `unattributed`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

pub(crate) fn label(prefix: &str, id: &str) -> String {
    let hash = digest(&SHA256, id.trim().to_lowercase().as_bytes());
    let hex = hash.as_ref()[..4].iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    });
    format!("{prefix}-{hex}")
}

fn hex_digest(value: &str) -> String {
    let hash = digest(&SHA256, value.as_bytes());
    hash.as_ref()[..8]
        .iter()
        .fold(String::with_capacity(16), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

fn segment(value: &str) -> String {
    let cleaned: String = value
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "none".to_owned()
    } else {
        cleaned
    }
}

/// Stable non-secret identity of one discovered login, independent of its
/// display label (#1600). `source` is where the credential lives and `variant`
/// distinguishes personal, organization and hub variants of one provider.
#[must_use]
pub fn stable_account_id(provider: &str, source: &str, variant: &str, key: &str) -> String {
    let provider = segment(provider);
    let source = segment(source);
    let variant = segment(variant);
    let material = format!(
        "{provider}\0{source}\0{variant}\0{}",
        key.trim().to_lowercase()
    );
    format!("{provider}:{source}:{variant}:{}", hex_digest(&material))
}

/// Non-secret organization variant segment: `personal` without an organization
/// id, else `organization-<hash>` so the raw id is never emitted.
#[must_use]
pub fn organization_variant(organization: Option<&str>) -> String {
    match organization
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(organization) => format!(
            "organization-{}",
            &hex_digest(&format!("organization\0{}", organization.to_lowercase()))[..8]
        ),
        None => "personal".to_owned(),
    }
}

/// Whether `value` is a well-formed stable account id accepted by selectors.
#[must_use]
pub fn is_account_id(value: &str) -> bool {
    let segments: Vec<&str> = value.split(':').collect();
    if segments.len() != 4
        || segments[..3].iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    {
        return false;
    }
    segments[3].len() == 16 && segments[3].bytes().all(|b| b.is_ascii_hexdigit())
}

/// What `--accounts` asks for (#1434, #1600): the default single row, every
/// local login, or an explicit list of stable account ids.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AccountSelection {
    /// One row per provider (the default).
    #[default]
    One,
    /// One row per discovered local login.
    All,
    /// Only logins whose stable account ids are listed.
    Ids(Vec<String>),
}

impl AccountSelection {
    /// Parses `one`, `all` or a comma-separated list of stable account ids.
    /// Performs no I/O, so invalid values fail before credential discovery.
    ///
    /// # Errors
    /// Returns the message for an invalid value or malformed account id.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "one" => Ok(Self::One),
            "all" => Ok(Self::All),
            _ => {
                let mut ids = Vec::new();
                for part in value.split(',') {
                    let part = part.trim();
                    if !is_account_id(part) {
                        return Err(format!("invalid account id {part:?}"));
                    }
                    if !ids.iter().any(|id| id == part) {
                        ids.push(part.to_owned());
                    }
                }
                if ids.is_empty() {
                    return Err("account list is empty".into());
                }
                Ok(Self::Ids(ids))
            }
        }
    }

    /// Listed ids when this selection is an explicit list.
    #[must_use]
    pub fn ids(&self) -> Option<&[String]> {
        match self {
            Self::Ids(ids) => Some(ids),
            Self::One | Self::All => None,
        }
    }

    /// Whether this selection keeps the default single-row report.
    #[must_use]
    pub fn is_one(&self) -> bool {
        matches!(self, Self::One)
    }
}

/// Everything read-only discovery learned about Claude; no credential values.
#[derive(Debug, Default)]
pub(crate) struct ClaudeScan {
    pub oauth_source: Option<String>,
    pub admin_key: bool,
    /// Keychain service the OAuth token was read from.
    pub keychain_service: Option<String>,
    /// Claude Code keychain service names (attributes only).
    pub keychain_services: Vec<String>,
    /// `CLAUDE_CONFIG_DIR` points the CLI at a login this reader does not read.
    pub custom_config_dir: bool,
    pub cli_account_id: Option<String>,
    pub desktop_account_id: Option<String>,
}

/// Everything read-only discovery learned about Codex; no credential values.
/// Single Codex home only: the active `CODEX_HOME` or the default `~/.codex`;
/// further Codex logins are deliberately not discovered (#1000).
#[derive(Debug, Default)]
pub(crate) struct CodexScan {
    pub token_source: Option<String>,
    pub file_account_id: Option<String>,
}

fn entry(label: &str, source: &str, state: &str) -> AccountRef {
    AccountRef {
        label: label.into(),
        account_id: None,
        source: source.into(),
        state: state.into(),
        detail: None,
    }
}

/// Marks `used` among `found`, the rest `not_read`; an unattributed credential
/// is listed first and every discovered account becomes a `candidate`.
fn finish(found: Vec<AccountRef>, used: Result<String, (String, &str)>) -> Vec<AccountRef> {
    match used {
        Ok(used) => found
            .into_iter()
            .map(|mut a| {
                a.state = if a.label == used { "used" } else { "not_read" }.into();
                a
            })
            .collect(),
        Err((source, why)) => {
            let mut head = entry("unattributed", &source, "unattributed");
            head.detail = Some(why.into());
            let mut out = vec![head];
            out.extend(found.into_iter().map(|mut a| {
                a.state = "candidate".into();
                a
            }));
            out
        }
    }
}

fn push(found: &mut Vec<AccountRef>, label: &str, source: &str) {
    if !found.iter().any(|a| a.label == label) {
        found.push(entry(label, source, "not_read"));
    }
}

pub(crate) fn claude_accounts(scan: &ClaudeScan) -> Vec<AccountRef> {
    let source = scan.oauth_source.as_deref();
    if source.is_none() && !scan.admin_key {
        return Vec::new();
    }
    let default = scan.cli_account_id.as_deref().map(|id| label("claude", id));
    let mut found = Vec::new();
    if let Some(default) = &default {
        push(&mut found, default, "claude_cli");
    }
    let suffix_label = |service: &str| {
        service
            .strip_prefix(&format!("{CLAUDE_KEYCHAIN_SERVICE}-"))
            .map(|suffix| format!("claude-keychain-{suffix}"))
    };
    for service in &scan.keychain_services {
        if let Some(label) = suffix_label(service) {
            push(&mut found, &label, "claude_cli_keychain");
        }
    }
    if let Some(id) = &scan.desktop_account_id {
        push(&mut found, &label("claude", id), "claude_desktop");
    }
    let used = if scan.admin_key {
        Err("an Admin API key is tried before the OAuth login")
    } else if scan.custom_config_dir {
        Err("CLAUDE_CONFIG_DIR selects a login that is not read here")
    } else {
        match (source, scan.keychain_service.as_deref()) {
            (Some("file"), _) | (Some("keychain"), Some(CLAUDE_KEYCHAIN_SERVICE)) => {
                default.ok_or("~/.claude.json carries no account id")
            }
            (Some("keychain"), Some(service)) => {
                suffix_label(service).ok_or("unknown keychain service")
            }
            (Some("keychain"), None) => Err("keychain item could not be identified"),
            _ => Err("token comes from the environment or a vault reference"),
        }
    };
    let used = match used {
        Ok(label) => {
            push(&mut found, &label, "claude_cli_keychain");
            Ok(label)
        }
        Err(why) => Err((source.unwrap_or("api_key").to_owned(), why)),
    };
    // One account and a clear owner: nothing to disambiguate.
    if (found.len() < 2 && used.is_ok()) || found.is_empty() {
        return Vec::new();
    }
    finish(found, used)
}

pub(crate) fn codex_accounts(scan: &CodexScan) -> Vec<AccountRef> {
    let Some(source) = scan.token_source.as_deref() else {
        return Vec::new();
    };
    let file = scan.file_account_id.as_deref().map(|id| label("codex", id));
    // With a single file login and a token read from it there is no ambiguity.
    let (Some(file), true) = (file, source != "file") else {
        return Vec::new();
    };
    let found = vec![entry(&file, "codex_auth_file", "not_read")];
    finish(
        found,
        Err((
            source.to_owned(),
            "token comes from the environment or a vault reference",
        )),
    )
}

#[cfg(test)]
#[path = "accounts_tests.rs"]
mod tests;
