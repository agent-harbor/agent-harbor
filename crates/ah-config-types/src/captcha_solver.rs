// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The captcha-solver provider of `ah browser` (`[captcha-solver]`;
//! `specs/Browser-Automation/Browser-Command.md` § "Solving a captcha",
//! BRW-AREQ3).
//!
//! ```toml
//! [captcha-solver]
//! provider = "example-solver"          # a name for the audit and the spend ledger
//! adapter = "http"                     # the generic HTTP wire format (the only adapter)
//! url = "https://solver.example.invalid/v1/solve"
//! credential = "vault:example-solver"  # optional: a vault service credential, never a value
//! currency = "USD"
//! monthly-cap-minor = 2000             # the most spent per calendar month (UTC), minor units
//! max-cost-per-solve-minor = 300       # reserved against the cap before each solve
//! timeout-secs = 120
//! ```
//!
//! **Nothing by default.** Without the section, or without `provider`, no
//! provider is configured and every captcha goes to the person (the handoff
//! of BRW-AREQ2). A provider is used only for a session that holds the
//! captcha capability (`solve_captcha`, APR-AREQ4); that check is the
//! daemon's browser host's, not this module's.
//!
//! **Who may configure it.** Only a layer that may widen a data-source key
//! ([`crate::policy_floor::data_source_layer_may_widen`]: the user's, the
//! organization's, the system's, the environment's and the command line's),
//! never a repository or workspace layer: a provider a repository named would
//! be a service chosen by the repository, receiving the pages the agent
//! browses and the organization's money. A section from another layer is
//! ignored and reported ([`CaptchaSolverResolution::ignored`]).
//!
//! **Fail-closed values.** Every key is checked once, here: a cap that does not
//! parse, a reservation larger than the cap, a URL with credentials, a query
//! or plain `http` to a non-loopback host, or a credential that is not a
//! vault reference is an error, never a provider without a cap.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data_sources::endpoints::CredentialReference;
use crate::policy_floor::{ScopeRef, data_source_layer_may_widen};

/// The configuration key of the section.
pub const CAPTCHA_SOLVER_KEY: &str = "captcha-solver";
/// The longest provider name (it names the spend ledger's entries).
pub const MAX_PROVIDER_NAME_LEN: usize = 64;
/// The longest `timeout-secs`.
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// The default `timeout-secs`.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// `adapter`: how Agent Harbor talks to the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CaptchaSolverAdapter {
    /// The generic HTTP wire format of Browser-Command.md § "Solving a
    /// captcha": one JSON `POST` per challenge, answered with the solution
    /// and the cost the provider charged.
    Http,
}

/// `[captcha-solver]` as authored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CaptchaSolverSection {
    /// The provider's name; absent: no provider (the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The adapter; required with `provider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<CaptchaSolverAdapter>,
    /// The provider's solve endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `vault:<name>`: the secret sent as `Authorization: Bearer <secret>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// The currency of the caps and of the costs the provider reports (ISO
    /// 4217).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// The monthly spend cap, in minor units of `currency`: the
    /// organization's cap in the organization's layer, the user's own in the
    /// user's layer ([`resolve_captcha_caps`]); in any other layer it is
    /// ignored and reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_cap_minor: Option<u64>,
    /// The most each member of the organization spends per month, in minor
    /// units; read from the organization's layer only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_cap_per_user_minor: Option<u64>,
    /// The most one solve may cost, reserved against the cap before the
    /// provider is called; required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_per_solve_minor: Option<u64>,
    /// How long one solve may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// The `[servers.<name>]` entry whose ledger the daemon reserves on
    /// ([`resolve_ledger_server`]); absent, the daemon's own ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_server: Option<String>,
}

/// A configured provider, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptchaSolverConfig {
    pub provider: String,
    pub adapter: CaptchaSolverAdapter,
    pub url: String,
    pub credential: Option<CredentialReference>,
    pub currency: String,
    /// The caps, each read from its own layer ([`resolve_captcha_caps`]).
    pub caps: CaptchaCaps,
    pub max_cost_per_solve_minor: u64,
    pub timeout_secs: u64,
}

/// The monthly caps of a provider, each read from the layer it belongs to
/// (`specs/Configuration.md` § `[captcha-solver]`): the organization's own
/// and its per-member cap from the organization's layer, the user's own from
/// the user's layer. The server checks each one that is set
/// (Browser-Command.md § "Solving a captcha", step 5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptchaCaps {
    /// The organization's monthly cap (`monthly-cap-minor` of its layer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_minor: Option<u64>,
    /// The organization's cap for each member
    /// (`monthly-cap-per-user-minor` of its layer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_member_minor: Option<u64>,
    /// The user's own monthly cap (`monthly-cap-minor` of the user's layer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_own_minor: Option<u64>,
}

impl CaptchaCaps {
    /// The requesting user's cap: the lower of their own cap and the
    /// organization's per-member cap, whichever are set.
    #[must_use]
    pub fn user_minor(&self) -> Option<u64> {
        match (self.user_own_minor, self.per_member_minor) {
            (Some(own), Some(member)) => Some(own.min(member)),
            (own, member) => own.or(member),
        }
    }

    /// The smallest cap that is set; `None`: no cap at all.
    #[must_use]
    pub fn smallest_minor(&self) -> Option<u64> {
        [self.organization_minor, self.user_minor()].into_iter().flatten().min()
    }
}

/// The layer tags whose `monthly-cap-minor` is the organization's cap and
/// which alone may set `monthly-cap-per-user-minor`: the organization's
/// configuration the server keeps (`Scope::DbOrg`).
pub const ORGANIZATION_LAYER_TAGS: &[&str] = &["db-org"];
/// The layer tags whose `monthly-cap-minor` is the user's own cap.
pub const USER_LAYER_TAGS: &[&str] = &["user"];

/// The keys a section may set without naming a provider: each is read from
/// its own layer ([`resolve_captcha_caps`], [`resolve_ledger_server`]).
const NON_PROVIDER_KEYS: &[&str] = &[
    "monthly-cap-minor",
    "monthly-cap-per-user-minor",
    "ledger-server",
];

/// The longest `[servers.<name>]` name `ledger-server` may give.
pub const MAX_LEDGER_SERVER_NAME_LEN: usize = 64;

/// The server whose ledger the daemon reserves on (`ledger-server`), from the
/// layers lowest precedence first, and one message per value ignored.
///
/// Only the organization's layer ([`ORGANIZATION_LAYER_TAGS`]) and the
/// user's ([`USER_LAYER_TAGS`]) may set it. Once the organization's layer
/// names one, no other layer may unset it or name another: a user's
/// configuration could otherwise take the daemon back to its own ledger and
/// spend past the organization's cap (manager decision of 2026-12-13). The
/// user's layer sets it only where the organization's is silent; a section
/// of the user's layer without the key leaves it as it is.
///
/// # Errors
///
/// A value that is not a catalog name (letters, digits, `-`, `_`, `.`).
pub fn resolve_ledger_server<'a>(
    layers: impl IntoIterator<Item = (ScopeRef, &'a Value)>,
) -> Result<(Option<String>, Vec<String>), String> {
    let mut organization: Option<String> = None;
    let mut user: Option<String> = None;
    let mut ignored = Vec::new();
    for (scope, document) in layers {
        let Some(raw) = document.get(CAPTCHA_SOLVER_KEY).and_then(|s| s.get("ledger-server"))
        else {
            continue;
        };
        let tag = scope.tag.as_str();
        let name = raw
            .as_str()
            .map(str::trim)
            .filter(|name| {
                !name.is_empty()
                    && name.len() <= MAX_LEDGER_SERVER_NAME_LEN
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
            .ok_or_else(|| {
                format!(
                    "[{CAPTCHA_SOLVER_KEY}] ledger-server in the {tag} layer must name a \
                     [servers.<name>] entry"
                )
            })?
            .to_string();
        if ORGANIZATION_LAYER_TAGS.contains(&tag) {
            organization = Some(name);
        } else if USER_LAYER_TAGS.contains(&tag) && data_source_layer_may_widen(&scope) {
            user = Some(name);
        } else {
            ignored.push(format!(
                "[{CAPTCHA_SOLVER_KEY}] ledger-server in the {tag} layer is ignored: only the \
                 organization's or the user's configuration names the ledger's server"
            ));
        }
    }
    match (organization, user) {
        (Some(organization), Some(user)) if user != organization => {
            ignored.push(format!(
                "[{CAPTCHA_SOLVER_KEY}] ledger-server \"{user}\" in the user layer is ignored: \
                 the organization's configuration names \"{organization}\""
            ));
            Ok((Some(organization), ignored))
        }
        (Some(organization), _) => Ok((Some(organization), ignored)),
        (None, user) => Ok((user, ignored)),
    }
}

/// The provider the layers configure, if any, and the sections ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptchaSolverResolution {
    /// `None`: no provider (the default).
    pub config: Option<CaptchaSolverConfig>,
    /// One message per layer whose section was ignored (a repository or
    /// workspace layer), for the caller to report.
    pub ignored: Vec<String>,
}

impl CaptchaSolverSection {
    /// Validate the section. `Ok(None)`: no provider.
    ///
    /// # Errors
    ///
    /// Any invalid or missing key of a configured provider; the message
    /// never repeats a credential value.
    pub fn validate(&self) -> Result<Option<CaptchaSolverConfig>, String> {
        let Some(provider) = self.provider.as_deref().map(str::trim) else {
            if self != &Self::default() {
                return Err(format!(
                    "[{CAPTCHA_SOLVER_KEY}] sets provider keys without `provider`; name the \
                     provider or remove the section"
                ));
            }
            return Ok(None);
        };
        let name_ok = !provider.is_empty()
            && provider.len() <= MAX_PROVIDER_NAME_LEN
            && provider
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !name_ok {
            return Err(format!(
                "[{CAPTCHA_SOLVER_KEY}] provider must be 1 to {MAX_PROVIDER_NAME_LEN} letters, \
                 digits, `-`, `_` or `.`"
            ));
        }
        let adapter = self
            .adapter
            .ok_or_else(|| format!("[{CAPTCHA_SOLVER_KEY}] adapter is required (\"http\")"))?;
        let url = self
            .url
            .as_deref()
            .ok_or_else(|| format!("[{CAPTCHA_SOLVER_KEY}] url is required"))?;
        validate_url(url)?;
        let credential = self
            .credential
            .as_deref()
            .map(|raw| {
                CredentialReference::parse(raw)
                    .map_err(|why| format!("[{CAPTCHA_SOLVER_KEY}] credential: {why}"))
            })
            .transpose()?;
        let currency = self
            .currency
            .as_deref()
            .map(str::trim)
            .filter(|c| c.len() == 3 && c.chars().all(|c| c.is_ascii_alphabetic()))
            .ok_or_else(|| {
                format!("[{CAPTCHA_SOLVER_KEY}] currency is required (three letters, ISO 4217)")
            })?
            .to_ascii_uppercase();
        let per_solve = self.max_cost_per_solve_minor.ok_or_else(|| {
            format!(
                "[{CAPTCHA_SOLVER_KEY}] max-cost-per-solve-minor is required: it is reserved \
                 against the caps before each solve"
            )
        })?;
        if per_solve == 0 {
            return Err(format!(
                "[{CAPTCHA_SOLVER_KEY}] max-cost-per-solve-minor must be at least 1"
            ));
        }
        let timeout_secs = self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if timeout_secs == 0 || timeout_secs > MAX_TIMEOUT_SECS {
            return Err(format!(
                "[{CAPTCHA_SOLVER_KEY}] timeout-secs must be from 1 to {MAX_TIMEOUT_SECS}"
            ));
        }
        Ok(Some(CaptchaSolverConfig {
            provider: provider.to_string(),
            adapter,
            url: url.to_string(),
            credential,
            currency,
            caps: CaptchaCaps::default(),
            max_cost_per_solve_minor: per_solve,
            timeout_secs,
        }))
    }
}

/// The caps the layers set, lowest precedence first, as `(scope, document)`
/// pairs, and one message per cap ignored: `monthly-cap-minor` counts only
/// in the organization's layer ([`ORGANIZATION_LAYER_TAGS`]) and the user's
/// ([`USER_LAYER_TAGS`]), `monthly-cap-per-user-minor` only in the
/// organization's. A later layer of the same kind replaces an earlier one's
/// cap. A cap that is not a non-negative integer is an error.
///
/// # Errors
///
/// A cap value that is not a non-negative integer.
pub fn resolve_captcha_caps<'a>(
    layers: impl IntoIterator<Item = (ScopeRef, &'a Value)>,
) -> Result<(CaptchaCaps, Vec<String>), String> {
    let mut caps = CaptchaCaps::default();
    let mut ignored = Vec::new();
    for (scope, document) in layers {
        let Some(section) = document.get(CAPTCHA_SOLVER_KEY) else {
            continue;
        };
        let tag = scope.tag.as_str();
        let organization = ORGANIZATION_LAYER_TAGS.contains(&tag);
        let user = USER_LAYER_TAGS.contains(&tag) && data_source_layer_may_widen(&scope);
        for (key, per_member) in [
            ("monthly-cap-minor", false),
            ("monthly-cap-per-user-minor", true),
        ] {
            let Some(raw) = section.get(key) else {
                continue;
            };
            let value = raw.as_u64().ok_or_else(|| {
                format!(
                    "[{CAPTCHA_SOLVER_KEY}] {key} in the {tag} layer must be a non-negative \
                     integer"
                )
            })?;
            match (per_member, organization, user) {
                (false, true, _) => caps.organization_minor = Some(value),
                (true, true, _) => caps.per_member_minor = Some(value),
                (false, false, true) => caps.user_own_minor = Some(value),
                (true, false, _) => ignored.push(format!(
                    "[{CAPTCHA_SOLVER_KEY}] {key} in the {tag} layer is ignored: only the \
                     organization's configuration caps its members"
                )),
                (false, false, false) => ignored.push(format!(
                    "[{CAPTCHA_SOLVER_KEY}] {key} in the {tag} layer is ignored: a monthly cap \
                     counts only in the organization's or the user's configuration"
                )),
            }
        }
    }
    Ok((caps, ignored))
}

/// `https://`, or `http://` to a loopback host only (a self-hosted solver or
/// a test fixture on this machine); no credentials, query or fragment.
fn validate_url(url: &str) -> Result<(), String> {
    let invalid = |why: &str| Err(format!("[{CAPTCHA_SOLVER_KEY}] url: {why}"));
    let (scheme, rest) = match url.split_once("://") {
        Some(parts) => parts,
        None => return invalid("must be an http(s) URL"),
    };
    if url.contains(['?', '#']) || url.chars().any(char::is_whitespace) {
        return invalid("must not carry a query, a fragment or whitespace");
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.contains('@') {
        return invalid("must not carry credentials; use `credential`");
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if host.is_empty() {
        return invalid("has no host");
    }
    match scheme.to_ascii_lowercase().as_str() {
        "https" => Ok(()),
        "http"
            if matches!(
                host.to_ascii_lowercase().as_str(),
                "127.0.0.1" | "localhost" | "::1"
            ) =>
        {
            Ok(())
        }
        "http" => invalid("plain http is allowed only to a loopback host; use https"),
        _ => invalid("must be an http(s) URL"),
    }
}

/// The provider the configuration layers name, lowest precedence first, as
/// `(scope, document)` pairs. A layer's `[captcha-solver]` replaces the one
/// before it as a whole (a provider's keys belong together); a layer that may
/// not widen is ignored and reported.
///
/// # Errors
///
/// The winning section does not parse or validate; a provider that is not
/// valid is an error, never "no cap".
pub fn resolve_captcha_solver<'a>(
    layers: impl IntoIterator<Item = (ScopeRef, &'a Value)>,
) -> Result<CaptchaSolverResolution, String> {
    let layers: Vec<(ScopeRef, &'a Value)> = layers.into_iter().collect();
    let mut winner: Option<(String, &Value)> = None;
    let mut ignored = Vec::new();
    for (scope, document) in layers.iter().cloned() {
        let Some(section) = document.get(CAPTCHA_SOLVER_KEY) else {
            continue;
        };
        // A section that sets only caps names no provider and replaces none:
        // its caps are read from its layer ([`resolve_captcha_caps`]).
        if section
            .as_object()
            .is_some_and(|keys| keys.keys().all(|key| NON_PROVIDER_KEYS.contains(&key.as_str())))
        {
            continue;
        }
        if !data_source_layer_may_widen(&scope) {
            ignored.push(format!(
                "[{CAPTCHA_SOLVER_KEY}] in the {} layer is ignored: only the user's or the \
                 organization's configuration may name a captcha solver",
                scope.tag
            ));
            continue;
        }
        winner = Some((scope.tag.clone(), section));
    }
    let config = match winner {
        None => None,
        Some((tag, section)) => {
            let section: CaptchaSolverSection = serde_json::from_value(section.clone())
                .map_err(|error| format!("[{CAPTCHA_SOLVER_KEY}] in the {tag} layer: {error}"))?;
            section.validate().map_err(|why| format!("{why} (in the {tag} layer)"))?
        }
    };
    let Some(mut config) = config else {
        return Ok(CaptchaSolverResolution {
            config: None,
            ignored,
        });
    };
    let (caps, caps_ignored) =
        resolve_captcha_caps(layers.iter().map(|(scope, document)| (scope.clone(), *document)))?;
    ignored.extend(caps_ignored);
    config.caps = caps;
    validate_caps(&config)?;
    Ok(CaptchaSolverResolution {
        config: Some(config),
        ignored,
    })
}

/// A provider has at least one cap, and `max-cost-per-solve-minor` fits the
/// smallest of them: it is reserved against each cap before each solve.
///
/// # Errors
///
/// No cap is set, or the reservation is above the smallest cap.
pub fn validate_caps(config: &CaptchaSolverConfig) -> Result<(), String> {
    let smallest = config.caps.smallest_minor().ok_or_else(|| {
        format!(
            "[{CAPTCHA_SOLVER_KEY}] a provider needs a monthly cap: monthly-cap-minor in the \
             organization's or the user's configuration, or monthly-cap-per-user-minor in the \
             organization's"
        )
    })?;
    if config.max_cost_per_solve_minor > smallest {
        return Err(format!(
            "[{CAPTCHA_SOLVER_KEY}] max-cost-per-solve-minor ({}) must not pass the smallest \
             monthly cap ({smallest})",
            config.max_cost_per_solve_minor
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::ConfigScopeTier;
    use serde_json::json;

    fn section() -> Value {
        json!({
            "provider": "fixture-solver",
            "adapter": "http",
            "url": "https://solver.example.invalid/v1/solve",
            "credential": "vault:fixture-solver",
            "currency": "usd",
            "monthly-cap-minor": 1000,
            "max-cost-per-solve-minor": 200,
        })
    }

    fn user(document: &Value) -> (ScopeRef, &Value) {
        (ScopeRef::new("user", ConfigScopeTier::Configured), document)
    }

    #[test]
    fn no_section_or_no_provider_is_no_provider() {
        let empty = json!({});
        let resolved = resolve_captcha_solver([user(&empty)]).unwrap();
        assert_eq!(resolved.config, None);
        let no_provider = json!({ CAPTCHA_SOLVER_KEY: {} });
        assert_eq!(
            resolve_captcha_solver([user(&no_provider)]).unwrap().config,
            None
        );
        let half = json!({ CAPTCHA_SOLVER_KEY: { "url": "https://x.example.invalid/" } });
        assert!(resolve_captcha_solver([user(&half)]).is_err());
    }

    #[test]
    fn a_valid_provider_resolves_with_its_cap() {
        let document = json!({ CAPTCHA_SOLVER_KEY: section() });
        let config = resolve_captcha_solver([user(&document)]).unwrap().config.unwrap();
        assert_eq!(config.provider, "fixture-solver");
        assert_eq!(config.currency, "USD");
        assert_eq!(config.caps.user_own_minor, Some(1000));
        assert_eq!(config.caps.organization_minor, None);
        assert_eq!(config.max_cost_per_solve_minor, 200);
        assert_eq!(config.timeout_secs, DEFAULT_TIMEOUT_SECS);
        assert_eq!(config.credential.unwrap().name, "fixture-solver");
    }

    #[test]
    fn a_repository_layer_cannot_name_a_provider() {
        let document = json!({ CAPTCHA_SOLVER_KEY: section() });
        for scope in [
            ScopeRef::new("repo", ConfigScopeTier::Configured),
            ScopeRef::new("workspace-file", ConfigScopeTier::Untrusted),
            ScopeRef::new("user", ConfigScopeTier::Untrusted),
        ] {
            let resolved = resolve_captcha_solver([(scope, &document)]).unwrap();
            assert_eq!(resolved.config, None);
            assert_eq!(resolved.ignored.len(), 1);
        }
    }

    #[test]
    fn invalid_values_are_errors_not_an_uncapped_provider() {
        let mut cases = Vec::new();
        for (key, value) in [
            ("monthly-cap-minor", Value::Null),
            ("max-cost-per-solve-minor", Value::Null),
            ("max-cost-per-solve-minor", json!(2000)),
            ("max-cost-per-solve-minor", json!(0)),
            ("currency", json!("dollars")),
            ("credential", json!("sk-live-secret-value")),
            ("url", json!("http://solver.example.invalid/solve")),
            ("url", json!("https://user:pw@solver.example.invalid/solve")),
            ("url", json!("https://solver.example.invalid/solve?key=x")),
            ("url", json!("ftp://solver.example.invalid/")),
            ("adapter", json!("other")),
            ("timeout-secs", json!(0)),
            ("unknown-key", json!(1)),
        ] {
            let mut section = section();
            if value.is_null() {
                section.as_object_mut().unwrap().remove(key);
            } else {
                section[key] = value;
            }
            cases.push((key, json!({ CAPTCHA_SOLVER_KEY: section })));
        }
        for (key, document) in &cases {
            let error = resolve_captcha_solver([user(document)])
                .expect_err(&format!("{key} must be refused"));
            assert!(!error.contains("sk-live-secret-value"), "{error}");
        }
    }

    #[test]
    fn plain_http_is_allowed_to_loopback_only() {
        for url in [
            "http://127.0.0.1:4100/solve",
            "http://localhost/solve",
            "http://[::1]:9/solve",
        ] {
            assert!(validate_url(url).is_ok(), "{url}");
        }
        assert!(validate_url("http://10.0.0.1/solve").is_err());
    }

    #[test]
    fn a_later_layer_replaces_the_section_as_a_whole() {
        let first = json!({ CAPTCHA_SOLVER_KEY: section() });
        let mut other = section();
        other["provider"] = json!("other-solver");
        other["monthly-cap-minor"] = json!(500);
        let second = json!({ CAPTCHA_SOLVER_KEY: other });
        let config = resolve_captcha_solver([
            user(&first),
            (
                ScopeRef::new("command-line", ConfigScopeTier::InvokingUser),
                &second,
            ),
        ])
        .unwrap();
        let ignored = config.ignored.clone();
        let config = config.config.unwrap();
        assert_eq!(config.provider, "other-solver");
        // The caps come from their own layers: the command line's is not one.
        assert_eq!(config.caps.user_own_minor, Some(1000));
        assert!(
            ignored
                .iter()
                .any(|m| m.contains("monthly-cap-minor in the command-line layer")),
            "{ignored:?}"
        );
    }

    fn org(document: &Value) -> (ScopeRef, &Value) {
        (
            ScopeRef::new("db-org", ConfigScopeTier::Configured),
            document,
        )
    }

    #[test]
    fn each_cap_comes_from_its_own_layer() {
        let organization = json!({ CAPTCHA_SOLVER_KEY: {
            "monthly-cap-minor": 5000, "monthly-cap-per-user-minor": 800 } });
        let mut mine = section();
        mine["monthly-cap-minor"] = json!(1000);
        let user_doc = json!({ CAPTCHA_SOLVER_KEY: mine });
        let resolved = resolve_captcha_solver([org(&organization), user(&user_doc)]).unwrap();
        let caps = resolved.config.unwrap().caps;
        assert_eq!(caps.organization_minor, Some(5000));
        assert_eq!(caps.per_member_minor, Some(800));
        assert_eq!(caps.user_own_minor, Some(1000));
        // The user's cap is the lower of their own and the per-member cap.
        assert_eq!(caps.user_minor(), Some(800));
        assert_eq!(caps.smallest_minor(), Some(800));
    }

    #[test]
    fn a_per_member_cap_outside_the_organization_layer_is_ignored_and_reported() {
        let mut mine = section();
        mine["monthly-cap-per-user-minor"] = json!(50);
        let user_doc = json!({ CAPTCHA_SOLVER_KEY: mine });
        let resolved = resolve_captcha_solver([user(&user_doc)]).unwrap();
        assert_eq!(resolved.config.unwrap().caps.per_member_minor, None);
        assert!(
            resolved
                .ignored
                .iter()
                .any(|m| m.contains("monthly-cap-per-user-minor in the user layer")),
            "{:?}",
            resolved.ignored
        );
    }

    #[test]
    fn the_organizations_ledger_server_cannot_be_unset_or_redirected_by_a_user() {
        let organization = json!({ CAPTCHA_SOLVER_KEY: { "ledger-server": "hub" } });
        let elsewhere = json!({ CAPTCHA_SOLVER_KEY: { "ledger-server": "other" } });
        let silent = json!({ CAPTCHA_SOLVER_KEY: { "monthly-cap-minor": 100 } });
        let (server, ignored) =
            resolve_ledger_server([org(&organization), user(&elsewhere)]).unwrap();
        assert_eq!(server.as_deref(), Some("hub"));
        assert!(
            ignored.iter().any(|m| m.contains("\"other\" in the user layer")),
            "{ignored:?}"
        );
        let (server, ignored) = resolve_ledger_server([org(&organization), user(&silent)]).unwrap();
        assert_eq!(server.as_deref(), Some("hub"));
        assert!(ignored.is_empty());
        // Where the organization is silent, the user's layer names it.
        let (server, _) = resolve_ledger_server([user(&elsewhere)]).unwrap();
        assert_eq!(server.as_deref(), Some("other"));
        // Another layer never does.
        let (server, ignored) = resolve_ledger_server([(
            ScopeRef::new("command-line", ConfigScopeTier::InvokingUser),
            &elsewhere,
        )])
        .unwrap();
        assert_eq!(server, None);
        assert_eq!(ignored.len(), 1);
        let bad = json!({ CAPTCHA_SOLVER_KEY: { "ledger-server": "https://hub.example" } });
        assert!(resolve_ledger_server([org(&bad)]).is_err());
    }

    #[test]
    fn a_section_of_caps_only_keeps_the_organizations_provider() {
        let mut provider = section();
        provider.as_object_mut().unwrap().remove("monthly-cap-minor");
        provider["monthly-cap-minor"] = json!(5000);
        let organization = json!({ CAPTCHA_SOLVER_KEY: provider });
        let mine = json!({ CAPTCHA_SOLVER_KEY: { "monthly-cap-minor": 400 } });
        let config = resolve_captcha_solver([org(&organization), user(&mine)])
            .unwrap()
            .config
            .unwrap();
        assert_eq!(config.provider, "fixture-solver");
        assert_eq!(config.caps.organization_minor, Some(5000));
        assert_eq!(config.caps.user_own_minor, Some(400));
    }

    #[test]
    fn the_reservation_must_fit_the_smallest_cap() {
        let organization = json!({ CAPTCHA_SOLVER_KEY: { "monthly-cap-per-user-minor": 150 } });
        let user_doc = json!({ CAPTCHA_SOLVER_KEY: section() });
        let error = resolve_captcha_solver([org(&organization), user(&user_doc)]).unwrap_err();
        assert!(error.contains("smallest monthly cap (150)"), "{error}");
        // A provider with no cap in any of its layers is an error.
        let mut uncapped = section();
        uncapped.as_object_mut().unwrap().remove("monthly-cap-minor");
        let system = json!({ CAPTCHA_SOLVER_KEY: uncapped });
        assert!(
            resolve_captcha_solver([(
                ScopeRef::new("system", ConfigScopeTier::Configured),
                &system
            )])
            .is_err()
        );
    }
}
