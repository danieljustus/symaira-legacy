//! Parsing for `symbrain usage` and its `claim-reset` sub-usage.
//!
//! Everything here is credential-free: an invocation is classified before any
//! credential admission, process or read.
use std::ffi::OsString;

use symbrain_usage::{AccountSelection, ClaimBinding, ProviderSelection};

/// A Usage invocation classified before any credential admission or reads.
pub(crate) enum Invocation {
    Report {
        selection: ProviderSelection,
        accounts: AccountSelection,
    },
    Claim {
        provider: String,
        grant_id: String,
        confirm: bool,
        binding: ClaimBinding,
    },
    ClaimHelp,
    ClaimUsage,
    ClaimMissingValue(Vec<u8>),
    SelectionError(String),
    MissingProviders,
    MissingAccounts,
    BadAccounts,
    Help,
    BadSyntax(Vec<u8>),
    UndefinedFlag(Vec<u8>),
    Unexpected(OsString),
}

pub(super) fn classify(args: &[OsString]) -> Invocation {
    let args = crate::normalize_flags(args);
    if let Some(first) = args.first()
        && first.as_encoded_bytes() == b"claim-reset"
    {
        return classify_claim(&args[1..]);
    }
    let selection = ProviderSelection::default();
    let mut selector = None;
    let mut accounts = AccountSelection::One;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            return args.get(index + 1).map_or_else(
                || selected_invocation(selector, accounts, selection),
                |arg| Invocation::Unexpected(arg.clone()),
            );
        }
        if bytes.len() < 2 || !bytes.starts_with(b"-") {
            return Invocation::Unexpected(arg.clone());
        }
        let name = &bytes[if bytes[1] == b'-' { 2 } else { 1 }..];
        if name.is_empty() || matches!(name[0], b'-' | b'=') {
            return Invocation::BadSyntax(bytes.to_vec());
        }
        let mut parts = name.splitn(2, |byte| *byte == b'=');
        let name = parts.next().unwrap_or_default();
        if matches!(name, b"h" | b"help") {
            return Invocation::Help;
        }
        if name != b"providers" && name != b"accounts" {
            return Invocation::UndefinedFlag(name.to_vec());
        }
        let value = if let Some(value) = parts.next() {
            value
        } else {
            index += 1;
            let Some(value) = args.get(index) else {
                return if name == b"providers" {
                    Invocation::MissingProviders
                } else {
                    Invocation::MissingAccounts
                };
            };
            value.as_encoded_bytes()
        };
        if name == b"providers" {
            selector = Some(String::from_utf8_lossy(value).into_owned());
        } else {
            accounts = match AccountSelection::parse(&String::from_utf8_lossy(value)) {
                Ok(accounts) => accounts,
                Err(_) => return Invocation::BadAccounts,
            };
        }
        index += 1;
    }
    // Match FlagSet: the final repeated flag wins, then validate all IDs.
    selected_invocation(selector, accounts, selection)
}

/// `claim-reset <provider> <grant-id> [--confirm] [binding flags]`: positionals
/// in order, flags anywhere. Nothing is resolved here.
fn classify_claim(args: &[OsString]) -> Invocation {
    let mut positionals: Vec<String> = Vec::new();
    let mut confirm = false;
    let mut binding = ClaimBinding::default();
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            index += 1;
            continue;
        }
        if bytes.len() > 1 && bytes.starts_with(b"-") {
            let name_bytes = &bytes[if bytes[1] == b'-' { 2 } else { 1 }..];
            let mut parts = name_bytes.splitn(2, |byte| *byte == b'=');
            let name = parts.next().unwrap_or_default();
            let inline = parts.next();
            if matches!(name, b"h" | b"help") {
                return Invocation::ClaimHelp;
            }
            if name == b"confirm" {
                confirm = true;
                index += 1;
                continue;
            }
            if !claim_flag_takes_value(name) {
                return Invocation::UndefinedFlag(name.to_vec());
            }
            let value = if let Some(value) = inline {
                Some(String::from_utf8_lossy(value).into_owned())
            } else {
                index += 1;
                args.get(index)
                    .map(|value| String::from_utf8_lossy(value.as_encoded_bytes()).into_owned())
            };
            let Some(value) = value else {
                return Invocation::ClaimMissingValue(name.to_vec());
            };
            apply_claim_binding(name, &value, &mut binding);
            index += 1;
            continue;
        }
        if positionals.len() == 2 {
            return Invocation::Unexpected(arg.clone());
        }
        positionals.push(String::from_utf8_lossy(bytes).into_owned());
        index += 1;
    }
    if positionals.len() != 2 {
        return Invocation::ClaimUsage;
    }
    let grant_id = positionals.pop().unwrap_or_default();
    let provider = positionals.pop().unwrap_or_default();
    Invocation::Claim {
        provider,
        grant_id,
        confirm,
        binding,
    }
}

/// Flags that consume a value after `claim-reset`.
fn claim_flag_takes_value(name: &[u8]) -> bool {
    matches!(
        name,
        b"account"
            | b"login"
            | b"account-selector"
            | b"account-id"
            | b"expect-account"
            | b"expect-account-id"
            | b"expect-grant"
            | b"expect-grant-id"
            | b"grant"
            | b"grant-id"
            | b"expect-clears"
            | b"expect-limits"
            | b"expect-limit-families"
            | b"clears"
            | b"limits"
            | b"limit-families"
            | b"expect-digest"
            | b"digest"
            | b"plan-digest"
    )
}

/// Applies one value-taking `claim-reset` flag to `binding`.
fn apply_claim_binding(name: &[u8], value: &str, binding: &mut ClaimBinding) {
    match name {
        b"account" | b"login" | b"account-selector" => {
            if symbrain_usage::is_account_id(value) {
                binding.expect_account_id = Some(value.to_owned());
            }
            binding.account = Some(value.to_owned());
        }
        b"account-id" | b"expect-account" | b"expect-account-id" => {
            binding.expect_account_id = Some(value.to_owned());
            if name == b"account-id" || name == b"expect-account" {
                binding.account.get_or_insert_with(|| value.to_owned());
            }
        }
        b"expect-grant" | b"expect-grant-id" | b"grant" | b"grant-id" => {
            binding.expect_grant_id = Some(value.to_owned());
        }
        b"expect-clears"
        | b"expect-limits"
        | b"expect-limit-families"
        | b"clears"
        | b"limits"
        | b"limit-families" => {
            binding.expect_clears = Some(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned)
                    .collect(),
            );
        }
        b"expect-digest" | b"digest" | b"plan-digest" => {
            binding.expect_digest = Some(value.to_owned());
        }
        _ => {}
    }
}

fn selected_invocation(
    selector: Option<String>,
    accounts: AccountSelection,
    default: ProviderSelection,
) -> Invocation {
    let selection = match selector {
        None => default,
        Some(value) => match ProviderSelection::parse(&value) {
            Ok(selection) => selection,
            Err(error) => return Invocation::SelectionError(error),
        },
    };
    Invocation::Report {
        selection,
        accounts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn claim_reset_parses_positionals_and_flags() {
        match classify(&args(&["claim-reset", "claude", "g1"])) {
            Invocation::Claim {
                provider,
                grant_id,
                confirm,
                binding,
            } => {
                assert_eq!(provider, "claude");
                assert_eq!(grant_id, "g1");
                assert!(!confirm);
                assert!(binding.is_unbound());
            }
            _ => panic!("expected a claim invocation"),
        }
        assert!(matches!(
            classify(&args(&["claim-reset", "claude", "g1", "--confirm"])),
            Invocation::Claim { confirm: true, .. }
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "claude", "--confirm", "g1"])),
            Invocation::Claim { confirm: true, .. }
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "--help"])),
            Invocation::ClaimHelp
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "claude"])),
            Invocation::ClaimUsage
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "claude", "g1", "extra"])),
            Invocation::Unexpected(_)
        ));
        match classify(&args(&["claim-reset", "claude", "g1", "--bogus"])) {
            Invocation::UndefinedFlag(name) => assert_eq!(name, b"bogus"),
            _ => panic!("expected an undefined flag"),
        }
        let account_id = symbrain_usage::stable_account_id("claude", "file", "personal", "id");
        match classify(&args(&[
            "claim-reset",
            "claude",
            "g1",
            "--confirm",
            "--account",
            &account_id,
            "--expect-grant=g1",
            "--expect-clears",
            "five_hour,seven_day",
            "--expect-digest",
            "abcd",
        ])) {
            Invocation::Claim {
                confirm: true,
                binding,
                ..
            } => {
                assert_eq!(binding.account.as_deref(), Some(account_id.as_str()));
                assert_eq!(
                    binding.expect_account_id.as_deref(),
                    Some(account_id.as_str())
                );
                assert_eq!(binding.expect_grant_id.as_deref(), Some("g1"));
                assert_eq!(
                    binding.expect_clears.as_deref(),
                    Some(["five_hour".to_owned(), "seven_day".to_owned()].as_slice())
                );
                assert_eq!(binding.expect_digest.as_deref(), Some("abcd"));
            }
            _ => panic!("expected a bound claim invocation"),
        }
        assert!(matches!(
            classify(&args(&["claim-reset", "claude", "g1", "--account"])),
            Invocation::ClaimMissingValue(_)
        ));
    }

    #[test]
    fn accounts_accepts_one_all_and_an_id_list_and_rejects_the_rest() {
        assert!(matches!(
            classify(&args(&["--accounts", "all"])),
            Invocation::Report {
                accounts: AccountSelection::All,
                ..
            }
        ));
        assert!(matches!(
            classify(&args(&["--accounts=one"])),
            Invocation::Report {
                accounts: AccountSelection::One,
                ..
            }
        ));
        assert!(matches!(
            classify(&args(&["--accounts"])),
            Invocation::MissingAccounts
        ));
        assert!(matches!(
            classify(&args(&["--accounts", "many"])),
            Invocation::BadAccounts
        ));
        assert!(matches!(
            classify(&args(&["--accounts", "all", "--providers", "codex"])),
            Invocation::Report {
                accounts: AccountSelection::All,
                ..
            }
        ));
        let first = symbrain_usage::stable_account_id("claude", "file", "personal", "a");
        let second = symbrain_usage::stable_account_id("claude", "keychain", "personal", "b");
        let list = format!("{first},{second}");
        match classify(&args(&["--accounts", &list])) {
            Invocation::Report {
                accounts: AccountSelection::Ids(ids),
                ..
            } => assert_eq!(ids, vec![first.clone(), second]),
            _ => panic!("expected an account id list"),
        }
        let bad = format!("{first},");
        assert!(matches!(
            classify(&args(&["--accounts", &bad])),
            Invocation::BadAccounts
        ));
    }
}
