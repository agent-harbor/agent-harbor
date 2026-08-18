// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which credential a proxied agent CLI presents, and to which variables.
//!
//! Pinning an agent at Agent Harbor's LLM proxy is unconditional: the base-URL
//! variables in `specs/Public/LLM-Request-Capture.md` are always set, so the
//! traffic always reaches the proxy. The CREDENTIAL is not unconditional, and
//! this module is the one place that decides it — for both launch paths, so
//! `ah ask`'s dispatch and `ah agent start`'s session cannot drift apart.
//!
//! The precedence, stated in
//! `specs/Public/LLM-Request-Capture.md` §"Credential precedence for a proxied
//! agent":
//!
//! 1. A real credential configured FOR THE DEPLOYMENT
//!    ([`AgentCredential::Configured`]) wins. That is a deliberate choice by
//!    whoever configured the deployment — an `[[llm-provider]]` preset's
//!    `api-key-file` / `api-key-env` / `api-key`, or a key issued by the proxy
//!    for this session.
//! 2. Otherwise a credential the OPERATOR has already exported is left exactly
//!    as they exported it, and travels to the proxy verbatim. Overriding the
//!    credential does not take the agent off the proxy; it only changes which
//!    credential the proxy is asked to forward or substitute.
//! 3. Otherwise a [`AgentCredential::Placeholder`] is injected, because several
//!    CLIs refuse to launch without *some* credential (Copilot most clearly)
//!    and would otherwise raise an interactive login no daemon can complete.
//!
//! The distinction between (1) and (3) is why this is not an `Option<String>`.
//! A placeholder is not a credential; treating the two alike is what silently
//! replaced an operator's real key with the literal `ah-proxy-managed`.

/// What Agent Harbor has to offer an agent CLI as its provider credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCredential {
    /// Nothing to offer. Whatever the agent finds for itself stands — the case
    /// for a developer running on their own machine with no proxy configured.
    Inherit,
    /// A real credential the deployment configured. Displaces an operator's
    /// exported credential, deliberately.
    Configured(String),
    /// Not a credential: the minimum some CLIs demand before they will start.
    /// Never displaces anything the operator exported.
    Placeholder(String),
}

impl AgentCredential {
    /// The literal string, whatever kind it is. For logging and for callers
    /// that only need "is there anything at all".
    pub fn value(&self) -> Option<&str> {
        match self {
            AgentCredential::Inherit => None,
            AgentCredential::Configured(key) | AgentCredential::Placeholder(key) => Some(key),
        }
    }

    /// True when this is a start-it-up placeholder rather than a credential.
    pub fn is_placeholder(&self) -> bool {
        matches!(self, AgentCredential::Placeholder(_))
    }
}

/// One credential ROLE an agent CLI fills.
///
/// A role is "the credential this agent uses for X", and the variables in it
/// are alternative spellings of the SAME credential — not independent secrets.
/// The grouping matters because the decision is per role, not per variable:
/// Gemini reads `GOOGLE_API_KEY` in preference to `GEMINI_API_KEY` when both
/// are set, so writing a placeholder into one of them while the operator's real
/// key sits in the other is not "leaving the operator's key alone" — it is a
/// coin toss over which one wins.
///
/// Copilot is the reason roles are a LIST rather than one flat set: it
/// authenticates as GitHub (`GH_TOKEN`) and, separately, at its BYOK provider
/// (`COPILOT_PROVIDER_API_KEY`). A developer with `GH_TOKEN` exported has
/// satisfied the first role and none of the second, and must still be given the
/// placeholder for the second or the CLI will not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialRole {
    /// The variables WRITTEN when Agent Harbor supplies this role's credential.
    pub vars: &'static [&'static str],
    /// Further variables that, if the operator exported one, mean this role is
    /// already satisfied — alternative credential FORMS the CLI accepts for the
    /// same purpose, which Agent Harbor does not itself write.
    pub equivalents: &'static [&'static str],
}

impl CredentialRole {
    /// The operator's own credential for this role, in a form Agent Harbor can
    /// write, preferring `var` itself over its aliases.
    ///
    /// `None` when the operator supplied nothing writable — either nothing at
    /// all, or only an `equivalents` entry, which is a DIFFERENT FORM of
    /// credential and must not be copied into an API-key variable. A
    /// `CLAUDE_CODE_OAUTH_TOKEN` written into `ANTHROPIC_API_KEY` is not the
    /// same credential; it is a broken one.
    fn operators_value(
        &self,
        var: &str,
        exported: &dyn Fn(&str) -> Option<String>,
    ) -> Option<String> {
        exported(var).or_else(|| self.vars.iter().find_map(|name| exported(name)))
    }

    /// True when the operator has already supplied this role in any form,
    /// including forms Agent Harbor does not write.
    fn is_supplied_by_operator(&self, exported: &dyn Fn(&str) -> Option<String>) -> bool {
        self.vars
            .iter()
            .chain(self.equivalents.iter())
            .any(|name| exported(name).is_some())
    }
}

/// The credential roles `agent_name`'s CLI reads, in the order they are set.
///
/// Empty for an agent with no known mapping: an agent Agent Harbor does not
/// know how to pin gets nothing rather than a guess. `agent_llm_env` in
/// `ah-cli` asserts this set against its own dispatch table so an agent cannot
/// be added to one and forgotten in the other.
pub fn credential_roles(agent_name: &str) -> &'static [CredentialRole] {
    match agent_name {
        // `ANTHROPIC_AUTH_TOKEN` and `CLAUDE_CODE_OAUTH_TOKEN` are the
        // SUBSCRIPTION forms of the same credential — `claude setup-token`
        // exports the latter — and Claude Code prefers them to an API key. A
        // developer who is logged in that way has supplied this role, so a
        // placeholder must not be written into `ANTHROPIC_API_KEY` beside them.
        "claude" => &[CredentialRole {
            vars: &["ANTHROPIC_API_KEY"],
            equivalents: &[
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_API_KEY_FILE",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ],
        }],
        "codex" => &[CredentialRole {
            vars: &["OPENAI_API_KEY", "CODEX_API_KEY"],
            equivalents: &[],
        }],
        "copilot" => &[
            CredentialRole {
                vars: &["GH_TOKEN", "GITHUB_TOKEN"],
                equivalents: &[],
            },
            CredentialRole {
                vars: &["COPILOT_PROVIDER_API_KEY"],
                equivalents: &[],
            },
        ],
        // `GOOGLE_API_KEY` is an ALIAS the Gemini CLI accepts for
        // `GEMINI_API_KEY` (it announces "Both are set. Using GOOGLE_API_KEY"
        // when it sees both), so the two are one role.
        "gemini" => &[CredentialRole {
            vars: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            equivalents: &[],
        }],
        "amp" => &[CredentialRole {
            vars: &["AMP_API_KEY"],
            equivalents: &[],
        }],
        _ => &[],
    }
}

/// Every agent whose credential variables are known here.
///
/// The companion of the base-URL mapping in `ah-cli`'s `agent_llm_env`: an
/// agent that can be pinned must also have its credential handled, and vice
/// versa.
pub const AGENTS_WITH_KNOWN_CREDENTIALS: &[&str] = &["claude", "codex", "copilot", "gemini", "amp"];

/// Read `name` from the process environment, treating blank as unset.
///
/// The default lookup for both launch paths. Taken as a parameter elsewhere in
/// this module so the decision is testable without mutating global state.
pub fn exported_in_process_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The value to export for `var`, or `None` to write nothing.
///
/// `exported` answers "what has the operator already put in this variable (or
/// its aliases)?", blank counting as unset. It is a parameter rather than a
/// direct read of the process environment because a session launcher must also
/// consult the per-launch `env_vars` it is about to apply.
///
/// When the operator's own credential applies, it is returned so the caller
/// writes it back EXPLICITLY rather than trusting inheritance. A launched agent
/// does not always get the parent's environment verbatim — an isolated home, a
/// sandbox, or a launch under another user account can all rebuild it — so
/// "leave it alone" has to mean "put their value there", not "write nothing and
/// hope". It also normalises aliases: an operator who exported only
/// `GOOGLE_API_KEY` gets the same credential in `GEMINI_API_KEY`, which removes
/// the CLI's own preference order from the outcome.
pub fn credential_for_var(
    agent_name: &str,
    var: &str,
    credential: &AgentCredential,
    exported: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    match credential {
        AgentCredential::Inherit => None,
        // A deployment's own credential is a deliberate choice; it wins.
        AgentCredential::Configured(key) => Some(key.clone()),
        AgentCredential::Placeholder(key) => {
            let role = credential_roles(agent_name).iter().find(|role| role.vars.contains(&var))?;
            if let Some(theirs) = role.operators_value(var, exported) {
                return Some(theirs);
            }
            // Supplied, but in a form this variable must not carry (a
            // subscription token is not an API key). Write nothing and let the
            // form they chose do its job.
            if role.is_supplied_by_operator(exported) {
                return None;
            }
            Some(key.clone())
        }
    }
}

/// Every credential variable to export for `agent_name`, in role order.
///
/// The whole-agent form of [`credential_for_var`], used by the `ah ask`
/// dispatch, which builds one environment for the agent rather than setting
/// variables as it goes.
pub fn credential_env(
    agent_name: &str,
    credential: &AgentCredential,
    exported: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    credential_roles(agent_name)
        .iter()
        .flat_map(|role| role.vars.iter())
        .filter_map(|var| {
            credential_for_var(agent_name, var, credential, exported)
                .map(|value| (var.to_string(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name: &str| map.get(name).cloned().filter(|value| !value.trim().is_empty())
    }

    /// A deployment-configured credential is the deployment's choice and beats
    /// anything the operator exported.
    #[test]
    fn a_configured_credential_displaces_the_operators() {
        let exported = lookup(&[("ANTHROPIC_API_KEY", "sk-ant-the-operators-own")]);
        assert_eq!(
            credential_env(
                "claude",
                &AgentCredential::Configured("deployment-key".to_string()),
                &exported,
            ),
            vec![(
                "ANTHROPIC_API_KEY".to_string(),
                "deployment-key".to_string()
            )]
        );
    }

    /// …but a PLACEHOLDER does not. This is the defect this module exists to
    /// close: `ah-proxy-managed` used to overwrite a real exported key, so the
    /// proxy never saw the credential the operator explicitly chose and
    /// bring-your-own-key through the proxy was impossible by construction.
    #[test]
    fn a_placeholder_never_displaces_the_operators_credential() {
        let exported = lookup(&[("ANTHROPIC_API_KEY", "sk-ant-the-operators-own")]);
        assert_eq!(
            credential_env(
                "claude",
                &AgentCredential::Placeholder("ah-proxy-managed".to_string()),
                &exported,
            ),
            vec![(
                "ANTHROPIC_API_KEY".to_string(),
                "sk-ant-the-operators-own".to_string()
            )],
            "the exported credential must reach the proxy verbatim, and be written \
             back explicitly rather than left to inheritance"
        );

        // With nothing exported the placeholder IS injected — several CLIs
        // refuse to start without one, which is the only reason it exists.
        assert_eq!(
            credential_env(
                "claude",
                &AgentCredential::Placeholder("ah-proxy-managed".to_string()),
                &lookup(&[]),
            ),
            vec![(
                "ANTHROPIC_API_KEY".to_string(),
                "ah-proxy-managed".to_string()
            )]
        );
    }

    /// A subscription login satisfies Claude's credential role even though
    /// Agent Harbor never writes those variables.
    ///
    /// `claude setup-token` exports `CLAUDE_CODE_OAUTH_TOKEN`, and Claude Code
    /// prefers it to an API key. Writing a placeholder into `ANTHROPIC_API_KEY`
    /// beside it displaces nothing the CLI would have used — but it does put a
    /// fake credential in the environment of a session that is already
    /// authenticated, which is exactly the untransparency being removed.
    #[test]
    fn an_alternative_credential_form_satisfies_the_role() {
        for form in [
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY_FILE",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert!(
                credential_env(
                    "claude",
                    &AgentCredential::Placeholder("ah-proxy-managed".to_string()),
                    &lookup(&[(form, "already-logged-in")]),
                )
                .is_empty(),
                "{form} is the same credential in another form"
            );
        }
    }

    /// Aliases for one credential are decided together, never one at a time,
    /// and the operator's key ends up in BOTH.
    ///
    /// Gemini reads `GOOGLE_API_KEY` in preference to `GEMINI_API_KEY`. Writing
    /// the placeholder into whichever alias happened to be empty would mean the
    /// operator's real key wins or loses depending on which variable they chose
    /// — the placeholder would silently outrank a real credential half the time.
    /// Copying their key across the group takes the CLI's preference order out
    /// of the answer entirely.
    #[test]
    fn aliases_for_one_credential_are_decided_as_a_group() {
        for alias in ["GEMINI_API_KEY", "GOOGLE_API_KEY"] {
            let env = credential_env(
                "gemini",
                &AgentCredential::Placeholder("ah-proxy-managed".to_string()),
                &lookup(&[(alias, "the-operators-own")]),
            );
            assert_eq!(
                env,
                vec![
                    (
                        "GEMINI_API_KEY".to_string(),
                        "the-operators-own".to_string()
                    ),
                    (
                        "GOOGLE_API_KEY".to_string(),
                        "the-operators-own".to_string()
                    ),
                ],
                "{alias} is an alias of the other; the placeholder must reach neither"
            );
        }
    }

    /// Copilot's two roles are independent: a developer with `GH_TOKEN`
    /// exported has satisfied its GitHub identity and NOT its BYOK provider
    /// key, and Copilot refuses to start without the latter.
    #[test]
    fn copilots_github_identity_and_byok_key_are_separate_roles() {
        let env = credential_env(
            "copilot",
            &AgentCredential::Placeholder("ah-proxy-managed".to_string()),
            &lookup(&[("GH_TOKEN", "ghp-the-operators-own")]),
        );
        assert_eq!(
            env,
            vec![
                ("GH_TOKEN".to_string(), "ghp-the-operators-own".to_string()),
                (
                    "GITHUB_TOKEN".to_string(),
                    "ghp-the-operators-own".to_string()
                ),
                (
                    "COPILOT_PROVIDER_API_KEY".to_string(),
                    "ah-proxy-managed".to_string()
                ),
            ],
            "the BYOK key is still needed; the GitHub token is not ours to replace"
        );
    }

    /// A variable set to whitespace is not a credential: the placeholder is
    /// injected anyway, because an agent handed `AMP_API_KEY="   "` does not
    /// start any better than one handed nothing.
    #[test]
    fn a_blank_variable_does_not_count_as_an_exported_credential() {
        assert_eq!(
            credential_env(
                "amp",
                &AgentCredential::Placeholder("ah-proxy-managed".to_string()),
                &lookup(&[("AMP_API_KEY", "   ")]),
            ),
            vec![("AMP_API_KEY".to_string(), "ah-proxy-managed".to_string())]
        );
    }

    /// With no proxy credential at all, nothing key-shaped is invented.
    #[test]
    fn inherit_writes_nothing() {
        for agent in AGENTS_WITH_KNOWN_CREDENTIALS {
            assert!(credential_env(agent, &AgentCredential::Inherit, &lookup(&[])).is_empty());
        }
    }

    /// An agent with no known mapping gets nothing rather than a guess.
    #[test]
    fn an_unknown_agent_has_no_credential_variables() {
        assert!(credential_roles("bogus-agent").is_empty());
        assert!(
            credential_env(
                "bogus-agent",
                &AgentCredential::Configured("k".to_string()),
                &lookup(&[]),
            )
            .is_empty()
        );
    }

    /// The roster and the table say the same thing.
    #[test]
    fn every_listed_agent_has_roles_and_every_role_belongs_to_a_listed_agent() {
        for agent in AGENTS_WITH_KNOWN_CREDENTIALS {
            assert!(
                !credential_roles(agent).is_empty(),
                "{agent} is listed but has no credential roles"
            );
        }
    }
}
