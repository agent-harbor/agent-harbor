// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a new credential may be recorded in an account, and what that
//! does to the account's identity (`specs/Vault-Account-Credentials.md`
//! § Account identity, decision Q82; § Several credentials, one holder each,
//! Q84; `specs/Vault-Account-Credentials-Operations.md` § Minting a
//! credential in an existing account, Q85).
//!
//! Every function here is pure. The command that mints (`add`, `mint`,
//! `login`, `import`, `mint --device-code`, an unattended login) reads the
//! account's entry and the hashes the account records, asks
//! [`attach_requirements`] what the attachment needs **before anything is
//! stored**, obtains what it needs from the operator (a confirmation on a
//! terminal, or `--same-account`), and then computes the account's identity
//! after the attachment with [`identity_after_attach`].
//!
//! | Situation | Outcome |
//! | --- | --- |
//! | both identities read from claims, different | refused, `account_identity_mismatch` (rule 1) |
//! | both known, equal | attached; `asserted` becomes `claims` when the credential's comes from claims (rule 4) |
//! | either unknown | the operator's assertion: a terminal, or `--same-account` (rule 3); an unattended login never asserts |
//! | the new refresh token's hash is recorded in the account | refused, `refresh_token_shared` (Q84) |
//! | a login Agent Harbor did not sign in (`import`, `mint --from-file`), into an account that has a credential | the operator's confirmation on a terminal that it was signed in on this device; without one refused, `import_into_existing_account` (Q84, Q85) |
//! | a new account whose claimed identity is another active account's | refused, `account_exists_under_other_name` (rule 2) |

use std::collections::BTreeSet;

use super::entry::MintedBy;
use super::identity::{AccountIdentity, IdentitySource};

/// The code of a credential whose identity differs from the account's
/// (Q82 rule 1).
pub const ACCOUNT_IDENTITY_MISMATCH: &str = "account_identity_mismatch";

/// The code of a new account whose identity is that of another active
/// account of the agent (Q82 rule 2).
pub const ACCOUNT_EXISTS_UNDER_OTHER_NAME: &str = "account_exists_under_other_name";

/// The code of an import into an existing account without the operator's
/// confirmation on a terminal (Q84, Q85).
pub const IMPORT_INTO_EXISTING_ACCOUNT: &str = "import_into_existing_account";

/// The code of an unattended login into an account whose identity, or the
/// login's, is unknown: an unattended login never asserts (Q85 step 1).
pub const UNATTENDED_IDENTITY_UNKNOWN: &str = "unattended_identity_unknown";

/// Why a credential cannot be attached to an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachRefusal {
    /// Both identities are known and differ.
    AccountIdentityMismatch,
    /// The new refresh token is one the account records (a copy).
    RefreshTokenShared,
    /// An unattended login would need the operator's assertion.
    UnattendedIdentityUnknown,
}

impl AttachRefusal {
    /// The stable code.
    pub fn code(self) -> &'static str {
        match self {
            Self::AccountIdentityMismatch => ACCOUNT_IDENTITY_MISMATCH,
            Self::RefreshTokenShared => super::REFRESH_TOKEN_SHARED,
            Self::UnattendedIdentityUnknown => UNATTENDED_IDENTITY_UNKNOWN,
        }
    }

    /// What it means, for the operator. Never names an identifier.
    pub fn message(self) -> &'static str {
        match self {
            Self::AccountIdentityMismatch => {
                "the new login belongs to another provider account than this account; nothing was \
                 stored (add it under another account name)"
            }
            Self::RefreshTokenShared => {
                "the new login's refresh token is one this account already records for a \
                 credential (a copy of it, never a credential of its own); nothing was stored"
            }
            Self::UnattendedIdentityUnknown => {
                "the account's identity, or the new login's, is unknown, and an unattended login \
                 never asserts that they are one account; sign in on a terminal instead"
            }
        }
    }
}

/// What the account a credential is attached to records.
#[derive(Debug, Clone, Copy)]
pub struct AccountSide<'a> {
    /// The account entry's identity (`None`: an entry without one, read as
    /// unknown).
    pub identity: Option<&'a AccountIdentity>,
    /// Whether the account has an active credential (of any kind, on any
    /// device).
    pub has_active_credential: bool,
    /// Every refresh-token hash the account records (Q84:
    /// [`super::VaultSnapshot::recorded_refresh_token_hashes`]).
    pub recorded_hashes: &'a BTreeSet<String>,
}

/// The credential being attached.
#[derive(Debug, Clone, Copy)]
pub struct NewCredential<'a> {
    /// Its identity, read from its own claims.
    pub identity: &'a AccountIdentity,
    /// SHA-256 of its refresh token; empty when it has none or its shape is
    /// not one Agent Harbor reads (the copy check then cannot run, see
    /// [`Requirements::copy_check_ran`]).
    pub refresh_token_sha256: &'a str,
    /// How it was minted.
    pub minted_by: MintedBy,
}

/// What an attachment needs from the operator before anything is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Requirements {
    /// The identity of the account, or of the new credential, is unknown:
    /// the operator asserts that they are one account (a terminal prompt,
    /// or `--same-account` without one; Q82 rule 3).
    pub identity_assertion: bool,
    /// Agent Harbor did not see the sign-in (`import`, `mint --from-file`)
    /// and the account already has a credential: the operator confirms on a
    /// terminal that the login was signed in on this device (Q84); there is
    /// no flag for it.
    pub signed_in_here_confirmation: bool,
    /// Whether the copy check of Q84 compared a hash. `false` for a login
    /// whose refresh token Agent Harbor cannot read; such a login is then
    /// recorded only on the operator's word that it is not a copy
    /// ([`Self::signed_in_here_confirmation`] for a login Agent Harbor did
    /// not sign in), and a sign-in Agent Harbor ran is a new family by
    /// construction.
    pub copy_check_ran: bool,
}

/// Whether `minted_by` is a login Agent Harbor did not see signed in: an
/// import of the agent's own login, or `mint --from-file / --from-stdin`.
fn not_signed_in_by_agent_harbor(minted_by: MintedBy) -> bool {
    matches!(minted_by, MintedBy::Import)
}

/// Whether two identities name the same provider account: both carry a
/// hash and the hashes are equal.
fn same_known(a: &AccountIdentity, b: &AccountIdentity) -> bool {
    !a.provider_account_sha256.is_empty() && a.provider_account_sha256 == b.provider_account_sha256
}

/// Whether two identities name **different** provider accounts: both carry
/// a hash and the hashes differ. An `asserted` identity with a hash counts
/// (rule 3: "a later identifier that disagrees is reported
/// `account_identity_mismatch`").
fn known_and_different(a: &AccountIdentity, b: &AccountIdentity) -> bool {
    !a.provider_account_sha256.is_empty()
        && !b.provider_account_sha256.is_empty()
        && a.provider_account_sha256 != b.provider_account_sha256
}

/// What attaching `credential` to `account` needs, or why it is refused.
/// Run before anything is stored; nothing here prompts.
pub fn attach_requirements(
    account: AccountSide<'_>,
    credential: NewCredential<'_>,
) -> Result<Requirements, AttachRefusal> {
    let unknown = AccountIdentity::unknown("");
    let recorded = account.identity.unwrap_or(&unknown);
    // Rule 1: unequal identities are refused, whatever the names say.
    if known_and_different(recorded, credential.identity) {
        return Err(AttachRefusal::AccountIdentityMismatch);
    }
    // Q84: a token whose hash the account records is a copy.
    let copy_check_ran = !credential.refresh_token_sha256.is_empty();
    if copy_check_ran && account.recorded_hashes.contains(credential.refresh_token_sha256) {
        return Err(AttachRefusal::RefreshTokenShared);
    }
    // Rule 3: an unknown identity on either side needs the operator, unless
    // the account has nothing yet that the credential could be confused
    // with (a first credential of an account the operator names: the
    // identity of the credential becomes the account's).
    let identity_assertion =
        account.has_active_credential && !same_known(recorded, credential.identity);
    if identity_assertion && credential.minted_by == MintedBy::UnattendedLogin {
        return Err(AttachRefusal::UnattendedIdentityUnknown);
    }
    Ok(Requirements {
        identity_assertion,
        signed_in_here_confirmation: account.has_active_credential
            && not_signed_in_by_agent_harbor(credential.minted_by),
        copy_check_ran,
    })
}

/// The account's identity after `credential` was attached, `asserted`
/// saying whether the operator asserted it (rule 4: an identity is set
/// once; `unknown` may become `asserted` or `claims`, `asserted` may become
/// `claims` when an identifier appears and agrees; nothing else changes it).
pub fn identity_after_attach(
    recorded: Option<&AccountIdentity>,
    credential: &AccountIdentity,
    asserted: bool,
) -> AccountIdentity {
    let Some(recorded) = recorded.filter(|recorded| {
        recorded.source != IdentitySource::Unknown || !recorded.provider_account_sha256.is_empty()
    }) else {
        // An account with no identity yet takes the credential's; one the
        // operator asserted is recorded as asserted (rule 3).
        let mut identity = credential.clone();
        if asserted {
            identity.source = IdentitySource::Asserted;
        }
        return identity;
    };
    if same_known(recorded, credential) && credential.source > recorded.source {
        // `asserted` becomes `claims` when the identifier appears and agrees.
        let mut identity = recorded.clone();
        identity.source = credential.source;
        return identity;
    }
    if recorded.provider_account_sha256.is_empty() && asserted {
        // An asserted account learns the identifier the credential carries,
        // so that a later credential of another identity is a mismatch.
        let mut identity = recorded.clone();
        identity.source = IdentitySource::Asserted;
        if !credential.provider_account_sha256.is_empty() {
            identity.provider_account_sha256 = credential.provider_account_sha256.clone();
            if identity.limit_provider.is_empty() {
                identity.limit_provider = credential.limit_provider.clone();
            }
        }
        return identity;
    }
    recorded.clone()
}

/// The other active account of the agent whose identity, read from claims,
/// is `identity` (Q82 rule 2: a new sign-in or import under a new name never
/// splits one account in two). `others` are `(name, identity)` of the
/// agent's other **active** accounts. `None` when the identity is not from
/// claims, or no other account has it.
pub fn account_with_same_identity<'a>(
    identity: &AccountIdentity,
    others: impl IntoIterator<Item = (&'a str, Option<&'a AccountIdentity>)>,
) -> Option<&'a str> {
    if identity.source != IdentitySource::Claims || identity.provider_account_sha256.is_empty() {
        return None;
    }
    others
        .into_iter()
        .find(|(_, other)| other.is_some_and(|other| other.same_claimed_account(identity)))
        .map(|(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;

    fn claims(hash: &str) -> AccountIdentity {
        AccountIdentity {
            provider_account_sha256: hash.repeat(32),
            source: IdentitySource::Claims,
            limit_provider: "openai-chatgpt".into(),
        }
    }

    fn asserted(hash: &str) -> AccountIdentity {
        AccountIdentity {
            source: IdentitySource::Asserted,
            ..claims(hash)
        }
    }

    fn unknown() -> AccountIdentity {
        AccountIdentity::unknown("anthropic")
    }

    fn side<'a>(
        identity: Option<&'a AccountIdentity>,
        has: bool,
        hashes: &'a BTreeSet<String>,
    ) -> AccountSide<'a> {
        AccountSide {
            identity,
            has_active_credential: has,
            recorded_hashes: hashes,
        }
    }

    fn new<'a>(identity: &'a AccountIdentity, sha: &'a str, by: MintedBy) -> NewCredential<'a> {
        NewCredential {
            identity,
            refresh_token_sha256: sha,
            minted_by: by,
        }
    }

    /// Rule 1: two claimed identities that differ are refused whatever the
    /// minting path; equal ones attach without the operator.
    #[test]
    fn claimed_identities_attach_when_equal_and_are_refused_when_not() {
        let _log = TestLog::new("vault_attach_claimed_identities");
        let hashes = BTreeSet::new();
        let account = claims("aa");
        for by in [
            MintedBy::SignIn,
            MintedBy::DeviceCode,
            MintedBy::Import,
            MintedBy::UnattendedLogin,
        ] {
            assert_eq!(
                attach_requirements(
                    side(Some(&account), true, &hashes),
                    new(&claims("bb"), "h1", by)
                ),
                Err(AttachRefusal::AccountIdentityMismatch),
                "{by:?}"
            );
        }
        let ok = attach_requirements(
            side(Some(&account), true, &hashes),
            new(&claims("aa"), "h1", MintedBy::DeviceCode),
        )
        .expect("same identity");
        assert!(!ok.identity_assertion && !ok.signed_in_here_confirmation && ok.copy_check_ran);
        // An asserted identity that disagrees is a mismatch too (rule 3).
        assert_eq!(
            attach_requirements(
                side(Some(&asserted("aa")), true, &hashes),
                new(&claims("bb"), "h1", MintedBy::SignIn)
            ),
            Err(AttachRefusal::AccountIdentityMismatch)
        );
    }

    /// Rule 3: an unknown identity on either side needs the operator's
    /// assertion; an unattended login never asserts.
    #[test]
    fn an_unknown_identity_needs_the_operators_assertion() {
        let _log = TestLog::new("vault_attach_unknown_identity");
        let hashes = BTreeSet::new();
        for (account, credential) in [
            (claims("aa"), unknown()),
            (unknown(), claims("aa")),
            (unknown(), unknown()),
        ] {
            let needs = attach_requirements(
                side(Some(&account), true, &hashes),
                new(&credential, "h1", MintedBy::SignIn),
            )
            .expect("attachable with an assertion");
            assert!(needs.identity_assertion, "{account:?} / {credential:?}");
            assert_eq!(
                attach_requirements(
                    side(Some(&account), true, &hashes),
                    new(&credential, "h1", MintedBy::UnattendedLogin)
                ),
                Err(AttachRefusal::UnattendedIdentityUnknown)
            );
        }
        // An account with no active credential takes the first one as it is.
        let first = attach_requirements(
            side(Some(&unknown()), false, &hashes),
            new(&unknown(), "h1", MintedBy::SignIn),
        )
        .expect("first credential");
        assert!(!first.identity_assertion);
    }

    /// Q84: a refresh token the account records is a copy, refused for every
    /// path; a login without a readable refresh token is not compared.
    #[test]
    fn a_recorded_refresh_token_is_refused_as_a_copy() {
        let _log = TestLog::new("vault_attach_copy_check");
        let hashes: BTreeSet<String> = ["h1".to_string()].into();
        for by in [MintedBy::SignIn, MintedBy::Import, MintedBy::DeviceCode] {
            assert_eq!(
                attach_requirements(
                    side(Some(&claims("aa")), true, &hashes),
                    new(&claims("aa"), "h1", by)
                ),
                Err(AttachRefusal::RefreshTokenShared)
            );
        }
        let unread = attach_requirements(
            side(Some(&claims("aa")), true, &hashes),
            new(&claims("aa"), "", MintedBy::Import),
        )
        .expect("no hash to compare");
        assert!(!unread.copy_check_ran && unread.signed_in_here_confirmation);
    }

    /// Q84, Q85: a login Agent Harbor did not sign in needs the terminal
    /// confirmation only when the account already has a credential.
    #[test]
    fn an_import_into_an_existing_account_needs_the_terminal_confirmation() {
        let _log = TestLog::new("vault_attach_import_confirmation");
        let hashes = BTreeSet::new();
        let into_existing = attach_requirements(
            side(Some(&claims("aa")), true, &hashes),
            new(&claims("aa"), "h2", MintedBy::Import),
        )
        .expect("attachable");
        assert!(into_existing.signed_in_here_confirmation && !into_existing.identity_assertion);
        let into_empty = attach_requirements(
            side(Some(&claims("aa")), false, &hashes),
            new(&claims("aa"), "h2", MintedBy::Import),
        )
        .expect("attachable");
        assert!(!into_empty.signed_in_here_confirmation);
        let signed_in = attach_requirements(
            side(Some(&claims("aa")), true, &hashes),
            new(&claims("aa"), "h2", MintedBy::SignIn),
        )
        .expect("attachable");
        assert!(!signed_in.signed_in_here_confirmation);
    }

    /// Rule 4: identity is set once and only becomes more specific.
    #[test]
    fn the_account_identity_only_becomes_more_specific() {
        let _log = TestLog::new("vault_attach_identity_after");
        // claims stays claims, whatever is attached with an assertion.
        assert_eq!(
            identity_after_attach(Some(&claims("aa")), &unknown(), true),
            claims("aa")
        );
        // unknown becomes asserted, learning the credential's identifier.
        let learned = identity_after_attach(Some(&unknown()), &claims("bb"), true);
        assert_eq!(learned.source, IdentitySource::Asserted);
        assert_eq!(learned.provider_account_sha256, "bb".repeat(32));
        // asserted becomes claims when the identifier agrees.
        assert_eq!(
            identity_after_attach(Some(&asserted("aa")), &claims("aa"), false),
            claims("aa")
        );
        // A first credential gives the account its own identity.
        assert_eq!(
            identity_after_attach(None, &claims("aa"), false),
            claims("aa")
        );
        assert_eq!(
            identity_after_attach(None, &unknown(), true).source,
            IdentitySource::Asserted
        );
    }

    /// Rule 2: a new account never splits a claimed identity in two.
    #[test]
    fn a_new_account_of_an_existing_identity_is_named() {
        let _log = TestLog::new("vault_attach_rule_two");
        let work = claims("aa");
        let other = claims("bb");
        let others = [
            ("work-a", Some(&work)),
            ("work-b", Some(&other)),
            ("x", None),
        ];
        assert_eq!(
            account_with_same_identity(&claims("aa"), others),
            Some("work-a")
        );
        assert_eq!(account_with_same_identity(&claims("cc"), others), None);
        assert_eq!(account_with_same_identity(&asserted("aa"), others), None);
        assert_eq!(account_with_same_identity(&unknown(), others), None);
    }
}
