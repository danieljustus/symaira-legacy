// Typed Claude file decoding, preserving Go map merging and scalar nulls.
fn claude_file_token() -> Option<String> {
    claude_file_token_in(&home().join(".claude/.credentials.json"))
}

fn claude_accounts(contents: &[u8]) -> Option<std::collections::BTreeMap<String, String>> {
    let text = go_json_compatible_text(contents);
    if !go_json_credential_limits(&text, false) {
        return None;
    }
    let root: CredentialFields = serde_json::from_str(&text).ok()?;
    let mut accounts = std::collections::BTreeMap::new();
    for (name, value) in root.0 {
        if !go_json_field_matches(&name, "oauthAccount") {
            continue;
        }
        if value.get() == "null" {
            accounts.clear();
            continue;
        }
        let entries: CredentialFields = serde_json::from_str(value.get()).ok()?;
        for (account, value) in entries.0 {
            // Go allocates a fresh map value for each entry, while repeated
            // root objects merge into the existing map. A null entry resets
            // its value, but null accessToken leaves its scalar unchanged.
            let fields: CredentialFields = serde_json::from_str(value.get()).ok()?;
            let mut token = String::new();
            for (name, value) in fields.0 {
                if go_json_field_matches(&name, "accessToken") && value.get() != "null" {
                    token = serde_json::from_str(value.get()).ok()?;
                }
            }
            accounts.insert(account, token);
        }
    }
    Some(accounts)
}

/// The token of exactly one `oauthAccount` entry, parsed without deserializing
/// the token values of any other entry (#1600).
fn claude_account_token(contents: &[u8], key: &str) -> Option<String> {
    let text = go_json_compatible_text(contents);
    if !go_json_credential_limits(&text, false) {
        return None;
    }
    let root: CredentialFields = serde_json::from_str(&text).ok()?;
    let mut selected: Option<String> = None;
    for (name, value) in root.0 {
        if !go_json_field_matches(&name, "oauthAccount") {
            continue;
        }
        if value.get() == "null" {
            selected = None;
            continue;
        }
        let entries: CredentialFields = serde_json::from_str(value.get()).ok()?;
        for (account, value) in entries.0 {
            if account != key {
                continue;
            }
            let fields: CredentialFields = serde_json::from_str(value.get()).ok()?;
            let mut token = String::new();
            for (name, value) in fields.0 {
                if go_json_field_matches(&name, "accessToken") && value.get() != "null" {
                    token = serde_json::from_str(value.get()).ok()?;
                }
            }
            selected = Some(token);
        }
    }
    selected
}

/// Account keys and non-secret organization variants of `.credentials.json`,
/// parsed without deserializing any token value (#1600).
fn claude_account_metadata(
    contents: &[u8],
) -> Option<std::collections::BTreeMap<String, Option<String>>> {
    let text = go_json_compatible_text(contents);
    if !go_json_credential_limits(&text, false) {
        return None;
    }
    let root: CredentialFields = serde_json::from_str(&text).ok()?;
    let mut accounts = std::collections::BTreeMap::new();
    for (name, value) in root.0 {
        if !go_json_field_matches(&name, "oauthAccount") {
            continue;
        }
        if value.get() == "null" {
            accounts.clear();
            continue;
        }
        let entries: CredentialFields = serde_json::from_str(value.get()).ok()?;
        for (account, value) in entries.0 {
            let fields: CredentialFields = serde_json::from_str(value.get()).ok()?;
            let mut organization = None;
            for (name, value) in fields.0 {
                if value.get() == "null" {
                    continue;
                }
                if ["organizationUuid", "organization_uuid", "organization"]
                    .iter()
                    .any(|field| go_json_field_matches(&name, field))
                    && let Ok(found) = serde_json::from_str::<String>(value.get())
                {
                    organization = Some(found);
                }
            }
            accounts.insert(account, organization);
        }
    }
    Some(accounts)
}

fn claude_file_token_in(path: &Path) -> Option<String> {
    let accounts = claude_accounts(&read_provider_credentials(path)?)?;
    claude_selected_token(&accounts)
}

// Go prefers a nonempty `default` account, then takes whichever nonempty token
// its unordered map iteration yields first. Any nonempty token is therefore a
// Go-possible outcome; the sorted map makes the native choice deterministic.
fn claude_selected_token(accounts: &std::collections::BTreeMap<String, String>) -> Option<String> {
    accounts
        .get("default")
        .filter(|token| !token.is_empty())
        .or_else(|| accounts.values().find(|token| !token.is_empty()))
        .cloned()
}
