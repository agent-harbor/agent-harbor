// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which credential a proxied agent CLI presents, and to which variables.
//!
//! Pinning an agent at Agent Harbor's LLM proxy is unconditional: the base-URL
//! variables in `specs/LLM-Request-Capture.md` are always set, so the
//! traffic always reaches the proxy. The CREDENTIAL is not unconditional, and
//! this module is the one place that decides it — for all three launch paths,
//! so `ah ask`'s dispatch, `ah agent start`'s session and the REST server's
//! task executor cannot drift apart.
//!
//! The precedence, stated in
//! `specs/LLM-Request-Capture.md` §"Credential precedence for a proxied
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

/// The placeholder `ah ask`'s dispatch hands a proxied agent CLI.
pub const PROXY_PLACEHOLDER_API_KEY: &str = "ah-proxy-managed";

/// The placeholder `ah agent start` hands a session pinned at a custom
/// `--llm-api` endpoint for which no credential was configured.
pub const CUSTOM_LLM_API_PLACEHOLDER_KEY: &str = "agent-harbor-custom-llm-api-key";

/// The placeholder `ah-agents`' Codex launcher writes so Codex selects ApiKey
/// auth (and therefore honours the base-URL override) rather than falling back
/// to ChatGPT OAuth, whose endpoints are fixed.
pub const CODEX_PLACEHOLDER_API_KEY: &str = "ah-mock-api-key";

/// The placeholder the REST server injects with its
/// `execution.default-llm-provider-url`. A deployment that declares a default
/// ENDPOINT has not thereby declared a default CREDENTIAL, and this literal is
/// what stands in for the one it did not declare.
pub const REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY: &str = "default-key";

/// Every placeholder Agent Harbor ISSUES ITSELF when it pins an agent at an
/// endpoint of its own choosing.
///
/// Distinguished from the generic test values in [`KNOWN_PLACEHOLDER_API_KEYS`]
/// because these travel WITH an explicit endpoint: sending one to a remote
/// executor that was also told which endpoint to use is coherent, whereas
/// sending `test-api-key` is a launch that will fail at the provider.
pub const AH_ISSUED_PLACEHOLDER_API_KEYS: &[&str] = &[
    PROXY_PLACEHOLDER_API_KEY,
    CUSTOM_LLM_API_PLACEHOLDER_KEY,
    CODEX_PLACEHOLDER_API_KEY,
    REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY,
];

/// Every value Agent Harbor recognizes as a start-up placeholder at the
/// narrowly scoped compatibility boundaries that cannot carry provenance.
///
/// **One list, deliberately.** This is a security-relevant set — it decides
/// whether a value may be sent to a remote executor, whether an unattended
/// Codex launch is allowed to proceed against the real provider, and which
/// legacy values tests must never mistake for a usable credential. It does
/// **not** confer trusted placeholder provenance on an arbitrary task request:
/// production launch precedence uses an in-process, non-wire marker set only
/// by the server that injected the value. The list was previously duplicated
/// in `ah-cli` and `ah-agents`; keeping the remaining value-based guards here
/// prevents those copies drifting apart.
pub const KNOWN_PLACEHOLDER_API_KEYS: &[&str] = &[
    PROXY_PLACEHOLDER_API_KEY,
    CUSTOM_LLM_API_PLACEHOLDER_KEY,
    CODEX_PLACEHOLDER_API_KEY,
    REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY,
    // Values the test suites and older harnesses use. They are not issued by
    // any production path, but they must never be mistaken for credentials.
    "test-api-key",
    "mock-key",
];

/// True when `api_key` is one of [`KNOWN_PLACEHOLDER_API_KEYS`].
pub fn is_known_placeholder_api_key(api_key: &str) -> bool {
    let trimmed = api_key.trim();
    KNOWN_PLACEHOLDER_API_KEYS.contains(&trimmed)
}

/// True when `api_key` is one of [`AH_ISSUED_PLACEHOLDER_API_KEYS`].
pub fn is_ah_issued_placeholder_api_key(api_key: &str) -> bool {
    let trimmed = api_key.trim();
    AH_ISSUED_PLACEHOLDER_API_KEYS.contains(&trimmed)
}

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

/// Claude's API key and subscription-token forms are one credential role.
///
/// Claude Code prefers the subscription forms to `ANTHROPIC_API_KEY`, so a
/// configured deployment key must remove them while a placeholder must defer
/// to any one of them.
/// Where an agent launch puts a Claude placeholder credential
/// ([`CredentialRole::placeholder_vars`]).
pub const CLAUDE_PLACEHOLDER_VAR: &str = "ANTHROPIC_AUTH_TOKEN";

pub const CLAUDE_API_KEY_ROLE: CredentialRole = CredentialRole {
    vars: &["ANTHROPIC_API_KEY"],
    equivalents: &[
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_API_KEY_FILE",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ],
};

/// The single OpenAI-compatible API-key role used by Qwen and Goose.
pub const OPENAI_API_KEY_ROLE: CredentialRole = CredentialRole {
    vars: &["OPENAI_API_KEY"],
    equivalents: &[],
};

/// OpenCode accepts the same provider key under three aliases.
pub const OPENCODE_API_KEY_ROLE: CredentialRole = CredentialRole {
    vars: &["OPENCODE_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"],
    equivalents: &[],
};

/// Grok's current and legacy xAI API-key names are one credential role.
pub const XAI_API_KEY_ROLE: CredentialRole = CredentialRole {
    vars: &["XAI_API_KEY"],
    equivalents: &["GROK_CODE_XAI_API_KEY"],
};

/// Muse Code's Meta API key. `META_API_KEY` beats a stored account login
/// (`muse login --help`), so supplying it masks the operator's own login for
/// that one process without touching it (specs/3rd-Party-Agents/Muse.md,
/// "Credentials").
pub const META_API_KEY_ROLE: CredentialRole = CredentialRole {
    vars: &["META_API_KEY"],
    equivalents: &[],
};

/// The key MiniMax Code's launch carries to its adapter. `mcode`'s built-in
/// MiniMax provider reads `MCODE_PROVIDER_API_KEY` (`mcode provider
/// set-minimax-key`); for a launch at an LLM endpoint the adapter writes the
/// key into the launch home's `config.yaml` custom provider instead and never
/// passes the variable on (specs/3rd-Party-Agents/MiniMax-Code.md,
/// "Credentials").
pub const MINIMAX_CODE_API_KEY_ROLE: CredentialRole = CredentialRole {
    vars: &["MCODE_PROVIDER_API_KEY"],
    equivalents: &[],
};

/// Cursor's API key and hosted-service bearer token authenticate the same
/// agent role, but the token must retain its own spelling.
pub const CURSOR_API_KEY_ROLE: CredentialRole = CredentialRole {
    vars: &["CURSOR_API_KEY"],
    equivalents: &["CURSOR_AUTH_TOKEN"],
};

impl CredentialRole {
    /// The variables a [`AgentCredential::Placeholder`] is written to when an
    /// agent launch supplies this role ([`apply_credential_role_to_command`],
    /// and the remote LLM proxy's environment overrides).
    ///
    /// The role's own [`Self::vars`] for every agent but Claude Code, which
    /// gets the placeholder as `ANTHROPIC_AUTH_TOKEN`: an interactive Claude
    /// Code stops at "Do you want to use this API key?" for any
    /// `ANTHROPIC_API_KEY` its global configuration has not approved
    /// (`customApiKeyResponses`), and with the caller's own HOME that
    /// configuration is the user's `~/.claude.json`, which Agent Harbor does
    /// not write. `ANTHROPIC_AUTH_TOKEN` is sent as a bearer in the same
    /// API-billing mode without the question; a placeholder is never a
    /// credential, and the proxy that serves it replaces every account-bound
    /// header (`authorization` as well as `x-api-key`). A configured key keeps
    /// [`Self::vars`]. See `specs/Credentials-Management.md`
    /// § "Placeholder credentials and interactive Claude Code".
    pub fn placeholder_vars(&self) -> &'static [&'static str] {
        if *self == CLAUDE_API_KEY_ROLE {
            &[CLAUDE_PLACEHOLDER_VAR]
        } else {
            self.vars
        }
    }

    /// True when `name` is any accepted spelling of this role.
    fn contains(&self, name: &str) -> bool {
        self.vars.contains(&name) || self.equivalents.contains(&name)
    }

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
        "claude" => &[CLAUDE_API_KEY_ROLE],
        "codex" => &[CredentialRole {
            vars: &["OPENAI_API_KEY", "CODEX_API_KEY"],
            equivalents: &["OPENAI_API_KEY_FILE"],
        }],
        "copilot" => &[
            CredentialRole {
                vars: &["GH_TOKEN", "GITHUB_TOKEN"],
                equivalents: &["COPILOT_GITHUB_TOKEN", "GITHUB_COPILOT_TOKEN"],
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

/// The credential roles used by all in-process agent launchers.
///
/// [`credential_roles`] is intentionally coupled to the narrower `ah ask`
/// dispatch roster. Session and REST launchers support additional agents and
/// already use the explicit shared role constants above. Remote environment
/// reconstruction needs the union so alias suppression follows the same role
/// definitions as the launcher that ultimately starts the CLI.
pub fn launch_credential_roles(agent_name: &str) -> &'static [CredentialRole] {
    let roles = credential_roles(agent_name);
    if !roles.is_empty() {
        return roles;
    }

    match agent_name {
        "opencode" => &[OPENCODE_API_KEY_ROLE],
        "goose" | "qwen" => &[OPENAI_API_KEY_ROLE],
        "grok" => &[XAI_API_KEY_ROLE],
        "muse" => &[META_API_KEY_ROLE],
        "minimax-code" | "mcode" => &[MINIMAX_CODE_API_KEY_ROLE],
        "cursor" | "cursor-cli" | "cursor-gui" => &[CURSOR_API_KEY_ROLE],
        _ => &[],
    }
}

/// True when `name` is any accepted spelling of one of `agent_name`'s
/// credential roles.
///
/// This includes both variables Agent Harbor writes and equivalent forms it
/// only preserves. Launch boundaries that reconstruct an environment (for
/// example, inside a remote VM) must ask this shared table when a configured
/// credential suppresses ambient aliases; maintaining a second alias list at
/// that boundary would let the two precedence decisions drift apart.
pub fn is_credential_alias(agent_name: &str, name: &str) -> bool {
    launch_credential_roles(agent_name).iter().any(|role| role.contains(name))
}

/// True when `left` and `right` are spellings of the same credential role.
///
/// Agent-wide membership is not enough for precedence decisions: Copilot's
/// GitHub identity and BYOK provider key are both credentials, but configuring
/// one must not suppress an exported credential for the other.
pub fn credential_names_share_role(agent_name: &str, left: &str, right: &str) -> bool {
    launch_credential_roles(agent_name)
        .iter()
        .any(|role| role.contains(left) && role.contains(right))
}

/// Every agent whose credential variables are known here.
///
/// The companion of the base-URL mapping in `ah-cli`'s `agent_llm_env`: an
/// agent that can be pinned must also have its credential handled, and vice
/// versa.
pub const AGENTS_WITH_KNOWN_CREDENTIALS: &[&str] = &["claude", "codex", "copilot", "gemini", "amp"];

/// Read `name` from the process environment, treating blank as unset.
///
/// The default lookup for every launch path. Taken as a parameter elsewhere in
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
    credential_for_var_in_roles(credential_roles(agent_name), var, credential, exported)
}

/// The value to export for `var` when the caller supplies the role table.
///
/// This is the explicit-role companion to [`credential_for_var`]. It lets an
/// agent launcher that is not part of the `ah ask` dispatch roster apply the
/// exact same configured/operator/placeholder precedence without pretending
/// the dispatch surface supports that agent.
pub fn credential_for_var_in_roles(
    roles: &[CredentialRole],
    var: &str,
    credential: &AgentCredential,
    exported: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    match credential {
        AgentCredential::Inherit => None,
        // A deployment's own credential is a deliberate choice; it wins.
        AgentCredential::Configured(key) => Some(key.clone()),
        AgentCredential::Placeholder(key) => {
            let role = roles.iter().find(|role| role.vars.contains(&var))?;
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

/// True when the operator has already supplied `agent_name`'s credential — in
/// ANY form its CLI accepts, including forms Agent Harbor never writes.
///
/// This is the "explicit auth input" question, and it is asked for two
/// different decisions:
///
/// * which value goes into a credential variable ([`credential_for_var`]), and
/// * whether the launcher may project the developer's REAL agent home
///   (`~/.claude`, `~/.codex`, `~/.gemini`, …) into the session's isolated home.
///
/// The second is the fence M11 recorded as "CLAUDE's only": an explicit auth
/// input makes the launch self-contained, so copying shared real-home state
/// into it adds a second, unasked-for credential to a session that already has
/// one. Asking the question HERE — off the same role table that decides the
/// first — is what keeps the fence from being one agent wide.
pub fn operator_supplied_credential(
    agent_name: &str,
    exported: &dyn Fn(&str) -> Option<String>,
) -> bool {
    credential_roles(agent_name)
        .iter()
        .any(|role| role.is_supplied_by_operator(exported))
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
    credential_env_for_roles(credential_roles(agent_name), credential, exported)
}

/// Every credential variable to export for an explicit set of roles.
///
/// Most callers should use [`credential_env`]. This lower-level form exists
/// for production launch boundaries that support more agents than a
/// particular dispatch surface while still needing the exact same precedence
/// and alias-group semantics. Keeping the decision here prevents those
/// boundaries from reimplementing the placeholder-vs-configured distinction.
pub fn credential_env_for_roles(
    roles: &[CredentialRole],
    credential: &AgentCredential,
    exported: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    roles
        .iter()
        .flat_map(|role| role.vars.iter())
        .filter_map(|var| {
            credential_for_var_in_roles(roles, var, credential, exported)
                .map(|value| (var.to_string(), value))
        })
        .collect()
}

/// Apply one credential role at the child-process boundary.
///
/// This must run after generic per-launch environment variables have been
/// applied. [`AgentCredential::Configured`] removes every spelling of this
/// role from both the inherited environment and earlier
/// [`std::process::Command::env`] calls, then writes the configured value under
/// the role's writable names. It cannot affect an independent credential role
/// because the API accepts exactly one [`CredentialRole`].
///
/// [`AgentCredential::Placeholder`] writes the placeholder only when the
/// operator supplied no accepted form. When the operator did supply one
/// (under a placeholder or [`AgentCredential::Inherit`]), every spelling of
/// this role the operator exported is written onto the command under the name
/// the operator chose, with the value `exported` reports. The command does not
/// always get the parent's environment: the Linux local sandbox rebuilds it
/// from an allowlist that holds no credential, so an operator's key left to
/// inheritance never reached a sandboxed agent, which then answered "Not
/// logged in" (see [`credential_for_var`]: "leave it alone" has to mean "put
/// their value there"; `specs/Credentials-Management.md` § "Credential
/// Precedence for Proxied Agent Sessions", item 2). Only this role's
/// spellings are written, and none the command already sets, blanks or
/// removes (the launch's own decision, such as keeping a selected account
/// ahead of an ambient key); another agent's credential stays out.
pub fn apply_credential_role_to_command(
    command: &mut std::process::Command,
    role: CredentialRole,
    credential: &AgentCredential,
    exported: &dyn Fn(&str) -> Option<String>,
) {
    match credential {
        AgentCredential::Configured(value) => {
            for name in role.vars.iter().chain(role.equivalents.iter()) {
                command.env_remove(name);
            }
            for name in role.vars {
                command.env(name, value);
            }
        }
        AgentCredential::Placeholder(value) if !role.is_supplied_by_operator(exported) => {
            for name in role.placeholder_vars() {
                command.env(name, value);
            }
        }
        AgentCredential::Placeholder(_) | AgentCredential::Inherit => {
            for name in role.vars.iter().chain(role.equivalents.iter()) {
                // A spelling the launch already decided on (set, blanked or
                // removed on the command, e.g. to keep a selected account
                // ahead of an ambient key) stays as the launch decided.
                let decided = command.get_envs().any(|(key, _)| key == std::ffi::OsStr::new(name));
                if decided {
                    continue;
                }
                if let Some(theirs) = exported(name) {
                    command.env(name, theirs);
                }
            }
        }
    }
}

/// Every environment variable an agent CLI Agent Harbor launches reads a
/// provider credential from — the union of every agent's credential roles
/// ([`launch_credential_roles`]) and the further provider keys the
/// multi-provider agents (Goose, OpenCode) and the CLIs' alternative forms
/// read — plus the internal credential-storage override a launcher honours.
///
/// The SCRUB list: a launch that must hand an agent only ITS OWN credentials
/// removes every variable here that [`preserved_credential_env_vars`] does not
/// keep for that agent ([`unrelated_credential_env_vars`]). `ah review` did
/// this for each reviewer it launched; reviewers now launch through the
/// daemon, whose environment — for a daemon a CLI auto-started — is the
/// operator's whole shell.
pub const AGENT_CREDENTIAL_ENV_VARS: &[&str] = &[
    "AMP_API_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_API_KEY_FILE",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CODEX_API_KEY",
    "COPILOT_GITHUB_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "GEMINI_API_KEY",
    "GH_TOKEN",
    "GITHUB_COPILOT_TOKEN",
    "GITHUB_TOKEN",
    "GOOGLE_API_KEY",
    "GOOSE_ANTHROPIC_API_KEY",
    "GOOSE_GEMINI_API_KEY",
    "GOOSE_GOOGLE_API_KEY",
    "GOOSE_OPENAI_API_KEY",
    "GOOSE_OPENROUTER_API_KEY",
    "GOOSE_PROVIDER__API_KEY",
    "GROK_CODE_XAI_API_KEY",
    // MiniMax Code's Token Plan / endpoint key (`MINIMAX_CODE_API_KEY_ROLE`).
    "MCODE_PROVIDER_API_KEY",
    // Muse Code's Meta API key (`META_API_KEY_ROLE`).
    "META_API_KEY",
    "OPENAI_API_KEY",
    "OPENAI_API_KEY_FILE",
    "OPENCODE_API_KEY",
    // Goose's OpenRouter provider (G9, decision Q53).
    "OPENROUTER_API_KEY",
    "QWEN_API_KEY",
    "XAI_API_KEY",
    // `ah-cli`'s `agent::start::CREDENTIALS_STORAGE_OVERRIDE_ENV`: points a
    // launcher at a credential store other than the account's own.
    "_AH_INTERNAL_CREDENTIALS_STORAGE_PATH",
];

/// The credential variables `agent_name`'s CLI may read, which a scrubbed
/// launch keeps: every spelling of its credential roles
/// ([`launch_credential_roles`]) plus the further provider keys a
/// multi-provider agent selects among.
#[must_use]
pub fn preserved_credential_env_vars(agent_name: &str) -> Vec<&'static str> {
    let mut preserved: Vec<&'static str> = launch_credential_roles(agent_name)
        .iter()
        .flat_map(|role| role.vars.iter().chain(role.equivalents.iter()).copied())
        .collect();
    let extra: &[&'static str] = match agent_name {
        "goose" => &[
            "ANTHROPIC_API_KEY",
            "GOOGLE_API_KEY",
            "GEMINI_API_KEY",
            "GOOSE_OPENAI_API_KEY",
            "GOOSE_ANTHROPIC_API_KEY",
            "GOOSE_GOOGLE_API_KEY",
            "GOOSE_GEMINI_API_KEY",
            "GOOSE_OPENROUTER_API_KEY",
            "GOOSE_PROVIDER__API_KEY",
            "XAI_API_KEY",
            "OPENROUTER_API_KEY",
        ],
        "opencode" => &["GOOGLE_API_KEY", "GEMINI_API_KEY"],
        "qwen" => &["QWEN_API_KEY"],
        "copilot" => &["COPILOT_GITHUB_TOKEN", "GITHUB_COPILOT_TOKEN"],
        _ => &[],
    };
    for name in extra {
        if !preserved.contains(name) {
            preserved.push(name);
        }
    }
    preserved
}

/// The credential variables a launch of `agent_name` removes: every
/// [`AGENT_CREDENTIAL_ENV_VARS`] entry the agent does not read. An agent with
/// no known credentials keeps none of them.
#[must_use]
pub fn unrelated_credential_env_vars(agent_name: &str) -> Vec<&'static str> {
    let preserved = preserved_credential_env_vars(agent_name);
    AGENT_CREDENTIAL_ENV_VARS
        .iter()
        .copied()
        .filter(|name| !preserved.contains(name))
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// The operator's own credential is written onto the agent's command, under
    /// the spelling the operator chose, not left to inheritance: the Linux local
    /// sandbox rebuilds the agent's environment from an allowlist that holds no
    /// credential (`ah-cli`'s `build_sandbox_process_environment`), so an
    /// inherited key never reached a sandboxed agent, which answered "Not logged
    /// in" (`specs/Credentials-Management.md` § "Credential Precedence for
    /// Proxied Agent Sessions", item 2, and its "Transparent request capture
    /// changes no credential"). Holds for an inherit launch and for a
    /// placeholder launch the operator supplied a credential for; a spelling the
    /// operator did not export is not written, and a configured credential
    /// still displaces every spelling.
    #[test]
    #[serial_test::parallel(env)]
    fn the_operators_credential_is_written_onto_the_command_not_left_to_inheritance() {
        fn explicit(command: &std::process::Command) -> HashMap<String, Option<String>> {
            command
                .get_envs()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.map(|value| value.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        }
        let exported = lookup(&[
            ("ANTHROPIC_API_KEY", "sk-ant-the-operators-own"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat-the-operators-own"),
        ]);
        for credential in [
            AgentCredential::Inherit,
            AgentCredential::Placeholder("ah-proxy-managed".to_string()),
        ] {
            let mut command = std::process::Command::new("claude");
            apply_credential_role_to_command(
                &mut command,
                CLAUDE_API_KEY_ROLE,
                &credential,
                &exported,
            );
            let env = explicit(&command);
            assert_eq!(
                env.get("ANTHROPIC_API_KEY"),
                Some(&Some("sk-ant-the-operators-own".to_string())),
                "{credential:?}: the operator's key must be on the command: {env:?}"
            );
            assert_eq!(
                env.get("CLAUDE_CODE_OAUTH_TOKEN"),
                Some(&Some("sk-ant-oat-the-operators-own".to_string())),
                "{credential:?}: every spelling the operator exported: {env:?}"
            );
            assert!(
                !env.contains_key("ANTHROPIC_AUTH_TOKEN"),
                "{credential:?}: no spelling the operator did not export, and no \
                 placeholder beside a real credential: {env:?}"
            );
        }

        // A spelling the launch already decided (here blanked, as a launch
        // does to keep a selected account ahead of an ambient key) stays.
        let mut command = std::process::Command::new("claude");
        command.env("ANTHROPIC_API_KEY", "");
        command.env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        apply_credential_role_to_command(
            &mut command,
            CLAUDE_API_KEY_ROLE,
            &AgentCredential::Inherit,
            &exported,
        );
        let env = explicit(&command);
        assert_eq!(env.get("ANTHROPIC_API_KEY"), Some(&Some(String::new())));
        assert_eq!(env.get("CLAUDE_CODE_OAUTH_TOKEN"), Some(&None));

        // Nothing exported: an inherit launch writes nothing.
        let mut command = std::process::Command::new("claude");
        apply_credential_role_to_command(
            &mut command,
            CLAUDE_API_KEY_ROLE,
            &AgentCredential::Inherit,
            &lookup(&[]),
        );
        assert_eq!(command.get_envs().count(), 0);

        // A configured credential still displaces every spelling.
        let mut command = std::process::Command::new("claude");
        apply_credential_role_to_command(
            &mut command,
            CLAUDE_API_KEY_ROLE,
            &AgentCredential::Configured("deployment-key".to_string()),
            &exported,
        );
        let env = explicit(&command);
        assert_eq!(
            env.get("ANTHROPIC_API_KEY"),
            Some(&Some("deployment-key".to_string()))
        );
        assert_eq!(env.get("CLAUDE_CODE_OAUTH_TOKEN"), Some(&None));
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn copilots_github_identity_and_byok_key_are_separate_roles() {
        assert!(credential_names_share_role(
            "copilot",
            "GH_TOKEN",
            "GITHUB_TOKEN"
        ));
        assert!(credential_names_share_role(
            "copilot",
            "GITHUB_TOKEN",
            "COPILOT_GITHUB_TOKEN"
        ));
        assert!(!credential_names_share_role(
            "copilot",
            "GITHUB_TOKEN",
            "COPILOT_PROVIDER_API_KEY"
        ));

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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn inherit_writes_nothing() {
        for agent in AGENTS_WITH_KNOWN_CREDENTIALS {
            assert!(credential_env(agent, &AgentCredential::Inherit, &lookup(&[])).is_empty());
        }
    }

    /// An agent with no known mapping gets nothing rather than a guess.
    #[test]
    #[serial_test::parallel(env)]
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

    /// Every placeholder Agent Harbor issues is recognised AS a placeholder.
    ///
    /// A placeholder that is not on the list is one that can displace an
    /// operator's real credential, be shipped to a remote executor as if it
    /// were usable, and pass the Codex real-provider fence.
    #[test]
    #[serial_test::parallel(env)]
    fn every_ah_issued_placeholder_is_a_known_placeholder() {
        for issued in AH_ISSUED_PLACEHOLDER_API_KEYS {
            assert!(
                is_known_placeholder_api_key(issued),
                "{issued} is issued by Agent Harbor but is not on the known-placeholder list"
            );
            assert!(is_ah_issued_placeholder_api_key(issued));
        }
        // The generic test values are placeholders but are NOT AH-issued: they
        // travel with no endpoint of ours, so nothing may treat them as a
        // coherent credential for a remote launch.
        for generic in ["test-api-key", "mock-key"] {
            assert!(is_known_placeholder_api_key(generic));
            assert!(!is_ah_issued_placeholder_api_key(generic));
        }
        // Surrounding whitespace does not launder a placeholder into a key.
        assert!(is_known_placeholder_api_key("  default-key\n"));
        // …and a real credential is not caught by either.
        assert!(!is_known_placeholder_api_key("sk-ant-the-operators-own"));
        assert!(!is_ah_issued_placeholder_api_key(
            "sk-ant-the-operators-own"
        ));
    }

    /// The copy fence asks the SAME table as the variable decision, so an
    /// alternative credential form counts for both.
    #[test]
    #[serial_test::parallel(env)]
    fn an_operator_credential_in_any_form_counts_as_supplied() {
        for form in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY_FILE",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert!(
                is_credential_alias("claude", form),
                "{form} must stay in Claude's central alias group"
            );
            assert!(
                operator_supplied_credential("claude", &lookup(&[(form, "already-logged-in")])),
                "{form} is Claude's credential in one of the forms its CLI accepts"
            );
        }
        assert!(is_credential_alias("codex", "OPENAI_API_KEY_FILE"));
        assert!(credential_names_share_role(
            "codex",
            "OPENAI_API_KEY",
            "OPENAI_API_KEY_FILE"
        ));
        // One of Copilot's two roles is enough to count as "an explicit auth
        // input was given" for the copy fence — the developer named a
        // credential, so the session is not relying on projected home state.
        assert!(operator_supplied_credential(
            "copilot",
            &lookup(&[("GH_TOKEN", "ghp-theirs")])
        ));
        assert!(!operator_supplied_credential("claude", &lookup(&[])));
        assert!(!operator_supplied_credential(
            "claude",
            &lookup(&[("ANTHROPIC_API_KEY", "   ")])
        ));
        // An agent with no role table has no credential to have been supplied.
        assert!(!operator_supplied_credential(
            "bogus-agent",
            &lookup(&[("ANTHROPIC_API_KEY", "theirs")])
        ));
    }

    /// The roster and the table say the same thing.
    #[test]
    #[serial_test::parallel(env)]
    fn every_listed_agent_has_roles_and_every_role_belongs_to_a_listed_agent() {
        for agent in AGENTS_WITH_KNOWN_CREDENTIALS {
            assert!(
                !credential_roles(agent).is_empty(),
                "{agent} is listed but has no credential roles"
            );
        }

        for (agent, left, right) in [
            ("claude", "ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"),
            ("codex", "OPENAI_API_KEY", "CODEX_API_KEY"),
            ("gemini", "GEMINI_API_KEY", "GOOGLE_API_KEY"),
            ("opencode", "OPENAI_API_KEY", "OPENCODE_API_KEY"),
            ("grok", "XAI_API_KEY", "GROK_CODE_XAI_API_KEY"),
            ("cursor-cli", "CURSOR_API_KEY", "CURSOR_AUTH_TOKEN"),
            ("qwen", "OPENAI_API_KEY", "OPENAI_API_KEY"),
            ("goose", "OPENAI_API_KEY", "OPENAI_API_KEY"),
            ("amp", "AMP_API_KEY", "AMP_API_KEY"),
        ] {
            assert!(
                credential_names_share_role(agent, left, right),
                "{agent} launcher aliases {left} and {right} must share one role"
            );
        }
        assert!(!credential_names_share_role(
            "qwen",
            "OPENAI_API_KEY",
            "QWEN_API_KEY"
        ));
        assert!(!credential_names_share_role(
            "goose",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY"
        ));
        assert!(!credential_names_share_role(
            "opencode",
            "OPENAI_API_KEY",
            "GOOGLE_API_KEY"
        ));
    }

    /// Every credential an agent reads is kept for it and every other one is
    /// scrubbed — and the scrub list covers every spelling any agent's role
    /// table knows, so a credential cannot be added to a role and forgotten
    /// here.
    #[test]
    #[serial_test::parallel(env)]
    fn a_scrubbed_launch_keeps_only_the_agents_own_credentials() {
        let agents = [
            "claude",
            "codex",
            "copilot",
            "gemini",
            "amp",
            "opencode",
            "goose",
            "qwen",
            "grok",
            "muse",
            "minimax-code",
            "cursor-cli",
        ];
        for agent in agents {
            for role in launch_credential_roles(agent) {
                for name in role.vars.iter().chain(role.equivalents.iter()) {
                    assert!(
                        AGENT_CREDENTIAL_ENV_VARS.contains(name),
                        "{agent}'s {name} is missing from the scrub list"
                    );
                    assert!(
                        !unrelated_credential_env_vars(agent).contains(name),
                        "{agent} must keep its own {name}"
                    );
                }
            }
        }
        let gemini = unrelated_credential_env_vars("gemini");
        assert!(!gemini.contains(&"GEMINI_API_KEY"));
        assert!(!gemini.contains(&"GOOGLE_API_KEY"));
        for unrelated in [
            "OPENAI_API_KEY",
            "GITHUB_TOKEN",
            "ANTHROPIC_API_KEY",
            "XAI_API_KEY",
        ] {
            assert!(
                gemini.contains(&unrelated),
                "gemini must not see {unrelated}"
            );
        }
        let claude = unrelated_credential_env_vars("claude");
        assert!(!claude.contains(&"CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(claude.contains(&"GH_TOKEN"));
        assert!(claude.contains(&"_AH_INTERNAL_CREDENTIALS_STORAGE_PATH"));
        // Muse reads only its Meta key; every other provider's is scrubbed.
        let muse = unrelated_credential_env_vars("muse");
        assert!(!muse.contains(&"META_API_KEY"));
        assert!(muse.contains(&"OPENAI_API_KEY"));
        assert!(muse.contains(&"ANTHROPIC_API_KEY"));
        assert!(unrelated_credential_env_vars("claude").contains(&"META_API_KEY"));
        // MiniMax Code keeps only its own key, and no other agent sees it.
        let minimax = unrelated_credential_env_vars("minimax-code");
        assert!(!minimax.contains(&"MCODE_PROVIDER_API_KEY"));
        assert!(minimax.contains(&"ANTHROPIC_API_KEY"));
        assert!(unrelated_credential_env_vars("claude").contains(&"MCODE_PROVIDER_API_KEY"));
        // An agent with no known credential table keeps none.
        assert_eq!(
            unrelated_credential_env_vars("cloud-cursor").len(),
            AGENT_CREDENTIAL_ENV_VARS.len()
        );
    }
}
