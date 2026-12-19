// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Key-shaped account onboarding: probe, then seal
//! (`specs/Account-Onboarding.md` §"Probe-then-seal", milestone OB3).
//!
//! The library behind `ah accounts add <provider>` for the coding-plan
//! providers (the Kimi Code membership, the Kimi API Platform, Z.ai GLM and
//! MiniMax), whose durable credential is a dashboard-minted API key
//! (`specs/Subscription-Model.md` §"Coding-plan providers"). One call
//! ([`onboard_key`]):
//!
//! 1. checks the submission against the plan's recipe (the key, then every
//!    required companion such as MiniMax's `group_id`) and refuses a missing
//!    field **before any request**, naming the dashboard to mint it from;
//! 2. refuses a label already holding a different key unless the caller asks
//!    to replace it, and is a no-op (`changed: false`) for the same key;
//! 3. **probes** the provider once with the key, at the endpoint that plan's
//!    key is for:
//!    * a plan with a usage endpoint of its own is probed through its Rank-2
//!      limit collector (`ah_account_limits::api_collectors`), so the
//!      endpoint, the auth header and the parser have one implementation;
//!    * a plan without one (the Kimi Code membership) is probed by the
//!      Anthropic-compatible key check against its own
//!      `ANTHROPIC_BASE_URL` (`ah_account_limits::key_check`). It is never
//!      probed against another product of the same vendor: a Kimi Code key
//!      sent to the Kimi API Platform's balance endpoint comes back 401, and
//!      refusing a valid membership key is the bug this split fixes;
//! 4. seals the key only if the provider accepted it: as an OpenCode account
//!    payload keyed by the models.dev provider id, the shape the collectors
//!    already read (`crate::account_limits::account_ref`).
//!
//! A refused key (401/403) is **never** sealed. A provider that cannot be
//! reached refuses the import too, unless the caller opted out of the probe
//! (`--no-probe`, sealed as unverified). A 2xx answer the parser does not
//! know (shape drift) means the key was accepted: it is sealed, and the
//! limits are reported unknown.
//!
//! No error, outcome or `Debug` output carries the key.

use std::collections::BTreeMap;
use std::fmt;

use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicCompatibleKeyCheck, CollectContext,
    CollectError, CollectedLimits, LimitProvider, MinimaxRemainsCollector,
    MoonshotBalanceCollector, WindowStatus, ZaiQuotaLimitCollector, model::CredentialKindFact,
};
use ah_domain_types::AgentSoftware;
use ah_subscriptions::ProviderFamily;
use ah_subscriptions::coding_plan::{
    CodingPlanRecipe, KIMI_CODE_KEY_CHECK_MODEL, MINIMAX_REGION_CHINA, MINIMAX_REGION_COMPANION,
    recipe_for, validate_companions, validate_optional_companions,
};
use async_trait::async_trait;
use chrono::Utc;
use serde::Serialize;

use crate::config::CredentialsConfig;
use crate::kind::CredentialKind;
use crate::registry::AccountRegistry;
use crate::types::{Account, AccountStatus};

/// The coding-plan providers `ah accounts add` onboards with a pasted key.
///
/// Moonshot sells **two** products whose keys look alike and are not
/// interchangeable, so each is its own plan here
/// (`specs/Account-Onboarding.md` §"Provider catalog"):
///
/// * [`KeyPlan::Kimi`] — the Kimi Code membership, the coding-plan
///   subscription, minted in the Kimi Code console;
/// * [`KeyPlan::KimiPlatform`] — the Kimi API Platform, pay-as-you-go,
///   minted at `platform.moonshot.ai`.
///
/// Each provider's own endpoints refuse the other's key with 401, which is
/// why they can never share one plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyPlan {
    /// The Kimi Code membership (`kimi`): Anthropic-compatible against
    /// `api.kimi.ai/coding`, no usage endpoint.
    Kimi,
    /// The Kimi API Platform (`kimi-platform`, also spelled `moonshot`):
    /// pay-as-you-go, with a prepaid balance to read.
    KimiPlatform,
    /// Z.ai GLM Coding Plan.
    Zai,
    /// MiniMax Token Plan (key plus `group_id`).
    Minimax,
}

impl KeyPlan {
    /// Every plan.
    pub const ALL: [KeyPlan; 4] = [
        KeyPlan::Kimi,
        KeyPlan::KimiPlatform,
        KeyPlan::Zai,
        KeyPlan::Minimax,
    ];

    /// The plan of a canonical descriptor provider key (`kimi`,
    /// `kimi-platform`, `zai`, `minimax`, as `GET
    /// /api/v1/login-capabilities/{provider}` names them). The server's
    /// `canonical_provider` folds the aliases (`moonshot`, `moonshotai`, …)
    /// onto these before this is called.
    pub fn from_provider(key: &str) -> Option<Self> {
        match key {
            "kimi" => Some(KeyPlan::Kimi),
            "kimi-platform" => Some(KeyPlan::KimiPlatform),
            "zai" => Some(KeyPlan::Zai),
            "minimax" => Some(KeyPlan::Minimax),
            _ => None,
        }
    }

    /// The canonical provider key.
    pub fn provider(self) -> &'static str {
        match self {
            KeyPlan::Kimi => "kimi",
            KeyPlan::KimiPlatform => "kimi-platform",
            KeyPlan::Zai => "zai",
            KeyPlan::Minimax => "minimax",
        }
    }

    /// The OpenCode `auth.json` member the key is sealed under (for a
    /// global-region key; [`Self::opencode_member_for`] reads the region).
    ///
    /// For the three plans models.dev lists, it is the models.dev id of the
    /// plan, which `account_ref_for` looks for: Z.ai's `zai-coding-plan` and
    /// MiniMax's `minimax-coding-plan` (the Token Plan's id; `minimax` is the
    /// pay-as-you-go one on the same endpoint, which accounts sealed before
    /// MiniMax Code campaign M22 still use and the readers still accept). The
    /// Kimi Code membership has no models.dev id, so it has a member of its
    /// own, `kimi-code`, read as its own credential family and limit provider
    /// (milestone AL32) — never as the Kimi API Platform's, whose balance
    /// endpoint refuses a membership key.
    pub fn opencode_member(self) -> &'static str {
        match self {
            KeyPlan::Kimi => "kimi-code",
            KeyPlan::KimiPlatform => "moonshotai",
            KeyPlan::Zai => "zai-coding-plan",
            KeyPlan::Minimax => "minimax-coding-plan",
        }
    }

    /// The OpenCode member for a key with these companions: a China-region
    /// MiniMax key (`region=cn`) is sealed under models.dev's
    /// `minimax-cn-coding-plan` (`api.minimax.cn`), every other key under
    /// [`Self::opencode_member`].
    pub fn opencode_member_for(self, companions: &BTreeMap<String, String>) -> &'static str {
        if self == KeyPlan::Minimax && Self::is_china_region(companions) {
            "minimax-cn-coding-plan"
        } else {
            self.opencode_member()
        }
    }

    /// Whether the companions name the China region
    /// ([`MINIMAX_REGION_COMPANION`] `cn`).
    fn is_china_region(companions: &BTreeMap<String, String>) -> bool {
        companions
            .get(MINIMAX_REGION_COMPANION)
            .is_some_and(|region| region.trim().eq_ignore_ascii_case(MINIMAX_REGION_CHINA))
    }

    /// The limit provider the sealed key resolves to. Each Kimi product has
    /// its own (milestone AL32), because each one's endpoints refuse the
    /// other's key.
    pub fn limit_provider(self) -> LimitProvider {
        match self {
            KeyPlan::Kimi => LimitProvider::KimiCode,
            KeyPlan::KimiPlatform => LimitProvider::Moonshot,
            KeyPlan::Zai => LimitProvider::Zai,
            KeyPlan::Minimax => LimitProvider::Minimax,
        }
    }

    /// The plan's recipe: companions, dashboards, the usage endpoint and the
    /// Anthropic-compatible base.
    pub fn recipe(self) -> &'static CodingPlanRecipe {
        let family = match self {
            KeyPlan::Kimi => ProviderFamily::KimiCode,
            KeyPlan::KimiPlatform => ProviderFamily::Moonshot,
            KeyPlan::Zai => ProviderFamily::Zai,
            KeyPlan::Minimax => ProviderFamily::MiniMax,
        };
        recipe_for(family).expect("every KeyPlan has a coding-plan recipe")
    }

    /// The dashboard where the key is minted (re-mint and upgrade guidance).
    pub fn dashboard(self) -> &'static str {
        self.recipe().dashboard_urls.first().copied().unwrap_or_default()
    }

    /// The header the plan's own documentation presents its key in, and how
    /// the probe therefore sends it.
    ///
    /// The Kimi products document `ANTHROPIC_API_KEY`, which an Anthropic
    /// client sends as `x-api-key`. The two with a usage endpoint of their
    /// own document `Authorization: Bearer`, which is what their collectors
    /// send ([`ah_account_limits::api_collectors`]).
    fn key_header(self, key: &str) -> (String, String) {
        match self {
            KeyPlan::Kimi => ("x-api-key".to_string(), key.to_string()),
            _ => ("authorization".to_string(), format!("Bearer {key}")),
        }
    }
}

/// What the operator (or an agent) submitted. The key is held only here and
/// never printed: `Debug` redacts it.
#[derive(Clone)]
pub struct KeySubmission {
    /// The plan.
    pub plan: KeyPlan,
    /// The account label (a policy key; keep it stable).
    pub label: String,
    /// The API key.
    pub api_key: String,
    /// Companion fields (`group_id`), by descriptor field name.
    pub companions: BTreeMap<String, String>,
    /// Whether to probe the provider before sealing (`--no-probe` clears it).
    pub probe: bool,
    /// Whether a different key already under `label` may be replaced.
    pub replace: bool,
}

impl fmt::Debug for KeySubmission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeySubmission")
            .field("plan", &self.plan)
            .field("label", &self.label)
            .field("api_key", &"<redacted>")
            .field("companions", &self.companions)
            .field("probe", &self.probe)
            .field("replace", &self.replace)
            .finish()
    }
}

/// How the key was checked.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProbeStatus {
    /// The provider accepted the key. `limits_known` is false when the answer
    /// did not parse (shape drift) or states no reading (MiniMax today).
    Verified {
        /// Windows the probe read.
        windows: usize,
        /// Whether any window carries a known status.
        limits_known: bool,
    },
    /// Sealed without a probe (`--no-probe`); the first use or the limits
    /// sweep verifies it.
    Unverified,
    /// The same key was already sealed under the label; nothing was done.
    Unchanged,
}

/// Why onboarding refused. The messages name the dashboard to act on and
/// never contain the key.
#[derive(Debug, thiserror::Error)]
pub enum OnboardError {
    /// A required field is missing or blank; no request was made.
    #[error("{field} is required for {provider}; find it at {help_url}")]
    MissingField {
        /// The provider key.
        provider: &'static str,
        /// The descriptor field name.
        field: String,
        /// Where to find it.
        help_url: &'static str,
    },
    /// A field holds a value the provider's method does not accept; no
    /// request was made.
    #[error("{field} for {provider} must be one of: {allowed}")]
    InvalidField {
        /// The provider key.
        provider: &'static str,
        /// The descriptor field name.
        field: String,
        /// The accepted values, comma-separated.
        allowed: String,
    },
    /// The provider refused the key; nothing was sealed.
    #[error(
        "{provider} refused this key; nothing was stored. Create a new API key at {help_url} \
         and add it again. Your plan itself is unchanged."
    )]
    KeyRefused {
        /// The provider key.
        provider: &'static str,
        /// The dashboard to re-mint at.
        help_url: &'static str,
    },
    /// The provider could not be asked; nothing was sealed.
    #[error(
        "could not check the key with {provider} ({detail}); nothing was stored. Retry, or pass \
         --no-probe to store it unverified"
    )]
    ProbeUnavailable {
        /// The provider key.
        provider: &'static str,
        /// What failed (no response text).
        detail: String,
    },
    /// The label already holds a different key.
    #[error(
        "account '{label}' already holds a different {provider} key; pass --replace to replace it"
    )]
    LabelTaken {
        /// The provider key.
        provider: &'static str,
        /// The label.
        label: String,
    },
    /// The pasted value is not shaped like the token the provider's tool
    /// prints; nothing was stored. The message never contains the value.
    #[error(
        "the value is not a {provider} setup token (`claude setup-token` prints one that starts \
         with `sk-ant-`); nothing was stored"
    )]
    MalformedToken {
        /// The provider key.
        provider: &'static str,
    },
    /// The label is an alias of another account.
    #[error("'{label}' is already used as an account alias")]
    AliasTaken {
        /// The label.
        label: String,
    },
    /// The caller's pre-seal step (an initial account policy, OB4) failed;
    /// nothing was sealed.
    #[error("{0}; the key was not stored")]
    BeforeSeal(String),
    /// Reading or writing the registry or the credential file failed.
    #[error(transparent)]
    Credentials(#[from] crate::error::Error),
}

/// What [`onboard_key`] did. Serialized as the `--json` object of `ah accounts add`
/// (`specs/Account-Onboarding.md`: camelCase, e.g. `credentialKind`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnboardOutcome {
    /// The account label.
    pub label: String,
    /// The provider key.
    pub provider: &'static str,
    /// The registry identifier (`opencode:<label>`).
    pub account_id: String,
    /// Always `api_key` here.
    pub method: &'static str,
    /// Always `static-key`.
    pub credential_kind: &'static str,
    /// How the key was checked.
    pub probe: ProbeStatus,
    /// Whether anything was written.
    pub changed: bool,
}

/// A pre-minted Claude setup token submitted as text (`POST /api/v1/accounts`
/// with the `setup_token` method and its `token` field). The token is held
/// only here and never printed: `Debug` redacts it.
#[derive(Clone)]
pub struct SetupTokenSubmission {
    /// The account label (a policy key; keep it stable).
    pub label: String,
    /// The `claude setup-token` output.
    pub token: String,
    /// Whether a different token already under `label` may be replaced.
    pub replace: bool,
}

impl fmt::Debug for SetupTokenSubmission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupTokenSubmission")
            .field("label", &self.label)
            .field("token", &"<redacted>")
            .field("replace", &self.replace)
            .finish()
    }
}

/// The prefix every token `claude setup-token` prints carries.
const CLAUDE_SETUP_TOKEN_PREFIX: &str = "sk-ant-";

/// Approximate lifetime stamped on a stored setup token (the real expiry is
/// inside the token; this metadata only drives refresh urgency), the same as
/// `ah credentials mint` stamps.
const CLAUDE_SETUP_TOKEN_APPROX_DAYS: i64 = 365;

/// Whether `token` has the shape of a Claude setup token.
fn looks_like_setup_token(token: &str) -> bool {
    token.starts_with(CLAUDE_SETUP_TOKEN_PREFIX)
        && token.len() >= 20
        && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Store a pre-minted Claude setup token as a shared `LongLivedIssuedToken`
/// account (`specs/Account-Onboarding.md` OB5, `setup_token` method).
///
/// This never runs `claude setup-token`: minting needs the operator's
/// terminal and browser (`specs/Hard-Credential-Enrollment-and-Transfer.md`
/// section 1.5.2), so the daemon only accepts a token that was minted
/// elsewhere. It is not probed (a probe spends model quota; the first use or
/// `ah credentials verify` checks it), so the outcome is
/// [`ProbeStatus::Unverified`]. The same token under the label is a no-op
/// (`changed: false`); a different one is refused unless `replace` is set.
pub async fn onboard_setup_token(
    config: &CredentialsConfig,
    submission: &SetupTokenSubmission,
) -> Result<OnboardOutcome, OnboardError> {
    let provider = "claude";
    let label = submission.label.trim().to_string();
    let token = submission.token.trim();
    if token.is_empty() {
        return Err(OnboardError::MissingField {
            provider,
            field: "token".into(),
            help_url: "https://code.claude.com/docs/en/authentication",
        });
    }
    if !looks_like_setup_token(token) {
        return Err(OnboardError::MalformedToken { provider });
    }
    let expires_at = (Utc::now() + chrono::Duration::days(CLAUDE_SETUP_TOKEN_APPROX_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let payload = crate::login_driver::setup_token_credential_json(
        &crate::login_driver::CapturedCredential {
            provider: provider.to_string(),
            access_token: token.to_string(),
            expires_at: Some(expires_at),
            mint_count: None,
        },
    );

    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let existing = registry.find_account_by_name_and_agent(&label, &AgentSoftware::Claude).await;
    if existing.is_none() && registry.is_alias_taken(&label).await {
        return Err(OnboardError::AliasTaken { label });
    }
    let outcome = |changed: bool| OnboardOutcome {
        label: label.clone(),
        provider,
        account_id: format!("{}:{label}", AgentSoftware::Claude.cli_arg()),
        method: "setup_token",
        credential_kind: CredentialKind::LongLivedIssuedToken.as_str(),
        probe: if changed {
            ProbeStatus::Unverified
        } else {
            ProbeStatus::Unchanged
        },
        changed,
    };
    if let Some(account) = &existing {
        if account.encrypted {
            return Err(crate::error::Error::Encryption(
                "this account is encrypted; replace it with `ah credentials` instead".into(),
            )
            .into());
        }
        let stored = crate::storage::read_account_credentials(config, account, None).await.ok();
        let same = stored
            .as_ref()
            .and_then(|stored| stored[crate::login_driver::CLAUDE_SETUP_TOKEN_ENV].as_str())
            == Some(token);
        if same {
            return Ok(outcome(false));
        }
        if !submission.replace {
            return Err(OnboardError::LabelTaken { provider, label });
        }
    }

    let mut account =
        existing.unwrap_or_else(|| Account::new(label.clone(), AgentSoftware::Claude));
    account.status = AccountStatus::Active;
    account.last_used = Utc::now();
    account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
    crate::storage::write_account_credentials(config, &account, &payload, None, None).await?;
    registry
        .remove_account_by_name_and_agent(&label, &AgentSoftware::Claude)
        .await?;
    registry.add_account(account).await?;
    registry.save().await?;
    Ok(outcome(true))
}

/// The one request the probe makes. A trait so the CLI uses the production
/// collectors and the tests a loopback provider.
#[async_trait]
pub trait KeyProbe: Send + Sync {
    /// Ask the provider about `account`, whose only header is the key as the
    /// bearer.
    async fn probe(
        &self,
        plan: KeyPlan,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError>;
}

/// The production probe: the plan's Rank-2 collector, or its
/// Anthropic-compatible key check, against the provider's own origin — or
/// against `base_url` (a test fixture) for every plan.
#[derive(Clone, Debug, Default)]
pub struct CollectorProbe {
    base_url: Option<String>,
}

impl CollectorProbe {
    /// Against the providers' origins (the daemon's collectors, including
    /// their `test-support` loopback overrides).
    pub fn new() -> Self {
        Self::default()
    }

    /// Against `base_url` for every plan.
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
        }
    }
}

#[async_trait]
impl KeyProbe for CollectorProbe {
    async fn probe(
        &self,
        plan: KeyPlan,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let base = self.base_url.as_deref();
        match plan {
            // The membership has no usage endpoint: the key is checked on
            // the Messages API it is minted for, at its own base URL.
            KeyPlan::Kimi => {
                let api = plan
                    .recipe()
                    .anthropic_api
                    .expect("the Kimi Code recipe declares its Anthropic-compatible base");
                let base = base.unwrap_or(api.base_url);
                AnthropicCompatibleKeyCheck::new(base, KIMI_CODE_KEY_CHECK_MODEL)
                    .check(account, ctx)
                    .await
            }
            KeyPlan::KimiPlatform => {
                let collector = base
                    .map(MoonshotBalanceCollector::with_base_url)
                    .unwrap_or_else(MoonshotBalanceCollector::for_daemon);
                collector.collect(account, ctx).await
            }
            KeyPlan::Zai => {
                let collector = base
                    .map(ZaiQuotaLimitCollector::with_base_url)
                    .unwrap_or_else(ZaiQuotaLimitCollector::for_daemon);
                collector.collect(account, ctx).await
            }
            KeyPlan::Minimax => {
                let collector = base
                    .map(MinimaxRemainsCollector::with_base_url)
                    .unwrap_or_else(MinimaxRemainsCollector::for_daemon);
                collector.collect(account, ctx).await
            }
        }
    }
}

/// The OpenCode payload member of a key and its companions.
fn payload_member(submission: &KeySubmission) -> serde_json::Value {
    let mut member = serde_json::Map::new();
    member.insert("type".into(), "api".into());
    member.insert("key".into(), submission.api_key.trim().into());
    for (name, value) in &submission.companions {
        let value = value.trim();
        // The region is matched case-insensitively; it is stored as spelled
        // in the recipe.
        let value = if name == MINIMAX_REGION_COMPANION {
            value.to_ascii_lowercase()
        } else {
            value.to_string()
        };
        member.insert(name.clone(), value.into());
    }
    serde_json::json!({ submission.plan.opencode_member_for(&submission.companions): member })
}

/// Map a probe's answer to a status, or the refusal it means.
fn probe_status(
    plan: KeyPlan,
    answer: Result<CollectedLimits, CollectError>,
) -> Result<ProbeStatus, OnboardError> {
    let provider = plan.provider();
    match answer {
        Ok(collected) => Ok(ProbeStatus::Verified {
            windows: collected.windows.len(),
            limits_known: collected
                .windows
                .iter()
                .any(|window| window.values.status != WindowStatus::Unknown),
        }),
        // The provider authenticated the key but answered a shape the parser
        // does not know: the key is good, the limits are unknown.
        Err(CollectError::Drift { .. }) => Ok(ProbeStatus::Verified {
            windows: 0,
            limits_known: false,
        }),
        Err(
            CollectError::Invalid { .. } | CollectError::SignedOut | CollectError::NoUsageScope,
        ) => Err(OnboardError::KeyRefused {
            provider,
            help_url: plan.dashboard(),
        }),
        Err(other) => Err(OnboardError::ProbeUnavailable {
            provider,
            // The collector's errors carry no key or body text (AL20/AL29).
            detail: other.to_string(),
        }),
    }
}

/// A step [`onboard_key_with`] runs after the provider accepted the key and
/// before it is sealed, given the account's policy token
/// (`opencode:<label>`). An error stops the seal.
pub type BeforeSeal<'a> = &'a (dyn Fn(&str) -> Result<(), String> + Send + Sync);

/// Probe, then seal (module docs). `now_ms` is the probe's clock.
pub async fn onboard_key(
    config: &CredentialsConfig,
    submission: &KeySubmission,
    prober: &dyn KeyProbe,
    now_ms: i64,
) -> Result<OnboardOutcome, OnboardError> {
    onboard_key_with(config, submission, prober, now_ms, None).await
}

/// [`onboard_key`] with a pre-seal step (`specs/Account-Onboarding.md`
/// §"Initial policy", OB4): `ah accounts add --only` writes the account's
/// policy here, so the account never exists without its restriction, and a
/// key the provider refused leaves no policy behind. The step also runs when
/// the same key is already stored, so re-running the command applies a
/// policy it did not have.
pub async fn onboard_key_with(
    config: &CredentialsConfig,
    submission: &KeySubmission,
    prober: &dyn KeyProbe,
    now_ms: i64,
    before_seal: Option<BeforeSeal<'_>>,
) -> Result<OnboardOutcome, OnboardError> {
    let plan = submission.plan;
    let provider = plan.provider();
    let recipe = plan.recipe();
    let label = submission.label.trim().to_string();

    // 1. Fields, before any request.
    if submission.api_key.trim().is_empty() {
        return Err(OnboardError::MissingField {
            provider,
            field: "api_key".into(),
            help_url: plan.dashboard(),
        });
    }
    validate_companions(recipe, &submission.companions).map_err(|missing| {
        OnboardError::MissingField {
            provider,
            field: missing.field.to_string(),
            help_url: missing.dashboard_url,
        }
    })?;
    validate_optional_companions(recipe, &submission.companions).map_err(|invalid| {
        OnboardError::InvalidField {
            provider,
            field: invalid.field.to_string(),
            allowed: invalid.allowed.join(", "),
        }
    })?;
    let payload = payload_member(submission);

    // 2. The label.
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let existing = registry.find_account_by_name_and_agent(&label, &AgentSoftware::Opencode).await;
    if existing.is_none() && registry.is_alias_taken(&label).await {
        return Err(OnboardError::AliasTaken { label });
    }
    let outcome = |probe: ProbeStatus, changed: bool| OnboardOutcome {
        label: label.clone(),
        provider,
        account_id: format!("{}:{label}", AgentSoftware::Opencode.cli_arg()),
        method: "api_key",
        credential_kind: "static-key",
        probe,
        changed,
    };
    if let Some(account) = &existing {
        let stored = crate::storage::read_account_credentials(config, account, None).await.ok();
        if stored.as_ref() == Some(&payload) {
            if let Some(step) = before_seal {
                step(&format!("{}:{label}", AgentSoftware::Opencode.cli_arg()))
                    .map_err(OnboardError::BeforeSeal)?;
            }
            return Ok(outcome(ProbeStatus::Unchanged, false));
        }
        if !submission.replace {
            return Err(OnboardError::LabelTaken { provider, label });
        }
    }

    // 3. The probe. The collectors read the international origins only
    // (`ah_account_limits::bodies`), which refuse a China-region MiniMax key
    // (a separate account), so such a key is sealed unverified.
    let china_minimax =
        plan == KeyPlan::Minimax && KeyPlan::is_china_region(&submission.companions);
    let probe = if submission.probe && !china_minimax {
        let reference = AccountRef {
            account_id: format!("opencode:{label}"),
            agent: AgentSoftware::Opencode,
            account_name: label.clone(),
            limit_provider: plan.limit_provider(),
            credential_kind: Some(CredentialKindFact::StaticKey),
            headers: AccountHeaders::new([plan.key_header(submission.api_key.trim())]),
            access_expires_at_ms: None,
            oauth_scopes: None,
            google_cloud_project: None,
            browser_profile: None,
        };
        let ctx = CollectContext {
            device_id: "ah-accounts-add".into(),
            now_ms,
        };
        probe_status(plan, prober.probe(plan, &reference, &ctx).await)?
    } else {
        ProbeStatus::Unverified
    };

    // 4. The caller's pre-seal step, then the seal.
    if let Some(step) = before_seal {
        step(&format!("{}:{label}", AgentSoftware::Opencode.cli_arg()))
            .map_err(OnboardError::BeforeSeal)?;
    }
    let mut account =
        existing.unwrap_or_else(|| Account::new(label.clone(), AgentSoftware::Opencode));
    account.status = AccountStatus::Active;
    account.last_used = Utc::now();
    account.credential_kind = Some(CredentialKind::StaticKey);
    let kdf = if account.encrypted {
        // An encrypted account cannot be re-sealed without its passphrase;
        // the CLI does not offer encryption for keys yet.
        return Err(crate::error::Error::Encryption(
            "this account is encrypted; replace it with `ah credentials` instead".into(),
        )
        .into());
    } else {
        None
    };
    crate::storage::write_account_credentials(config, &account, &payload, None, kdf).await?;
    // Replacing keeps the account's identity (created time, aliases) and
    // refreshes its entry.
    registry
        .remove_account_by_name_and_agent(&label, &AgentSoftware::Opencode)
        .await?;
    registry.add_account(account).await?;
    registry.save().await?;
    Ok(outcome(probe, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cred_test_server::usage::{UsageFixture, UsageReply, UsageScript};
    use ah_cred_test_server::{AppState, ServerConfig};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    const NOW_MS: i64 = 1_800_000_000_000;
    const KEY: &str = "OB3MARKER-token-plan-key-71fd";

    struct Fixture {
        state: AppState,
        probe: CollectorProbe,
        task: tokio::task::JoinHandle<()>,
    }

    impl Fixture {
        async fn start() -> Self {
            let state = AppState::new(ServerConfig::default());
            let (addr, task) = ah_cred_test_server::serve(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                state.clone(),
            )
            .await
            .expect("serve the fixture provider");
            Self {
                state,
                probe: CollectorProbe::with_base_url(format!("http://{addr}")),
                task,
            }
        }

        fn calls(&self, key: &str) -> u64 {
            self.state.usage_calls().get(key).copied().unwrap_or(0)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn config(root: &std::path::Path) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(root.to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    fn submission(plan: KeyPlan, label: &str, companions: &[(&str, &str)]) -> KeySubmission {
        KeySubmission {
            plan,
            label: label.into(),
            api_key: KEY.into(),
            companions: companions.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            probe: true,
            replace: false,
        }
    }

    fn assert_no_key(text: &str) {
        assert!(!text.contains("OB3MARKER"), "the key leaked: {text}");
    }

    /// OB3: a MiniMax key with its group id is probed once and sealed as an
    /// OpenCode `minimax-coding-plan` member (MiniMax Code campaign M22), which
    /// the limits collector then reads back
    /// with the limit provider `minimax`; the outcome (and its JSON) carries
    /// no key.
    #[tokio::test]
    async fn minimax_key_and_group_are_probed_then_sealed_where_the_collector_reads_them() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        let sub = submission(KeyPlan::Minimax, "minimax", &[("group_id", "OB3-group-1")]);

        let outcome = onboard_key(&config, &sub, &fixture.probe, NOW_MS).await.expect("sealed");
        assert_eq!(fixture.calls("minimax"), 1, "one probe");
        assert!(outcome.changed);
        assert_eq!(outcome.account_id, "opencode:minimax");
        // MiniMax states no used share yet (AL29), so its limits are unknown.
        assert_eq!(
            outcome.probe,
            ProbeStatus::Verified {
                windows: 2,
                limits_known: false
            }
        );
        let json = serde_json::to_string(&outcome).expect("json");
        assert_no_key(&json);
        assert_no_key(&format!("{outcome:?} {sub:?}"));

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent("minimax", &AgentSoftware::Opencode)
            .await
            .expect("registered");
        assert_eq!(account.credential_kind, Some(CredentialKind::StaticKey));
        let stored = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("stored");
        assert_eq!(stored["minimax-coding-plan"]["key"], KEY);
        assert_eq!(stored["minimax-coding-plan"]["group_id"], "OB3-group-1");
        assert!(
            stored.get("minimax").is_none(),
            "not the pay-as-you-go member"
        );
        let reference = crate::account_limits::account_ref::account_ref_for(&config, &account)
            .await
            .expect("a collector reference");
        assert_eq!(reference.limit_provider, LimitProvider::Minimax);
    }

    /// MiniMax Code campaign M22: a China-region MiniMax key (`region=cn`,
    /// any case) is sealed under models.dev's `minimax-cn-coding-plan`
    /// without a probe (the remains collector reads the international origin
    /// only, which refuses it), and a region outside `global` / `cn` is
    /// refused before any request.
    #[tokio::test]
    async fn a_china_region_minimax_key_is_sealed_under_its_own_member_unprobed() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        let sub = submission(
            KeyPlan::Minimax,
            "minimax-cn",
            &[("group_id", "M22-group"), ("region", " CN ")],
        );
        let outcome = onboard_key(&config, &sub, &fixture.probe, NOW_MS).await.expect("sealed");
        assert_eq!(
            fixture.calls("minimax"),
            0,
            "no probe of the international origin"
        );
        assert_eq!(outcome.probe, ProbeStatus::Unverified);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent("minimax-cn", &AgentSoftware::Opencode)
            .await
            .expect("registered");
        let stored = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("stored");
        assert_eq!(stored["minimax-cn-coding-plan"]["key"], KEY);
        assert_eq!(stored["minimax-cn-coding-plan"]["region"], "cn");
        assert!(stored.get("minimax-coding-plan").is_none());

        let bad = submission(
            KeyPlan::Minimax,
            "minimax-eu",
            &[("group_id", "g"), ("region", "eu")],
        );
        let err = onboard_key(&config, &bad, &fixture.probe, NOW_MS).await.expect_err("refused");
        assert!(
            matches!(&err, OnboardError::InvalidField { field, .. } if field == "region"),
            "{err}"
        );
        assert_eq!(
            err.to_string(),
            "region for minimax must be one of: global, cn"
        );
        assert_eq!(fixture.calls("minimax"), 0);
    }

    /// A key the provider refuses (401, and 403) is not sealed, and the error
    /// names the dashboard to re-mint at.
    #[tokio::test]
    async fn a_refused_key_is_never_sealed() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        for status in [401, 403] {
            fixture.state.set_usage_script(UsageScript::default().with(
                UsageFixture::Moonshot,
                UsageReply {
                    status,
                    ..UsageReply::json(serde_json::json!({"error": "invalid"}))
                },
            ));
            let error = onboard_key(
                &config,
                &submission(KeyPlan::KimiPlatform, "kimi-platform", &[]),
                &fixture.probe,
                NOW_MS,
            )
            .await
            .expect_err("refused");
            assert!(
                matches!(error, OnboardError::KeyRefused { .. }),
                "{status}: {error:?}"
            );
            let text = error.to_string();
            assert!(text.contains("https://platform.moonshot.ai"), "{text}");
            assert_no_key(&text);
        }
        let registry = AccountRegistry::new(config);
        registry.load().await.expect("registry");
        assert!(registry.all_accounts().await.is_empty(), "nothing sealed");
    }

    /// A missing companion is refused before any request; so is a blank key.
    #[tokio::test]
    async fn a_missing_group_id_is_refused_before_any_request() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        let error = onboard_key(
            &config,
            &submission(KeyPlan::Minimax, "m", &[]),
            &fixture.probe,
            NOW_MS,
        )
        .await
        .expect_err("no group id");
        assert!(
            matches!(&error, OnboardError::MissingField { field, .. } if field == "group_id"),
            "{error:?}"
        );
        assert!(error.to_string().contains("platform.minimax.io"));
        let mut blank = submission(KeyPlan::Zai, "z", &[]);
        blank.api_key = "  ".into();
        let error = onboard_key(&config, &blank, &fixture.probe, NOW_MS).await.expect_err("blank");
        assert!(matches!(&error, OnboardError::MissingField { field, .. } if field == "api_key"));
        assert!(fixture.state.usage_calls().is_empty(), "no request at all");
    }

    /// Idempotence: the same key again is `changed: false` with no probe; a
    /// different key is refused without `replace` and stored with it.
    #[tokio::test]
    async fn re_adding_is_idempotent_and_replacing_needs_consent() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        let first = submission(KeyPlan::Zai, "glm", &[]);
        onboard_key(&config, &first, &fixture.probe, NOW_MS).await.expect("first");
        assert_eq!(fixture.calls("zai"), 1);

        let again = onboard_key(&config, &first, &fixture.probe, NOW_MS).await.expect("again");
        assert!(!again.changed);
        assert_eq!(again.probe, ProbeStatus::Unchanged);
        assert_eq!(fixture.calls("zai"), 1, "no probe for an unchanged key");

        let mut other = first.clone();
        other.api_key = "OB3MARKER-second-key".into();
        let error = onboard_key(&config, &other, &fixture.probe, NOW_MS).await.expect_err("taken");
        assert!(
            matches!(error, OnboardError::LabelTaken { .. }),
            "{error:?}"
        );
        assert_no_key(&error.to_string());

        other.replace = true;
        let replaced =
            onboard_key(&config, &other, &fixture.probe, NOW_MS).await.expect("replaced");
        assert!(replaced.changed);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent("glm", &AgentSoftware::Opencode)
            .await
            .expect("still one account");
        let stored = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("stored");
        assert_eq!(stored["zai-coding-plan"]["key"], "OB3MARKER-second-key");
        assert_eq!(registry.all_accounts().await.len(), 1);
    }

    /// An unreachable provider refuses the import unless the probe is
    /// skipped, which seals it unverified; a drifted answer is an accepted
    /// key with unknown limits.
    #[tokio::test]
    async fn unreachable_needs_no_probe_and_drift_still_seals() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let nowhere = CollectorProbe::with_base_url("http://127.0.0.1:9");
        let error = onboard_key(
            &config,
            &submission(KeyPlan::Kimi, "k", &[]),
            &nowhere,
            NOW_MS,
        )
        .await
        .expect_err("unreachable");
        assert!(
            matches!(error, OnboardError::ProbeUnavailable { .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains("--no-probe"));

        let mut offline = submission(KeyPlan::Kimi, "k", &[]);
        offline.probe = false;
        let outcome = onboard_key(&config, &offline, &nowhere, NOW_MS).await.expect("unverified");
        assert_eq!(outcome.probe, ProbeStatus::Unverified);

        let fixture = Fixture::start().await;
        fixture.state.set_usage_script(
            UsageScript::default().with(UsageFixture::Zai, UsageReply::drifted()),
        );
        let outcome = onboard_key(
            &config,
            &submission(KeyPlan::Zai, "z", &[]),
            &fixture.probe,
            NOW_MS,
        )
        .await
        .expect("drift is an accepted key");
        assert_eq!(
            outcome.probe,
            ProbeStatus::Verified {
                windows: 0,
                limits_known: false
            }
        );
    }

    /// OB4: the pre-seal step runs after the provider accepted the key and
    /// before the seal (it sees no account yet), never for a refused key, and
    /// again for an unchanged key; a failing step stores nothing.
    #[tokio::test]
    async fn the_pre_seal_step_runs_between_probe_and_seal() {
        use std::sync::Mutex;
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        let seen: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
        let sealed_path =
            crate::storage::credential_file_path(&config, "kimi", &AgentSoftware::Opencode, false)
                .expect("path");
        let step = |token: &str| -> Result<(), String> {
            // Whether the key was already sealed when the step ran.
            seen.lock().expect("lock").push((token.to_string(), sealed_path.exists()));
            Ok(())
        };

        let sub = submission(KeyPlan::Kimi, "kimi", &[]);
        onboard_key_with(&config, &sub, &fixture.probe, NOW_MS, Some(&step))
            .await
            .expect("sealed");
        assert_eq!(
            *seen.lock().expect("lock"),
            vec![("opencode:kimi".to_string(), false)],
            "the step ran before the seal"
        );
        assert!(sealed_path.exists(), "and the seal followed");

        // Unchanged: the step runs again (a policy can be added later).
        onboard_key_with(&config, &sub, &fixture.probe, NOW_MS, Some(&step))
            .await
            .expect("again");
        assert_eq!(seen.lock().expect("lock").len(), 2);

        // A refused key never reaches the step.
        fixture.state.set_usage_script(UsageScript::default().with(
            UsageFixture::Zai,
            UsageReply {
                status: 401,
                ..UsageReply::json(serde_json::json!({}))
            },
        ));
        let refused = submission(KeyPlan::Zai, "glm", &[]);
        assert!(
            onboard_key_with(&config, &refused, &fixture.probe, NOW_MS, Some(&step))
                .await
                .is_err()
        );
        assert_eq!(
            seen.lock().expect("lock").len(),
            2,
            "no step for a refused key"
        );

        // A failing step stores nothing.
        let failing =
            |_: &str| -> Result<(), String> { Err("the policy layer is read-only".into()) };
        let mm = submission(KeyPlan::Minimax, "mm", &[("group_id", "g")]);
        let error = onboard_key_with(&config, &mm, &fixture.probe, NOW_MS, Some(&failing))
            .await
            .expect_err("step failed");
        assert!(matches!(error, OnboardError::BeforeSeal(_)), "{error:?}");
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        assert!(
            registry
                .find_account_by_name_and_agent("mm", &AgentSoftware::Opencode)
                .await
                .is_none(),
            "nothing sealed"
        );
    }

    #[test]
    fn every_plan_maps_to_a_recipe_member_and_provider() {
        for plan in KeyPlan::ALL {
            assert_eq!(KeyPlan::from_provider(plan.provider()), Some(plan));
            assert!(plan.dashboard().starts_with("https://"));
            assert!(!plan.opencode_member().is_empty());
        }
        assert_eq!(KeyPlan::from_provider("claude"), None);

        // Moonshot's two products never share a member, a provider key or a
        // console: one key in one of them must not be read as the other.
        assert_ne!(
            KeyPlan::Kimi.opencode_member(),
            KeyPlan::KimiPlatform.opencode_member()
        );
        assert_ne!(KeyPlan::Kimi.dashboard(), KeyPlan::KimiPlatform.dashboard());
        assert_eq!(KeyPlan::Kimi.opencode_member(), "kimi-code");
        assert_eq!(KeyPlan::KimiPlatform.opencode_member(), "moonshotai");
    }

    /// OB7: a Kimi Code membership key is checked on the Messages API of its
    /// own base URL — one minimal request — and is **never** sent to the
    /// Kimi API Platform's balance endpoint, which refuses it with 401.
    /// This is the regression: the membership key the operator holds used to
    /// be reported invalid because it was probed at `platform.moonshot.ai`.
    #[tokio::test]
    async fn a_kimi_code_membership_key_is_checked_on_its_own_messages_api() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        let sub = submission(KeyPlan::Kimi, "kimi", &[]);

        let outcome = onboard_key(&config, &sub, &fixture.probe, NOW_MS).await.expect("sealed");
        assert!(outcome.changed);
        assert_eq!(outcome.account_id, "opencode:kimi");
        // The membership publishes no usage endpoint, so nothing is read.
        assert_eq!(
            outcome.probe,
            ProbeStatus::Verified {
                windows: 0,
                limits_known: false
            }
        );
        assert_eq!(
            fixture.state.usage_calls().get("moonshot"),
            None,
            "the membership key must never reach the platform's balance endpoint"
        );

        // One minimal Messages request: one token, one message, the plan's
        // own model id, and the API version.
        let requests = fixture.state.messages_requests();
        assert_eq!(requests.len(), 1, "exactly one check");
        assert_eq!(requests[0].max_tokens, Some(1));
        assert_eq!(requests[0].model.as_deref(), Some("kimi-for-coding"));
        assert_eq!(requests[0].messages, Some(1));
        assert_eq!(requests[0].anthropic_version.as_deref(), Some("2023-06-01"));
        assert_no_key(&serde_json::to_string(&outcome).expect("json"));

        // Sealed under its own member, which no limit collector reads.
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent("kimi", &AgentSoftware::Opencode)
            .await
            .expect("registered");
        let stored = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("stored");
        assert_eq!(stored["kimi-code"]["key"], KEY);
        assert!(stored.get("moonshotai").is_none());
        let reference = crate::account_limits::account_ref::account_ref_for(&config, &account)
            .await
            .expect("a collector reference");
        assert_eq!(
            reference.limit_provider,
            LimitProvider::KimiCode,
            "the membership is its own limit provider, never the platform's"
        );
        assert_eq!(
            reference.headers.get("x-api-key"),
            None,
            "the stored payload presents its key the collectors' way, as a bearer"
        );
    }

    /// The membership key is presented as `x-api-key`, the header its own
    /// documentation gives (`ANTHROPIC_API_KEY`), and a 401 there refuses the
    /// import naming the Kimi Code console — not Moonshot's platform.
    #[tokio::test]
    async fn a_refused_membership_key_names_the_kimi_code_console() {
        use ah_cred_test_server::inference::{InferenceReply, InferenceScript};

        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        fixture.state.set_inference_script(InferenceScript {
            by_credential: [(
                KEY.to_string(),
                InferenceReply {
                    status: 401,
                    headers: Vec::new(),
                    account: Some("kimi-code".into()),
                    body: None,
                },
            )]
            .into_iter()
            .collect(),
            default_reply: None,
        });

        let error = onboard_key(
            &config,
            &submission(KeyPlan::Kimi, "kimi", &[]),
            &fixture.probe,
            NOW_MS,
        )
        .await
        .expect_err("refused");
        assert!(
            matches!(error, OnboardError::KeyRefused { .. }),
            "{error:?}"
        );
        let text = error.to_string();
        assert!(text.contains("https://www.kimi.com/code/console"), "{text}");
        assert!(
            !text.contains("moonshot"),
            "a membership key is not re-minted at the platform: {text}"
        );
        assert_no_key(&text);
        // The fixture answered the key it was scripted for, which is how it
        // knows the check presented it (as `x-api-key`).
        assert_eq!(
            fixture.state.inference_calls().get("kimi-code").copied(),
            Some(1)
        );

        let registry = AccountRegistry::new(config);
        registry.load().await.expect("registry");
        assert!(registry.all_accounts().await.is_empty(), "nothing sealed");
    }

    /// A gateway that validates the request after authenticating it (a model
    /// id this tier does not serve) has still accepted the key: a 400 must
    /// not throw a valid membership key away.
    #[tokio::test]
    async fn a_validated_but_rejected_request_still_proves_the_key() {
        use ah_cred_test_server::inference::{InferenceReply, InferenceScript};

        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        fixture.state.set_inference_script(InferenceScript {
            by_credential: BTreeMap::new(),
            default_reply: Some(InferenceReply {
                status: 400,
                headers: Vec::new(),
                account: None,
                body: None,
            }),
        });

        let outcome = onboard_key(
            &config,
            &submission(KeyPlan::Kimi, "kimi", &[]),
            &fixture.probe,
            NOW_MS,
        )
        .await
        .expect("a 400 is not a refusal of the key");
        assert!(outcome.changed);
    }

    /// A freshly sealed coding-plan key names its limit provider at once,
    /// before any collection has recorded a window
    /// (`ah_credentials::account_limits::stored_limit_provider`, which the
    /// REST listing falls back to). Without it the row would read "no limit
    /// source" with no Refresh button until the first sweep, for an account
    /// whose provider was known the moment it was stored.
    ///
    /// Each Kimi product names its own: the membership `kimi-code` and the
    /// platform `moonshot` (milestone AL32). Neither can be read as the
    /// other, because each one's endpoints refuse the other's key.
    #[tokio::test]
    async fn a_sealed_coding_plan_key_names_its_limit_provider_before_any_window() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;

        let expected = [
            (KeyPlan::Zai, "glm", Some(LimitProvider::Zai)),
            (KeyPlan::Minimax, "mm", Some(LimitProvider::Minimax)),
            (
                KeyPlan::KimiPlatform,
                "kimi-platform",
                Some(LimitProvider::Moonshot),
            ),
            // Milestone AL32: the membership has a provider of its own, so
            // its row names Kimi Code rather than "other providers".
            (KeyPlan::Kimi, "kimi", Some(LimitProvider::KimiCode)),
        ];
        for (plan, label, _) in expected {
            let companions: &[(&str, &str)] = if plan == KeyPlan::Minimax {
                &[("group_id", "g-1")]
            } else {
                &[]
            };
            let mut sub = submission(plan, label, companions);
            // No probe: the point is what a *stored* key resolves to, with
            // nothing collected yet.
            sub.probe = false;
            onboard_key(&config, &sub, &fixture.probe, NOW_MS).await.expect("sealed");
        }
        assert!(
            fixture.state.usage_calls().is_empty() && fixture.state.messages_requests().is_empty(),
            "no probe was made"
        );

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        for (plan, label, provider) in expected {
            let account = registry
                .find_account_by_name_and_agent(label, &AgentSoftware::Opencode)
                .await
                .unwrap_or_else(|| panic!("{label} is registered"));
            assert_eq!(
                crate::account_limits::stored_limit_provider(&config, &account).await,
                provider,
                "{:?} ({label})",
                plan
            );
        }
    }

    /// The pay-as-you-go platform keeps its balance endpoint: its key is
    /// sealed where the `moonshot.balance` collector reads it, with the
    /// limit provider `moonshot`, and no Messages request is made.
    #[tokio::test]
    async fn a_kimi_platform_key_is_checked_on_the_balance_endpoint() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let fixture = Fixture::start().await;
        let sub = submission(KeyPlan::KimiPlatform, "kimi-platform", &[]);

        let outcome = onboard_key(&config, &sub, &fixture.probe, NOW_MS).await.expect("sealed");
        assert_eq!(fixture.calls("moonshot"), 1, "one balance read");
        assert!(
            fixture.state.messages_requests().is_empty(),
            "a platform key spends no inference"
        );
        assert!(matches!(outcome.probe, ProbeStatus::Verified { .. }));

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent("kimi-platform", &AgentSoftware::Opencode)
            .await
            .expect("registered");
        let stored = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("stored");
        assert_eq!(stored["moonshotai"]["key"], KEY);
        let reference = crate::account_limits::account_ref::account_ref_for(&config, &account)
            .await
            .expect("a collector reference");
        assert_eq!(reference.limit_provider, LimitProvider::Moonshot);
    }

    const SETUP_TOKEN: &str = "sk-ant-oat01-OB5MARKER-pasted-setup-token-0001";

    fn token_submission(label: &str, token: &str, replace: bool) -> SetupTokenSubmission {
        SetupTokenSubmission {
            label: label.into(),
            token: token.into(),
            replace,
        }
    }

    /// OB5 `setup_token`: a pasted token is stored as a shared
    /// `LongLivedIssuedToken` that classifies the same way; the outcome, its
    /// JSON and the submission's `Debug` carry no token; the same token again
    /// changes nothing; a different one needs `replace`.
    #[tokio::test]
    async fn a_pasted_setup_token_is_stored_as_a_shared_long_lived_token() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let sub = token_submission("work", SETUP_TOKEN, false);

        let outcome = onboard_setup_token(&config, &sub).await.expect("stored");
        assert!(outcome.changed);
        assert_eq!(outcome.account_id, "claude:work");
        assert_eq!(outcome.method, "setup_token");
        assert_eq!(outcome.credential_kind, "long-lived-issued-token");
        assert_eq!(outcome.probe, ProbeStatus::Unverified);
        let shown = format!(
            "{outcome:?} {sub:?} {}",
            serde_json::to_string(&outcome).unwrap()
        );
        assert!(!shown.contains("OB5MARKER"), "the token leaked: {shown}");

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent("work", &AgentSoftware::Claude)
            .await
            .expect("registered");
        assert_eq!(
            account.credential_kind,
            Some(CredentialKind::LongLivedIssuedToken)
        );
        let stored = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("stored");
        assert_eq!(stored["CLAUDE_CODE_OAUTH_TOKEN"], SETUP_TOKEN);
        assert_eq!(
            CredentialKind::classify_deep(&AgentSoftware::Claude, &stored),
            CredentialKind::LongLivedIssuedToken,
            "the registry label and the payload agree"
        );

        let again = onboard_setup_token(&config, &sub).await.expect("idempotent");
        assert!(!again.changed);
        assert_eq!(again.probe, ProbeStatus::Unchanged);

        let other = token_submission("work", "sk-ant-oat01-OB5MARKER-another-token-0002", false);
        let refused = onboard_setup_token(&config, &other).await.expect_err("label taken");
        assert!(
            matches!(refused, OnboardError::LabelTaken { .. }),
            "{refused:?}"
        );
        assert!(!refused.to_string().contains("OB5MARKER"));
        let replaced = token_submission("work", &other.token, true);
        assert!(onboard_setup_token(&config, &replaced).await.expect("replaced").changed);
    }

    /// An empty or malformed value is refused before anything is written, and
    /// the refusal does not echo it.
    #[tokio::test]
    async fn a_blank_or_malformed_setup_token_stores_nothing() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = config(root.path());
        let blank = onboard_setup_token(&config, &token_submission("work", "  ", false)).await;
        assert!(
            matches!(blank, Err(OnboardError::MissingField { ref field, .. }) if field == "token"),
            "{blank:?}"
        );
        let bad = onboard_setup_token(&config, &token_submission("work", "OB5MARKER-nope", false))
            .await
            .expect_err("malformed");
        assert!(
            matches!(bad, OnboardError::MalformedToken { .. }),
            "{bad:?}"
        );
        assert!(!bad.to_string().contains("OB5MARKER"));
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        assert!(registry.all_accounts().await.is_empty());
    }
}
