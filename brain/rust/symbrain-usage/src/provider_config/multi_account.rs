// Multi-account discovery and per-login rows, opt-in only (#1434, #1600).
//
// The default report keeps one row per provider and names the login it read in
// the `accounts` list. `--accounts all` instead reports every local login of a
// provider as its own row: the login is read with its own credential, never
// merged with another login's usage, and identified by the same non-secret
// label the single-row report already uses plus a stable account id that is
// independent of the display label. Credentials stay in memory and are never
// serialized, logged or echoed.

/// One discovered local login and the credential it was found with.
#[derive(Clone)]
pub(crate) struct LocalLogin {
    pub(crate) label: String,
    pub(crate) account_id: String,
    pub(crate) source: String,
    pub(crate) token: String,
    pub(crate) expires_at: Option<SystemTime>,
    pub(crate) plan: Option<String>,
}

/// Metadata of a candidate local login. Reading its token is deferred until the
/// login is selected, so unselected logins never touch their credential store.
pub(crate) struct LocalLoginCandidate {
    pub(crate) label: String,
    pub(crate) account_id: String,
    pub(crate) source: String,
    pub(crate) plan: Option<String>,
    kind: LocalLoginKind,
}

enum LocalLoginKind {
    File { key: String },
    // Only the macOS keychain scan builds this variant.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Keychain { service: String },
}

fn remember(
    logins: &mut Vec<LocalLogin>,
    tokens: &mut Vec<String>,
    login: LocalLogin,
) {
    // The same login can be reachable twice (the CLI file and the keychain item
    // that mirrors it). Report it once, and never merge two logins into a row.
    if login.token.is_empty()
        || tokens.iter().any(|token| token == &login.token)
        || logins.iter().any(|existing| existing.label == login.label)
    {
        return;
    }
    tokens.push(login.token.clone());
    logins.push(login);
}

fn default_label(default_id: Option<&str>) -> String {
    default_id.map_or_else(
        || "unattributed".to_owned(),
        |id| crate::accounts::label("claude", id),
    )
}

#[cfg(target_os = "macos")]
fn read_keychain_service(service: &str) -> Option<(String, Option<SystemTime>)> {
    claude_keychain_service_credential(service)
}

#[cfg(not(target_os = "macos"))]
fn read_keychain_service(_: &str) -> Option<(String, Option<SystemTime>)> {
    None
}

impl LocalLoginCandidate {
    /// Reads the credential of this one candidate. Returns `None` when the
    /// credential is gone or empty (a login removed since the metadata scan).
    fn into_login(self) -> Option<LocalLogin> {
        let (token, expires_at, plan) = match self.kind {
            LocalLoginKind::File { key } => {
                let contents = read_provider_credentials(&home().join(".claude/.credentials.json"))?;
                let token = claude_account_token(&contents, &key)?;
                (token, None, self.plan)
            }
            LocalLoginKind::Keychain { service } => {
                let (token, expires_at) = read_keychain_service(&service)?;
                (token, expires_at, take_claude_keychain_plan())
            }
        };
        if token.is_empty() {
            return None;
        }
        Some(LocalLogin {
            label: self.label,
            account_id: self.account_id,
            source: self.source,
            token,
            expires_at,
            plan,
        })
    }
}

/// Metadata for every Claude local login on this machine: file entries first,
/// then keychain items in stable service order. No token is read here; the
/// credential file is only inspected for account keys, and the keychain is
/// listed for service names only. `want_file`/`want_keychain` skip a source
/// entirely when no selected account id can name a login from it (#1600).
fn claude_login_candidates_for(want_file: bool, want_keychain: bool) -> Vec<LocalLoginCandidate> {
    let home = home();
    let identity = claude_cli_account_identity(&home);
    let default_id = identity.as_ref().map(|identity| identity.id.clone());
    let default_org = identity
        .as_ref()
        .and_then(|identity| identity.organization.clone());
    let default_variant =
        crate::accounts::organization_variant(default_org.as_deref());
    let mut candidates: Vec<LocalLoginCandidate> = Vec::new();
    if want_file
        && let Some(contents) = read_provider_credentials(&home.join(".claude/.credentials.json"))
    {
        let plan = claude_plan_from_credentials(&contents);
        if let Some(accounts) = claude_account_metadata(&contents) {
            for (key, organization) in accounts {
                let (label, key_material, variant) = if key == "default" {
                    (
                        default_label(default_id.as_deref()),
                        default_id.clone().unwrap_or_else(|| "default".to_owned()),
                        default_variant.clone(),
                    )
                } else {
                    (
                        crate::accounts::label("claude", &key),
                        key.clone(),
                        crate::accounts::organization_variant(organization.as_deref()),
                    )
                };
                candidates.push(LocalLoginCandidate {
                    label,
                    account_id: crate::accounts::stable_account_id(
                        "claude",
                        "file",
                        &variant,
                        &key_material,
                    ),
                    source: "file".into(),
                    plan: plan.clone(),
                    kind: LocalLoginKind::File { key },
                });
            }
        }
    }
    #[cfg(target_os = "macos")]
    if want_keychain {
        let mut services = claude_keychain_service_names();
        if services.is_empty() {
            // The listing only names suffixed items; the bare item is still
            // worth one attempt, exactly as the single-row reader does.
            services.push(CLAUDE_KEYCHAIN_SERVICE.to_owned());
        }
        for service in services {
            let (label, key_material, variant) = if service == CLAUDE_KEYCHAIN_SERVICE {
                (
                    default_label(default_id.as_deref()),
                    default_id.clone().unwrap_or_else(|| service.clone()),
                    default_variant.clone(),
                )
            } else {
                let suffix = service
                    .strip_prefix(&format!("{CLAUDE_KEYCHAIN_SERVICE}-"))
                    .unwrap_or(&service)
                    .to_owned();
                (
                    format!("claude-keychain-{suffix}"),
                    suffix,
                    "personal".to_owned(),
                )
            };
            candidates.push(LocalLoginCandidate {
                label,
                account_id: crate::accounts::stable_account_id(
                    "claude",
                    "keychain",
                    &variant,
                    &key_material,
                ),
                source: "keychain".into(),
                plan: None,
                kind: LocalLoginKind::Keychain { service },
            });
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = want_keychain;
    candidates
}

/// Stable account id sources among `ids` that name a Claude login.
fn login_sources_for_ids(ids: &[String]) -> (bool, bool) {
    let mut file = false;
    let mut keychain = false;
    for id in ids {
        let mut parts = id.split(':');
        if parts.next() != Some("claude") {
            continue;
        }
        match parts.next() {
            Some("file") => file = true,
            Some("keychain") => keychain = true,
            _ => {}
        }
    }
    (file, keychain)
}

/// Metadata for every Claude local login on this machine.
pub(crate) fn claude_login_candidates() -> Vec<LocalLoginCandidate> {
    claude_login_candidates_for(true, true)
}

fn logins_from_candidates(candidates: Vec<LocalLoginCandidate>) -> Vec<LocalLogin> {
    let mut logins = Vec::new();
    let mut tokens: Vec<String> = Vec::new();
    for candidate in candidates {
        if let Some(login) = candidate.into_login() {
            remember(&mut logins, &mut tokens, login);
        }
    }
    logins
}

/// Every Claude login on this machine, default login first, then the keychain
/// items in stable service order. On other platforms only the CLI file logins
/// are discovered; the keychain is macOS-only.
pub(crate) fn claude_local_logins() -> Vec<LocalLogin> {
    logins_from_candidates(claude_login_candidates())
}

/// Only the login candidates whose stable account ids are listed. Metadata of
/// unlisted sources is not even discovered and unlisted logins never turn into
/// credential reads.
pub(crate) fn claude_local_logins_for_ids(ids: &[String]) -> Vec<LocalLogin> {
    let (want_file, want_keychain) = login_sources_for_ids(ids);
    let selected = claude_login_candidates_for(want_file, want_keychain)
        .into_iter()
        .filter(|candidate| ids.iter().any(|id| id == &candidate.account_id))
        .collect();
    logins_from_candidates(selected)
}

/// Candidate metadata for the one login named by `selector` (display label or
/// stable account id). The selected login is the only one whose credential is
/// read, so a non-default login can be addressed without touching the default.
pub(crate) fn claude_claim_login_selected(
    selector: Option<&str>,
) -> Option<crate::reset_claim::ClaimLogin> {
    if let Some(selector) = selector {
        let (want_file, want_keychain) = if crate::accounts::is_account_id(selector) {
            let mut parts = selector.split(':');
            let provider = parts.next();
            let source = parts.next();
            if provider != Some("claude") {
                return None;
            }
            match source {
                Some("file") => (true, false),
                Some("keychain") => (false, true),
                _ => (false, false),
            }
        } else {
            (true, true)
        };
        for candidate in claude_login_candidates_for(want_file, want_keychain)
            .into_iter()
            .filter(|candidate| candidate.account_id == selector || candidate.label == selector)
        {
            if let Some(login) = candidate.into_login() {
                return Some(crate::reset_claim::ClaimLogin {
                    label: login.label,
                    account_id: login.account_id,
                    token: login.token,
                });
            }
        }
        return None;
    }
    let provider = claude();
    let token = provider
        .credentials
        .iter()
        .find(|(source, _)| source == "oauth")
        .map(|(_, token)| token.clone())?;
    let label = provider
        .accounts
        .iter()
        .find(|account| account.state == "used")
        .map(|account| account.label.clone())
        .or_else(|| {
            claude_cli_account_id(&home()).map(|id| crate::accounts::label("claude", &id))
        })
        .unwrap_or_else(|| "unattributed".to_owned());
    let source = provider
        .auth_status
        .source
        .clone()
        .unwrap_or_else(|| "api_key".to_owned());
    let identity = claude_cli_account_identity(&home());
    let org = identity
        .as_ref()
        .and_then(|identity| identity.organization.clone());
    let variant = crate::accounts::organization_variant(org.as_deref());
    let candidates = claude_login_candidates();
    let account_id = candidates
        .iter()
        .find(|candidate| candidate.label == label && candidate.source == source)
        .or_else(|| candidates.iter().find(|candidate| candidate.label == label))
        .map_or_else(
            || crate::accounts::stable_account_id("claude", &source, &variant, &label),
            |candidate| candidate.account_id.clone(),
        );
    Some(crate::reset_claim::ClaimLogin {
        label,
        account_id,
        token,
    })
}

/// One configured provider per discovered login, in discovery order.
pub(crate) fn claude_providers_from_logins(logins: &[LocalLogin]) -> Vec<Provider> {
    logins
        .iter()
        .map(|login| {
            let mut provider = claude_from_resolved(
                None,
                None,
                Some((login.source.clone(), login.token.clone())),
                None,
                login.expires_at,
            );
            provider.plan.clone_from(&login.plan);
            provider.account_label = Some(login.label.clone());
            provider.account_id = Some(login.account_id.clone());
            provider.accounts = vec![crate::AccountRef {
                label: login.label.clone(),
                account_id: Some(login.account_id.clone()),
                source: login.source.clone(),
                state: "used".into(),
                detail: None,
            }];
            provider
        })
        .collect()
}

/// Rows for `base` when the report should hold one row per local login.
///
/// Empty means "keep the single row": nothing extra was discovered, so the
/// default report is already complete. A credential that cannot be tied to a
/// local login (environment or vault reference) stays visible as its own
/// `unattributed` row instead of being dropped.
pub(crate) fn local_login_providers(base: &Provider) -> Vec<Provider> {
    if base.id != "claude" {
        return Vec::new();
    }
    local_login_rows(base, &claude_local_logins())
}

/// Rows for a known login set whose stable account ids are listed. The base
/// unattributed row is not selected by an id list; unlisted logins never
/// become rows.
pub(crate) fn local_login_rows_for_ids(ids: &[String]) -> Vec<Provider> {
    claude_providers_from_logins(&claude_local_logins_for_ids(ids))
}

/// The pure part of [`local_login_providers`]: the rows for a known login set.
pub(crate) fn local_login_rows(base: &Provider, logins: &[LocalLogin]) -> Vec<Provider> {
    let variants = claude_providers_from_logins(logins);
    if variants.is_empty() {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let base_is_local = matches!(
        base.auth_status.source.as_deref(),
        Some("file" | "keychain")
    );
    if base.configured && !base_is_local {
        let mut unattributed = base.clone();
        unattributed.account_label = Some("unattributed".into());
        unattributed.accounts = Vec::new();
        rows.push(unattributed);
    }
    rows.extend(variants);
    rows
}

/// Rows for a known login set restricted to the listed stable account ids.
#[cfg(test)]
pub(crate) fn local_login_rows_matching(
    base: &Provider,
    logins: &[LocalLogin],
    ids: &[String],
) -> Vec<Provider> {
    let selected: Vec<LocalLogin> = logins
        .iter()
        .filter(|login| ids.iter().any(|id| id == &login.account_id))
        .cloned()
        .collect();
    local_login_rows(base, &selected)
}
