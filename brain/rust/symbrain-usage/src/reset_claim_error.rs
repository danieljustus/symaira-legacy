//! Failure texts of a reset-grant claim (#1431): every message names what
//! failed and never carries a credential value.
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimError {
    /// Only Claude reports reset grants today.
    Unsupported {
        provider: String,
    },
    NotSignedIn,
    Transport(String),
    Status {
        status: u16,
        what: &'static str,
    },
    Unreadable(String),
    NoGrantBlock,
    Ineligible(Option<String>),
    UnknownGrant {
        grant_id: String,
        available: Vec<String>,
    },
    NoResetsLeft(String),
    NoOrganization,
    ClaimRejected {
        status: u16,
    },
    /// The confirmed call no longer matches the identity it was confirmed for
    /// (#1599). Nothing was claimed.
    IdentityChanged {
        detail: String,
    },
}

impl fmt::Display for ClaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { provider } => write!(
                f,
                "reset grants are only reported for claude, not {provider:?}"
            ),
            Self::NotSignedIn => write!(
                f,
                "no Claude OAuth login on this machine — sign in with the Claude CLI first; a reset grant belongs to the login the usage report reads"
            ),
            Self::Transport(detail) => write!(f, "{detail}"),
            Self::Status { status, what } => {
                if matches!(status, 401 | 403) {
                    write!(
                        f,
                        "Claude rejected the login (HTTP {status}) while {what}. Re-authenticate with the Claude CLI."
                    )
                } else {
                    write!(f, "Claude answered HTTP {status} while {what}.")
                }
            }
            Self::Unreadable(detail) => {
                write!(f, "Claude returned an unreadable response: {detail}")
            }
            Self::NoGrantBlock => write!(
                f,
                "the usage response carried no reset-grant block for this login"
            ),
            Self::Ineligible(reason) => match reason {
                Some(reason) => write!(
                    f,
                    "Claude marks this login ineligible for a reset grant (reason: {reason})"
                ),
                None => write!(f, "Claude marks this login ineligible for a reset grant"),
            },
            Self::UnknownGrant {
                grant_id,
                available,
            } => {
                if available.is_empty() {
                    write!(f, "grant {grant_id:?} is not offered by this login")
                } else {
                    write!(
                        f,
                        "grant {grant_id:?} is not offered by this login; offered: {}",
                        available.join(", ")
                    )
                }
            }
            Self::NoResetsLeft(grant_id) => {
                write!(f, "grant {grant_id:?} has no resets left")
            }
            Self::NoOrganization => write!(
                f,
                "Claude's profile carried no organization id, so the reset claim could not be addressed"
            ),
            Self::ClaimRejected { status } => write!(
                f,
                "Claude answered HTTP {status} to the reset claim; the grant may not have been spent"
            ),
            Self::IdentityChanged { detail } => {
                write!(f, "identity_changed: {detail}")
            }
        }
    }
}

impl ClaimError {
    /// Stable machine-readable error code for CLI JSON output.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unsupported { .. } => "unsupported_provider",
            Self::NotSignedIn => "not_signed_in",
            Self::Transport(_) => "transport",
            Self::Status { .. } => "status",
            Self::Unreadable(_) => "unreadable",
            Self::NoGrantBlock => "no_grant_block",
            Self::Ineligible(_) => "ineligible",
            Self::UnknownGrant { .. } => "unknown_grant",
            Self::NoResetsLeft(_) => "no_resets_left",
            Self::NoOrganization => "no_organization",
            Self::ClaimRejected { .. } => "claim_rejected",
            Self::IdentityChanged { .. } => "identity_changed",
        }
    }
}

impl std::error::Error for ClaimError {}
