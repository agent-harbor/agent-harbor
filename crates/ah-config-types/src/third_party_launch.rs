// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one decision on a launch under a third-party grant
//! (`specs/Sandbox-Profiles.md` § "Third-party grants in this release").
//!
//! This release starts no session under a third-party grant. A launch is
//! refused when a third-party grant is in force for it, or when any input of
//! the launch names one of the third-party confinement profiles
//! ([`REFUSED_PROFILES`]): a flag, an environment variable, a configuration
//! setting, a handed-over spec or a request. The refusal names the profile and
//! says one sentence for the person ([`REFUSAL_SENTENCE`]); nothing switches it
//! off.
//!
//! Every way in calls [`admit_launch`] before anything of the session starts:
//!
//! | way in | caller |
//! |---|---|
//! | `ah agent start`, the direct launchers, `ah task`, the TUI and every launch a server, a schedule, a fork or a resume hands to `ah agent start` | `ah-cli` `sandbox_selection::resolve_invocation_on` |
//! | `ah agent record`, and with it `ah session resume --agent` / `--native`, and a remote executor's `execute_agent` | `ah-recorder` `PtyRecorder::spawn`, `PassthroughRecorder::start` |
//! | a REST server, and with it its tasks, scheduled tasks, forks and resumes | `ah-rest-server` `Server` construction |
//! | a REST task or session request that names a profile | `ah-rest-server` `create_task_from_body` (first, before admission), `handlers::tasks::refuse_posture_with_disabled_sandbox` |
//! | `llm-api-proxy raw-tls-mitm-launch` | its trust-class resolution |

use crate::policy_floor::{THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE, THIRD_PARTY_SANDBOX_PROFILE};
use crate::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};

/// The stable id every refusal of this module starts with.
pub const REFUSED_ID: &str = "third_party_launch_refused";

/// The sentence for the person.
pub const REFUSAL_SENTENCE: &str = "this release can't start a session under a third-party grant";

/// The profiles whose name refuses a launch: the session profile a grant
/// needs, and the profile of an approved connector call's confinement.
pub const REFUSED_PROFILES: [&str; 2] = [
    THIRD_PARTY_SANDBOX_PROFILE,
    THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE,
];

/// A refused launch: the profile it needed or named.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThirdPartyLaunchRefused {
    /// The refused profile's name.
    pub profile: &'static str,
}

impl std::fmt::Display for ThirdPartyLaunchRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{REFUSED_ID}: {}: {REFUSAL_SENTENCE}.", self.profile)
    }
}

impl std::error::Error for ThirdPartyLaunchRefused {}

/// The refused profile `name` spells, if any: compared after trimming and
/// without regard to ASCII case, so no spelling of the name passes.
pub fn refused_profile(name: &str) -> Option<&'static str> {
    let name = name.trim();
    REFUSED_PROFILES.into_iter().find(|profile| profile.eq_ignore_ascii_case(name))
}

/// Decide a launch: refused when `grant` is anything but
/// [`ThirdPartyGrantPresence::Absent`] (a grant needs
/// [`THIRD_PARTY_SANDBOX_PROFILE`]), or when any of `named` is a refused
/// profile.
///
/// # Errors
///
/// [`ThirdPartyLaunchRefused`], naming the profile.
pub fn admit_launch<'a>(
    grant: ThirdPartyGrantPresence,
    named: impl IntoIterator<Item = &'a str>,
) -> Result<(), ThirdPartyLaunchRefused> {
    if grant != ThirdPartyGrantPresence::Absent {
        return Err(ThirdPartyLaunchRefused {
            profile: THIRD_PARTY_SANDBOX_PROFILE,
        });
    }
    match named.into_iter().find_map(refused_profile) {
        Some(profile) => Err(ThirdPartyLaunchRefused { profile }),
        None => Ok(()),
    }
}

/// [`admit_launch`] with the grant marker of this process's environment.
///
/// # Errors
///
/// As [`admit_launch`].
pub fn admit_launch_from_env<'a>(
    named: impl IntoIterator<Item = &'a str>,
) -> Result<(), ThirdPartyLaunchRefused> {
    admit_launch(
        crate::session_trust::third_party_grant_presence_from_env(),
        named,
    )
}

/// [`admit_launch`] with the grant marker of this process's environment and no
/// name: for a way in whose names another caller has already decided.
///
/// # Errors
///
/// As [`admit_launch`].
pub fn admit_grant_from_env() -> Result<(), ThirdPartyLaunchRefused> {
    admit_launch_from_env(std::iter::empty::<&str>())
}

/// [`admit_launch`] for a resolved session trust class: a class that is not
/// trusted-local is a launch under a third-party grant.
///
/// # Errors
///
/// As [`admit_launch`].
pub fn admit_trust_class(class: &SessionTrustClass) -> Result<(), ThirdPartyLaunchRefused> {
    let grant = if class.trusted_local().is_some() {
        ThirdPartyGrantPresence::Absent
    } else {
        ThirdPartyGrantPresence::Present
    };
    admit_launch(grant, std::iter::empty::<&str>())
}

/// Every key and every string value of a configuration document, depth first:
/// what [`admit_launch`] is given for "any setting".
pub fn names_in_document(document: &serde_json::Value) -> Vec<&str> {
    fn walk<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
        match value {
            serde_json::Value::String(text) => out.push(text),
            serde_json::Value::Array(items) => items.iter().for_each(|item| walk(item, out)),
            serde_json::Value::Object(map) => {
                for (key, item) in map {
                    out.push(key);
                    walk(item, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(document, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_is_refused_by_the_profile_it_needs() {
        let refused =
            admit_launch(ThirdPartyGrantPresence::Present, std::iter::empty::<&str>()).unwrap_err();
        assert_eq!(refused.profile, THIRD_PARTY_SANDBOX_PROFILE);
        assert_eq!(
            refused.to_string(),
            "third_party_launch_refused: third_party_native_minimal_v1: this release can't \
             start a session under a third-party grant."
        );
    }

    #[test]
    fn each_refused_profile_is_refused_by_its_own_name_in_any_spelling() {
        for profile in REFUSED_PROFILES {
            for spelling in [
                profile.to_string(),
                profile.to_ascii_uppercase(),
                format!("  {profile}\n"),
            ] {
                let refused = admit_launch(
                    ThirdPartyGrantPresence::Absent,
                    ["local", spelling.as_str()],
                )
                .unwrap_err();
                assert_eq!(refused.profile, profile, "{spelling:?}");
                assert!(refused.to_string().contains(REFUSAL_SENTENCE));
            }
        }
    }

    #[test]
    fn a_launch_without_a_grant_or_a_refused_name_is_admitted() {
        assert_eq!(
            admit_launch(
                ThirdPartyGrantPresence::Absent,
                [
                    "local",
                    "disabled",
                    "default-tight",
                    "third_party_native_minimal",
                    "_v1"
                ]
            ),
            Ok(())
        );
        assert_eq!(
            admit_trust_class(&SessionTrustClass::for_session(
                ThirdPartyGrantPresence::Absent
            )),
            Ok(())
        );
    }

    #[test]
    fn a_third_party_trust_class_is_refused() {
        let refused = admit_trust_class(&SessionTrustClass::for_session(
            ThirdPartyGrantPresence::Present,
        ))
        .unwrap_err();
        assert_eq!(refused.profile, THIRD_PARTY_SANDBOX_PROFILE);
    }

    #[test]
    fn a_setting_anywhere_in_a_document_is_seen() {
        let document = serde_json::json!({
            "sandbox": { "profile": "local" },
            "sandbox-profiles": {
                "mine": { "extends": "third_party_native_minimal_v1" },
                "third_party_native_minimal_v2": { "kind": "local" },
            },
            "list": [ { "deep": ["x"] } ],
        });
        let names = names_in_document(&document);
        for name in ["sandbox", "profile", "local", "mine", "extends", "x"] {
            assert!(names.contains(&name), "{name} in {names:?}");
        }
        assert_eq!(
            admit_launch(ThirdPartyGrantPresence::Absent, names),
            Err(ThirdPartyLaunchRefused {
                profile: THIRD_PARTY_SANDBOX_PROFILE
            })
        );
    }
}
