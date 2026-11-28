// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production credentials provider: `GET /api/v1/credentials` over the
//! real credential registry (`specs/Account-Limits-Dashboard.md` § REST API,
//! "Wiring `/credentials` to the real registry"; milestone AL7 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! [`RegistryCredentialsProvider`] implements
//! [`crate::credentials_provider::CredentialsProvider`] over the daemon's
//! `accounts.toml` ([`crate::config::ServerConfig::credential_registry`]).
//! `DefaultServerDependencies::build` constructs it whenever the server holds
//! a registry; the in-memory provider stays the test double.
//!
//! **What each account shows.** One view per registry account, with the id
//! `<agent>:<name>` (the account limits dashboard's account id, so the
//! Credentials page can link to `/portal/account-limits#<id>`):
//!
//! * the kind, signed-in health, refresh urgency and re-login expiry, derived
//!   from local metadata exactly as the dashboard's credential facts are
//!   (`ah_credentials::account_limits::facts`): the stored credential is read
//!   only when it is stored in the clear, and only for timestamps, a plan
//!   name and a cookie count and origins; an encrypted one is never opened;
//! * the enrolled factors, from the non-secret `.meta.json` sidecars (the
//!   sealed seed beside each one is never read);
//! * the browser session's metadata (cookie count, origins and soonest
//!   expiry), from a browser-session credential's cookie list, never a
//!   cookie's name or value;
//! * `limits_summary`: the account's availability and its most constraining
//!   window, rendered by the same code as `GET /api/v1/account-limits`
//!   (`crate::handlers::account_limits::read_account_limits_by_id`).
//!
//! No view type has a field a token, cookie value or seed could travel in.
//!
//! **Read-only, but for key onboarding.** Verify, refresh, delete, factor
//! enrollment, browser-session capture and reset answer `400`
//! ([`ProviderError::Unsupported`]) naming the `ah credentials` command that
//! does it: those actions log in or change the vault, which the CLI does on
//! this device today, and the REST equivalents over the real vault are not
//! specified yet (Credential-Automation M12's deferred file-vault-backed
//! provider). The one write is `POST /api/v1/accounts`
//! (`specs/Account-Onboarding.md` OB5): a pasted coding-plan key, checked with
//! its provider and stored through the same library as `ah accounts add`.
//!
//! **Owner scoping.** The registry belongs to the single user of the daemon
//! that holds it, so every principal of the default organization (the only
//! organization a single-user daemon resolves) sees it, whatever its
//! cooperative `X-User-Id`; any other organization sees nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

use ah_account_limits::{RefreshUrgencyFact, SignedInState, account_id};
use ah_credentials::account_limits::{
    CredentialMetadata, derive_credential_facts, read_credential_metadata, read_factor_metadata,
};
use ah_credentials::types::VerifyResult;
use ah_credentials::{Account, CredentialKind, CredentialsConfig, RefreshUrgency};
use ah_local_db::{Database, TenantContext};
use ah_rest_api_contract::{AccountLimitWindow, AccountLimits};
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::credentials_provider::{
    BrowserSessionView, CredentialHealthView, CredentialOwner, CredentialsProvider,
    ExecutorHealthEntry, FactorView, LimitsSummary, ProviderError, RefreshOutcome, ResetOutcome,
    VerifyOutcome,
};

/// The executor label of an executor-scoped credential's lineage on this
/// device: the stored object `keys/{account}/{agent}.json` is the one this
/// device's agents use (the same convention as the in-memory provider's
/// enrollments). Executor-scoped objects of other executors are not read.
pub const LOCAL_EXECUTOR: &str = "local";

/// The kind shown for an account whose kind is neither declared in the
/// registry nor implied by a readable stored credential (nothing stored, or
/// an encrypted credential with no declared kind). A rotating token is the
/// conservative reading, as in `CredentialKind::classify`: it is
/// executor-scoped, so nothing treats the credential as fleet-wide.
pub const UNKNOWN_KIND_FALLBACK: CredentialKind = CredentialKind::RotatingToken;

/// The credentials provider of a server built from `config`: a
/// [`RegistryCredentialsProvider`] when it holds a credential registry (the
/// daemon), and none otherwise, because such a server holds no local
/// credential vault (`/api/v1/credentials` then lists nothing and the by-id
/// routes answer `503`). The in-memory provider is the test double only.
pub fn provider_for(
    config: &crate::config::ServerConfig,
    database: &Arc<Database>,
) -> Option<Arc<dyn CredentialsProvider>> {
    let registry = config.credential_registry.clone()?;
    Some(Arc::new(RegistryCredentialsProvider::new(
        registry,
        Arc::clone(database),
    )))
}

/// `GET /api/v1/credentials` over the real credential registry.
pub struct RegistryCredentialsProvider {
    registry: CredentialsConfig,
    database: Arc<Database>,
    org_id: String,
    /// The check a submitted key gets before it is stored (OB5); the
    /// providers' collectors, or a loopback fixture in tests.
    key_probe: Arc<dyn ah_credentials::onboarding::KeyProbe>,
}

impl RegistryCredentialsProvider {
    /// A provider over `registry`, reading the dashboard's rows from
    /// `database` for `limits_summary`.
    pub fn new(registry: CredentialsConfig, database: Arc<Database>) -> Self {
        Self {
            registry,
            database,
            org_id: TenantContext::default().org_id().as_str().to_string(),
            key_probe: Arc::new(ah_credentials::onboarding::CollectorProbe::new()),
        }
    }

    /// The same provider, checking submitted keys with `probe` (a test fixture).
    pub fn with_key_probe(mut self, probe: Arc<dyn ah_credentials::onboarding::KeyProbe>) -> Self {
        self.key_probe = probe;
        self
    }

    fn owns(&self, owner: &CredentialOwner) -> bool {
        owner.tenant == self.org_id
    }

    /// The registry's accounts, or `None` when it cannot be read. The error is
    /// not logged: a TOML diagnostic can quote a line of `accounts.toml`.
    async fn accounts(&self) -> Option<Vec<Account>> {
        match ah_credentials::storage::load_registry(&self.registry).await {
            Ok(registry) => Some(registry.accounts),
            Err(_) => {
                tracing::warn!("credentials REST: the credential registry could not be loaded");
                None
            }
        }
    }

    /// The owned registry account whose id is `id`.
    async fn find(&self, owner: &CredentialOwner, id: &str) -> Result<Account, ProviderError> {
        if !self.owns(owner) {
            return Err(ProviderError::NotFound(id.to_string()));
        }
        let accounts = self.accounts().await.ok_or_else(|| {
            ProviderError::Failed("the credential account registry could not be loaded".to_string())
        })?;
        accounts
            .into_iter()
            .find(|account| account_id(account.agent, &account.name) == id)
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))
    }

    /// Every account's dashboard rendering at `now`, or an empty map (no
    /// summaries) when the store cannot be read.
    async fn summaries(&self, now: DateTime<Utc>) -> BTreeMap<String, AccountLimits> {
        crate::handlers::account_limits::read_account_limits_by_id(
            self.database.pool(),
            Some(&self.registry),
            &self.org_id,
            now.timestamp_millis(),
        )
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "credentials REST: the account limits could not be read");
            BTreeMap::new()
        })
    }

    async fn view(
        &self,
        account: &Account,
        summaries: &BTreeMap<String, AccountLimits>,
        now: DateTime<Utc>,
    ) -> CredentialHealthView {
        let id = account_id(account.agent, &account.name);
        // An error is not logged: a path is all it could add.
        let credential = read_credential_metadata(&self.registry, account)
            .await
            .unwrap_or(CredentialMetadata::Unreadable);
        let factors = read_factor_metadata(&self.registry, &account.name).await.unwrap_or_default();
        let kind = account
            .credential_kind
            .or(match &credential {
                CredentialMetadata::Readable(stored) => stored.kind,
                _ => None,
            })
            .unwrap_or(UNKNOWN_KIND_FALLBACK);
        let entry = executor_entry(account, &credential, &factors, kind, now);
        CredentialHealthView {
            limits_summary: summaries.get(&id).map(limits_summary),
            id,
            account: account.name.clone(),
            agent: account.agent.cli_arg().to_string(),
            kind,
            shared: kind.is_shared(),
            executors: vec![entry],
        }
    }

    /// Refuse a mutation of `id`, saying what to do `instead`, after
    /// checking that `id` is visible (an unknown id is `404`, as everywhere).
    async fn read_only(
        &self,
        owner: &CredentialOwner,
        id: &str,
        instead: &str,
    ) -> Result<std::convert::Infallible, ProviderError> {
        self.find(owner, id).await?;
        Err(ProviderError::Unsupported(format!(
            "the daemon's credentials REST API is read-only; {instead}"
        )))
    }
}

/// This device's lineage of `account`, from the same derivation as the
/// dashboard's credential facts.
fn executor_entry(
    account: &Account,
    credential: &CredentialMetadata,
    factors: &[ah_credentials::two_factor::FactorMetadata],
    kind: CredentialKind,
    now: DateTime<Utc>,
) -> ExecutorHealthEntry {
    let facts = derive_credential_facts(account, credential, factors, None, LOCAL_EXECUTOR, now);
    let urgency = match facts.refresh_urgency {
        Some(RefreshUrgencyFact::RotationDue) => RefreshUrgency::RotationDue,
        Some(RefreshUrgencyFact::ExpiryReLogin) => RefreshUrgency::ExpiryReLogin,
        Some(RefreshUrgencyFact::ReactiveInvalidation) => RefreshUrgency::ReactiveInvalidation,
        Some(RefreshUrgencyFact::None) | None => RefreshUrgency::None,
    };
    let health = match facts.signed_in {
        SignedInState::SignedIn => "healthy",
        SignedInState::SignedOut | SignedInState::Invalid => "needs-attention",
        SignedInState::Unknown => "unknown",
    };
    // The expiry after which only a new login restores the credential (the
    // rule of the facts' signed-in state): the refresh token's, else the
    // issued token's, else the browser session's, else the access token's
    // when the credential is known to carry no refresh token. An access token
    // a refresh token renews is not the credential's expiry.
    let renewable = match credential {
        CredentialMetadata::Readable(stored) => Some(stored.renewable),
        _ => None,
    };
    let relogin_ms = facts
        .refresh_expires_at_ms
        .or(facts.issued_token_expires_at_ms)
        .or(facts.session_expires_at_ms)
        .or(if renewable == Some(false) {
            facts.access_expires_at_ms
        } else {
            None
        });
    ExecutorHealthEntry {
        executor: (!kind.is_shared()).then(|| LOCAL_EXECUTOR.to_string()),
        urgency,
        health: health.to_string(),
        expires_at: relogin_ms.and_then(DateTime::<Utc>::from_timestamp_millis),
        last_refresh: None,
        mint_count: None,
        reactive_unauthorized: account.telemetry.last_verify_result == Some(VerifyResult::Invalid),
    }
}

/// The summary of one rendered account (see [`LimitsSummary`]).
pub fn limits_summary(account: &AccountLimits) -> LimitsSummary {
    LimitsSummary {
        account_id: account.account_id.clone(),
        availability: account.availability.clone(),
        worst_window: worst_window(&account.windows).cloned(),
        no_limit_source: account.no_limit_source,
    }
}

/// The window that constrains an account most, as served (freshness already
/// applied, so a rolled-over window counts at its presumed 0 %):
///
/// 1. a `limited` window, the one whose reset is latest (one with no known
///    reset counts as latest), because that reset is when the account is
///    available again (spec § Availability);
/// 2. otherwise the window with the highest `used_percent`, the earliest
///    reset first among equals.
///
/// A window with neither a share nor a `limited` status (a credits balance)
/// is never chosen.
pub fn worst_window(windows: &[AccountLimitWindow]) -> Option<&AccountLimitWindow> {
    let limited = windows
        .iter()
        .filter(|window| window.status == "limited")
        .max_by_key(|window| window.reset_at_ms.unwrap_or(i64::MAX));
    limited.or_else(|| {
        windows
            .iter()
            .filter(|window| window.used_percent.is_some_and(f64::is_finite))
            .max_by(|a, b| {
                let share = |window: &AccountLimitWindow| window.used_percent.unwrap_or(0.0);
                share(a).total_cmp(&share(b)).then_with(|| {
                    // Among equal shares the sooner reset is "worse" first:
                    // reverse the order so `max_by` picks it.
                    let reset =
                        |window: &AccountLimitWindow| window.reset_at_ms.unwrap_or(i64::MAX);
                    reset(b).cmp(&reset(a))
                })
            })
    })
}

#[async_trait]
impl CredentialsProvider for RegistryCredentialsProvider {
    async fn add_key_account(
        &self,
        owner: &CredentialOwner,
        submission: ah_credentials::onboarding::KeySubmission,
    ) -> Result<
        ah_credentials::onboarding::OnboardOutcome,
        crate::credentials_provider::AddAccountError,
    > {
        if !self.owns(owner) {
            return Err(crate::credentials_provider::AddAccountError::Forbidden(
                "accounts can only be added to this device's own credential store".to_string(),
            ));
        }
        Ok(ah_credentials::onboarding::onboard_key(
            &self.registry,
            &submission,
            self.key_probe.as_ref(),
            Utc::now().timestamp_millis(),
        )
        .await?)
    }

    async fn add_setup_token_account(
        &self,
        owner: &CredentialOwner,
        submission: ah_credentials::onboarding::SetupTokenSubmission,
    ) -> Result<
        ah_credentials::onboarding::OnboardOutcome,
        crate::credentials_provider::AddAccountError,
    > {
        if !self.owns(owner) {
            return Err(crate::credentials_provider::AddAccountError::Forbidden(
                "accounts can only be added to this device's own credential store".to_string(),
            ));
        }
        Ok(ah_credentials::onboarding::onboard_setup_token(&self.registry, &submission).await?)
    }

    async fn list(&self, owner: &CredentialOwner) -> Vec<CredentialHealthView> {
        if !self.owns(owner) {
            return Vec::new();
        }
        let Some(accounts) = self.accounts().await else {
            return Vec::new();
        };
        let now = Utc::now();
        let summaries = self.summaries(now).await;
        let mut views = Vec::with_capacity(accounts.len());
        for account in &accounts {
            views.push(self.view(account, &summaries, now).await);
        }
        views
    }

    async fn get(&self, owner: &CredentialOwner, id: &str) -> Option<CredentialHealthView> {
        let account = self.find(owner, id).await.ok()?;
        let now = Utc::now();
        let summaries = self.summaries(now).await;
        Some(self.view(&account, &summaries, now).await)
    }

    async fn verify(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<VerifyOutcome, ProviderError> {
        match self.read_only(owner, id, "run `ah credentials verify` on this device").await? {}
    }

    async fn refresh(
        &self,
        owner: &CredentialOwner,
        id: &str,
        _executor: Option<String>,
    ) -> Result<RefreshOutcome, ProviderError> {
        match self.read_only(owner, id, "run `ah credentials refresh` on this device").await? {}
    }

    async fn delete(&self, owner: &CredentialOwner, id: &str) -> Result<(), ProviderError> {
        match self.read_only(owner, id, "run `ah credentials remove` on this device").await? {}
    }

    async fn list_factors(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<Vec<FactorView>, ProviderError> {
        let account = self.find(owner, id).await?;
        let factors = read_factor_metadata(&self.registry, &account.name)
            .await
            .map_err(|_| ProviderError::Failed("the factor metadata could not be read".into()))?;
        Ok(factors
            .into_iter()
            .map(|factor| FactorView {
                // A factor's label is unique per account (its sidecar's name).
                id: factor.label,
                kind: factor.kind,
                // The sidecar records no autonomy level.
                autonomy: "unknown".to_string(),
                created_at: factor.enrolled_at,
            })
            .collect())
    }

    async fn add_factor(
        &self,
        owner: &CredentialOwner,
        id: &str,
        _kind: &str,
        _autonomy: &str,
    ) -> Result<FactorView, ProviderError> {
        match self
            .read_only(
                owner,
                id,
                "run `ah credentials 2fa add-totp` or `add-passkey` on this device",
            )
            .await? {}
    }

    async fn delete_factor(
        &self,
        owner: &CredentialOwner,
        id: &str,
        _factor_id: &str,
    ) -> Result<(), ProviderError> {
        match self
            .read_only(owner, id, "run `ah credentials 2fa remove` on this device")
            .await? {}
    }

    async fn get_browser_session(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<Option<BrowserSessionView>, ProviderError> {
        let account = self.find(owner, id).await?;
        let credential = read_credential_metadata(&self.registry, &account)
            .await
            .unwrap_or(CredentialMetadata::Unreadable);
        let CredentialMetadata::Readable(stored) = credential else {
            return Ok(None);
        };
        Ok(stored.cookies.map(|cookies| BrowserSessionView {
            origins: cookies.origins,
            // Whether the cookies are bound to this device is not recorded
            // with the stored session.
            migratability: "unknown".to_string(),
            cookie_count: cookies.count,
            expiry_hint: stored.session_expires_at,
        }))
    }

    async fn set_browser_session(
        &self,
        owner: &CredentialOwner,
        id: &str,
        _origins: Vec<String>,
    ) -> Result<BrowserSessionView, ProviderError> {
        match self
            .read_only(
                owner,
                id,
                "run `ah credentials reauth --method web` on this device",
            )
            .await? {}
    }

    async fn reset(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<ResetOutcome, ProviderError> {
        match self
            .read_only(
                owner,
                id,
                "no command resets a provider-side meter from this device yet",
            )
            .await? {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(
        kind: &str,
        status: &str,
        used: Option<f64>,
        reset: Option<i64>,
    ) -> AccountLimitWindow {
        AccountLimitWindow {
            window_kind: kind.to_string(),
            scope: String::new(),
            label: None,
            used_percent: used,
            used: None,
            limit_value: None,
            unit: None,
            status: status.to_string(),
            reset_at_ms: reset,
            window_seconds: None,
            observed_at_ms: 0,
            freshness: "fresh".to_string(),
            source: "proxy_header".to_string(),
            source_detail: None,
            device_id: "device-a".to_string(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_worst_window_is_the_limiting_one_else_the_fullest() {
        // Nothing to choose: no windows, or only a credits balance.
        assert_eq!(worst_window(&[]), None);
        let credits = window("credits", "unknown", None, None);
        assert_eq!(worst_window(std::slice::from_ref(&credits)), None);

        // The highest share wins; a balance and a NaN share never do.
        let five_hour = window("rolling_5h", "ok", Some(40.0), Some(1_000));
        let weekly = window("weekly", "warning", Some(85.0), Some(9_000));
        let broken = window("other", "ok", Some(f64::NAN), None);
        let windows = [credits.clone(), five_hour.clone(), weekly.clone(), broken];
        assert_eq!(worst_window(&windows), Some(&weekly));

        // Equal shares: the one that resets first.
        let soon = window("rolling_5h", "ok", Some(85.0), Some(2_000));
        assert_eq!(worst_window(&[weekly.clone(), soon.clone()]), Some(&soon));
        assert_eq!(worst_window(&[soon.clone(), weekly.clone()]), Some(&soon));

        // A limited window beats any share, even a fuller one; among limited
        // windows the latest reset decides when the account is available.
        let limited_soon = window("rolling_5h", "limited", Some(100.0), Some(3_000));
        let limited_late = window("weekly", "limited", Some(100.0), Some(50_000));
        let fuller = window("other", "ok", Some(99.0), None);
        assert_eq!(
            worst_window(&[fuller.clone(), limited_soon.clone()]),
            Some(&limited_soon)
        );
        assert_eq!(
            worst_window(&[limited_late.clone(), limited_soon.clone(), fuller]),
            Some(&limited_late)
        );
        // A limit nobody reported a reset for is the worst of all.
        let unknown_reset = window("weekly", "limited", None, None);
        assert_eq!(
            worst_window(&[limited_late, unknown_reset.clone()]),
            Some(&unknown_reset)
        );
    }

    // ------------------------------------------------------------------
    // OB5: POST /api/v1/accounts through the registry provider
    // ------------------------------------------------------------------

    struct OnboardFixture {
        provider: RegistryCredentialsProvider,
        registry: CredentialsConfig,
        state: ah_cred_test_server::AppState,
        task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    impl Drop for OnboardFixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn onboard_fixture() -> OnboardFixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let state =
            ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
        let (addr, task) = ah_cred_test_server::serve(
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        let database = Arc::new(
            Database::open_sqlite_path(
                &dir.path().join("daemon.sqlite"),
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("database"),
        );
        let registry = CredentialsConfig {
            ah_home_override: Some(dir.path().join("ah-home")),
            ..CredentialsConfig::default()
        };
        let provider =
            RegistryCredentialsProvider::new(registry.clone(), database).with_key_probe(Arc::new(
                ah_credentials::onboarding::CollectorProbe::with_base_url(format!("http://{addr}")),
            ));
        OnboardFixture {
            provider,
            registry,
            state,
            task,
            _dir: dir,
        }
    }

    fn local_owner() -> CredentialOwner {
        CredentialOwner {
            tenant: TenantContext::default().org_id().as_str().to_string(),
            user_id: "operator".to_string(),
        }
    }

    fn submission(
        caps_provider: &str,
        fields: &[(&str, &str)],
    ) -> ah_credentials::onboarding::KeySubmission {
        crate::handlers::login::key_submission(
            &crate::handlers::login::login_capabilities_for(caps_provider),
            None,
            None,
            fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            true,
            false,
        )
        .expect("a submission")
    }

    /// OB5: a MiniMax key and group submitted through the provider is checked
    /// once and stored in the daemon's registry, where `GET /credentials`
    /// then lists it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_submitted_key_is_checked_then_listed() {
        let fixture = onboard_fixture().await;
        let outcome = fixture
            .provider
            .add_key_account(
                &local_owner(),
                submission(
                    "minimax",
                    &[("api_key", "OB5MARKER-key"), ("group_id", "g-1")],
                ),
            )
            .await
            .expect("stored");
        assert!(outcome.changed);
        assert_eq!(outcome.account_id, "opencode:minimax");
        assert_eq!(
            fixture.state.usage_calls().get("minimax").copied(),
            Some(1),
            "one provider check"
        );
        let listed = fixture.provider.list(&local_owner()).await;
        assert!(
            listed.iter().any(|view| view.id == "opencode:minimax"),
            "{listed:?}"
        );
        let text = format!("{listed:?}");
        assert!(
            !text.contains("OB5MARKER"),
            "no view carries the key: {text}"
        );
        let registry = ah_credentials::registry::AccountRegistry::new(fixture.registry.clone());
        registry.load().await.expect("registry");
        assert_eq!(registry.all_accounts().await.len(), 1);
    }

    /// A refused key is not stored, and another organization may not add
    /// accounts to this device's store.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_refused_key_or_a_foreign_owner_stores_nothing() {
        use crate::credentials_provider::AddAccountError;
        use ah_credentials::onboarding::OnboardError;
        let fixture = onboard_fixture().await;
        fixture
            .state
            .set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
                ah_cred_test_server::usage::UsageFixture::Zai,
                ah_cred_test_server::usage::UsageReply {
                    status: 401,
                    ..ah_cred_test_server::usage::UsageReply::json(serde_json::json!({}))
                },
            ));
        let refused = fixture
            .provider
            .add_key_account(
                &local_owner(),
                submission("glm", &[("api_key", "OB5MARKER-key")]),
            )
            .await
            .expect_err("refused");
        assert!(
            matches!(
                refused,
                AddAccountError::Onboard(OnboardError::KeyRefused { .. })
            ),
            "{refused:?}"
        );
        let foreign = CredentialOwner {
            tenant: "another-org".to_string(),
            user_id: "u".to_string(),
        };
        let forbidden = fixture
            .provider
            .add_key_account(
                &foreign,
                submission("kimi", &[("api_key", "OB5MARKER-key")]),
            )
            .await
            .expect_err("foreign");
        assert!(
            matches!(forbidden, AddAccountError::Forbidden(_)),
            "{forbidden:?}"
        );
        assert!(fixture.provider.list(&local_owner()).await.is_empty());
    }
}
