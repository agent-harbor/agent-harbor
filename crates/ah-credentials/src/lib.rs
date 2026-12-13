// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Library-first crate for secure multi-account credential storage and management.
//!
//! This crate provides:
//! - Account registry with metadata, aliases, and status tracking
//! - Secure file layout under `{config-dir}/credentials/`
//! - Configuration integration with precedence rules
//! - Validation routines for account names and agent types
//! - Encryption support for sensitive credentials
//! - Health verification with telemetry collection (M6)
pub mod account_admissions;
pub mod account_bindings;
pub mod account_health;
pub mod account_limits;
pub mod account_policy;
// The five-hour (binding-window) admission gate, stage 2 of MAS-INV1
// (milestone EWS8): pure functions the selection library calls.
pub mod admission;
pub mod amp_login;
pub mod cdp_enrollment;
pub mod cdp_login;
pub mod cdp_mint;
pub mod claude;
pub mod claude_email_login;
pub mod claude_full_login;
pub mod claude_full_relogin;
pub mod claude_reset_claim;
pub mod claude_rotation;
pub mod config;
// The binding specs and vault load of a connector egress broker's binding
// table (Department SaaS Connectors M8, slice E1).
pub mod connector_binding;
pub mod copilot_login;
pub mod crypto;
pub mod cursor_login;
pub mod custody;
pub mod email_imap_source;
pub mod email_link;
pub mod endpoint_keys;
pub mod enrollment;
pub mod enrollment_progress;
pub mod error;
pub mod forwarding_setup;
pub mod google_login;
pub mod goose_login;
pub mod health;
pub mod held;
pub mod held_placeholder;
pub mod inbound_address;
pub mod kind;
pub mod limit_reset;
pub mod lineage;
pub mod login_driver;
pub mod login_mail_channel;
pub mod login_mailboxes;
pub mod login_posture;
pub mod login_sender_profiles;
// The ULL backtest over the recorded series (milestone LSM5): test support,
// same gate as the replay reader it reads.
#[cfg(any(test, feature = "test-support"))]
pub mod loss_backtest;
// The window meter's weight fit over the recorded series (milestone M6c):
// an offline analysis, same gate as the replay reader it reads.
#[cfg(any(test, feature = "test-support"))]
pub mod meter_fit;
pub mod muse_login;
pub mod onboarding;
pub mod opencode_login;
pub mod outbound_guard;
pub mod passkey;
pub mod passphrase_change;
pub mod pool_admission;
pub mod pool_claim;
pub mod profile_safe;
pub mod projection;
pub mod provider_headers;
pub mod provider_login;
pub mod proxy_store;
pub mod references;
pub mod refresh;
pub mod registry;
pub mod remote_policy;
// The replay reader of recorded proxy series (milestone EWS2): test support of
// the expiry-weighted selection backtests, not part of the product.
pub mod overdue_settings;
#[cfg(any(test, feature = "test-support"))]
pub mod replay;
pub mod reset;
pub mod rotation;
pub mod routing;
pub mod secret_patterns;
pub mod selection;
// The inputs and answer of the admission stage the selection library runs
// (milestone EWS8, step 2).
pub mod selection_admission;
// The non-interactive core of the SaaS connectors' OAuth2 credentials: the
// provider profiles, the sealed bundle and its refresh (Department SaaS
// Connectors M2, moved out of `ah-cli` by M8 slice E1).
pub mod service_oauth;
// The closed-loop selection simulator of the expiry-weighted selection
// backtest and property runs (milestone EWS6): test support, not product.
#[cfg(any(test, feature = "test-support"))]
pub mod selection_sim;
pub mod standing;
pub mod storage;
pub mod switch_shim;
pub mod switch_strategy;
pub mod traffic_redaction;
pub mod two_factor;
pub mod types;
// Test support: a test body under a chosen umask, in a child process.
#[cfg(all(test, unix))]
mod umask_test;
pub mod unspent_loss;
pub mod validation;
pub mod vault_account;
pub mod vault_payload;

/// Re-export key types for convenience
pub use account_limits::{
    AccountLimits, InMemoryLimitSnapshots, LimitSnapshotSource, StoreLimitSnapshots,
};
pub use config::{CredentialsConfig, SelectionStrategy, UsageRefreshConfig};
pub use crypto::{
    KdfParams, KeyCache, decrypt_credential_data, derive_key_from_passphrase,
    encrypt_credential_data, generate_salt, rotate_account_key,
};
pub use email_imap_source::{
    MailboxError, OriginalRecipient, RawInboundMessage, RawMailboxReader, RawMailboxSession,
    original_recipient, parse_inbound_email,
};
pub use email_link::{
    EmailLinkAuditEvent, EmailLinkAuditSink, EmailLinkAuthenticator, EmailLinkError,
    InboundAddress, InboundEmail, InboxError, LoginLinkInbox, PendingLinkRequest,
    RecordingEmailLinkAudit, ResolvedLink,
};
#[cfg(any(test, feature = "test-support"))]
pub use email_link::{
    InboundEmailSource, PendingLinkStore, PolledLinkInbox, RecordingInboundSource,
};
pub use enrollment::{
    CreatedPasskey, EnrollFactor, EnrollPurpose, EnrolledFactor, EnrollmentInputs,
    EnrollmentIntent, EnrollmentOutcome, LoginDriverMinter, LoginMailboxRegistrar, MintAndRegister,
    PasskeyCeremony, PasskeyCeremonyRequest, PasskeyInputs, PasskeyRegistrar, PasskeyRegistration,
    RegisteredLoginMailbox, SetupTokenMinter, TotpSetupCeremony, complete_login_enrollment,
    perform_enrollment,
};
pub use error::{Error, Result};
pub use health::{
    AccountHealthResult, ClaudeProbeConfig, HealthCheckOptions, HealthCheckSummary,
    ProviderProbeConfig, check_account_health, check_health_status, get_verify_interval,
    should_verify_on_start,
};
pub use inbound_address::{
    AddressTemplate, InboundAddressError, LoginToken, ParsedInboundAddress, Purpose, UserSlug,
};
pub use kind::{CredentialKind, CredentialScope, ExecutorId, RefreshTokenSemantics};
pub use limit_reset::{
    ExhaustedWindow, LimitReset, LimitWindow, ResetSource, UpstreamFault, classify_upstream_fault,
};
pub use lineage::{HomeStrategy, LineageKey, managed_agent_home, resolve_agent_home};
pub use login_driver::{
    CapturedCredential, ChallengeHook, ClaudeSetupTokenAdapter, DeferredChallengeHook,
    HttpLoginTransport, LoginAdapter, LoginChallenge, LoginPageContract, LoginTransport,
    PageDocument, SessionCookie, capture_setup_token, login_and_store, read_shared_setup_token,
    relogin_recover, setup_token_credential_json, setup_token_projection, shared_setup_token_path,
    store_shared_setup_token,
};
pub use login_mail_channel::{
    ChannelState, EmailLoginRequest, LoginMailChannel, LoginMailChannelError, MailArrival,
    NegativeProbeRecord, OpenRequest, PendingLogin, PendingLoginPurpose, ProbeRecord,
    VerificationRecord, drive_email_login,
};
pub use login_mailboxes::{HeldLogin, LoginDeliveryError, LoginMailboxError, LoginMailboxes};
pub use login_posture::LoginBrowserPosture;
pub use login_sender_profiles::{
    DeploymentProfileDefinition, LoginSenderProfile, LoginSenderProfiles, SenderProfileError,
};
pub use overdue_settings::{OverdueBoostSettings, OverdueSettingsError};
pub use profile_safe::{ProfileIssue, ProfileSafetyReport, inspect_home, repair_home};
pub use provider_login::{
    CodexLoginAdapter, ConsentPolicy, CopilotPatAdapter, CursorApiKeyAdapter,
    CursorNativeLoginAdapter, EscalationReason, EscalationRequest, GeminiLoginAdapter,
    GrokLoginAdapter, Identity, OAuthClient, OperatorEscalation, Pkce, ProviderCapture,
    ProviderLoginAdapter, ProviderLoginRunner, ProviderPageContract, RefuseEscalation,
    StoredCapture, VaultTarget, login_and_store_provider, read_provider_credential,
    relogin_recover_provider, store_provider_capture,
};
pub use references::{AccountCredentialReference, CredentialReferenceError};
pub use refresh::{
    AlternatePool, BackoffPolicy, CredentialSwitchStrategy, CredentialSwitchingCapability,
    FileNotificationSink, HotSwapServe, LineageObservation, LineageState, Notification,
    NotificationSink, RecordingNotificationSink, RecoveryAction, RefreshOrchestrator,
    RefreshUrgency, RefresherRole, RotationPolicy, ServingCredential, WarmAlternate,
    compute_refresh_urgency, hot_swap_to_alternate, lineage_credential_path, serving_token_path,
};
pub use registry::AccountRegistry;
pub use reset::{HttpResetAdapter, ResetAction, ResetOutcome};
pub use rotation::{RotationState, advance_and_save, load_rotation_state, save_rotation_state};
pub use selection::{
    ADMISSION_DEFERRED_CAUSE, AccountEvaluation, AdmissionInputs, AdmissionWait, AdmittedSelection,
    LaunchClass, SHIPPED_MAX_CONCURRENT_PER_ACCOUNT, SlotAdmission,
    WEEKLY_ADMISSION_DEFERRED_CAUSE, gate_input_from_limits, reset_ordering_decided_admitted,
    select_assignments_admitted, select_assignments_admitted_with_repo_policy,
};
pub use selection::{
    AccountAssignment, AccountCandidate, ConcentrateDecision, ConcentrateInputs, DemandForecast,
    LiveSessionCounts, LoadFallbackDecider, NoPermittedAccountError, PolicyFilteredCandidates,
    PolicyWeights, ResetSpendPlan, candidates_with_live_counts, filter_candidates_by_repo_policy,
    overdue_boost, passes_hard_exclusions, plan_concentrate_to_unlock, plan_reset_spend,
    rank_load_fallback, remaining_fraction, reset_ordering_decided,
    reset_ordering_decided_with_tiers, reset_spend_priority, score_account, select_assignments,
    select_assignments_with_plan, select_assignments_with_repo_policy,
    select_assignments_with_tiers, select_permitted_fallback, weekly_expiry,
};
pub use selection::{
    BoundExhausted, CONCURRENCY_CAP_DEFERRED_CAUSE, CONCURRENCY_CAP_RETRY_MS,
    bound_exhausted_outcome, new_binding_bound, within_new_binding_bound,
};
pub use standing::{AccountStanding, StandingSource, StandingState};
pub use two_factor::{
    AuthenticatorChallengeHook, AutonomyLevel, AutonomyPolicy, FactorMetadata, LoginRequest,
    LoginRequestSink, RecordingLoginRequestSink, VaultFactorAuthenticator, VaultTwoFactorStore,
    registry_with_vault_factor,
};
pub use types::{
    Account, AccountStatus, AgentSoftware, HealthTelemetry, HolderRecord, RateLimitInfo,
    UsageModelBreakdown, UsageRecord, UsageWindow, VerifyResult, supports_usage_reset,
};
pub use vault_payload::{REGISTRY_VAULT_PAYLOAD_FORMAT, RegistryAccountMeta, RegistryVaultPayload};

/// Test utilities for logging and fixtures
pub mod test_utils {
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);
    static TEST_LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

    /// Get the path for a test log file
    pub fn test_log_path(test_name: &str) -> PathBuf {
        let counter = TEST_LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
        let log_dir =
            TEST_LOG_DIR.get_or_init(|| std::env::temp_dir().join("ah-credentials-test-logs"));

        // Create log directory if it doesn't exist
        std::fs::create_dir_all(log_dir).unwrap();

        log_dir.join(format!("test-{}-{}.log", test_name, counter))
    }

    /// Setup test logging for a test and return the log path
    pub fn setup_test_logging(test_name: &str) -> PathBuf {
        let log_path = test_log_path(test_name);

        // Write initial log entry
        if let Err(e) = std::fs::write(&log_path, format!("Starting test: {}\n", test_name)) {
            tracing::warn!(
                "Failed to write to test log file {}: {}",
                log_path.display(),
                e
            );
        }

        log_path
    }

    /// Unique retained test log that reports its path and size when a test panics.
    pub struct TestLog {
        path: PathBuf,
    }

    impl TestLog {
        /// Create a retained log for one test execution.
        pub fn new(test_name: &str) -> Self {
            Self {
                path: setup_test_logging(test_name),
            }
        }

        /// Append one secret-free diagnostic line to the retained log.
        pub fn append(&self, message: impl AsRef<str>) {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .expect("open retained test log");
            writeln!(file, "{}", message.as_ref()).expect("append retained test log");
        }

        /// Return the retained log path.
        pub fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path)
                    .map(|metadata| metadata.len())
                    .unwrap_or_default();
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod crypto_tests {
    use super::crypto::*;
    use crate::test_utils;
    use std::time::Duration;
    use zeroize::Zeroizing;

    /// Verifies that encrypted data can be decrypted back to original payload.
    #[test]
    fn test_encrypt_decrypt_round_trip() {
        let log = test_utils::setup_test_logging("crypto_round_trip");
        std::fs::write(&log, "round trip start\n").unwrap();

        let payload = serde_json::json!({"token": "abc123", "user": "test"});
        let encrypted = encrypt_credential_data(&payload, "passphrase", None).unwrap();
        let decrypted = decrypt_credential_data(&encrypted, "passphrase").unwrap();

        assert_eq!(payload, decrypted);
        assert!(log.exists());
    }

    /// Ensures that tampering with ciphertext causes decryption failure.
    #[test]
    fn test_tamper_detection() {
        let log = test_utils::setup_test_logging("crypto_tamper_detection");
        let payload = serde_json::json!({"token": "abc123"});
        let mut encrypted = encrypt_credential_data(&payload, "passphrase", None).unwrap();

        // Flip a byte in the ciphertext section of the envelope
        let pos = encrypted.len() / 2;
        encrypted[pos] ^= 0b0000_0001;

        let result = decrypt_credential_data(&encrypted, "passphrase");
        assert!(result.is_err());
        assert!(log.exists());
    }

    /// Tests that cached keys expire after TTL and are cleared properly.
    #[test]
    fn test_key_cache_timeout_and_refresh() {
        let key = Zeroizing::new(vec![9u8; 32]);

        // A freshly stored key is retrievable. Use a generous TTL so the fetch
        // can't race expiry: with a tiny TTL the test thread can be descheduled
        // past it before the get under heavy load, which is a scheduling
        // artifact, not cache behavior.
        let mut fresh = KeyCache::with_ttl(Duration::from_secs(30));
        fresh.store_key("acct".into(), key.clone());
        assert!(fresh.get_key("acct").is_some());

        // A key past its TTL is evicted. Wait well beyond the (short) TTL so the
        // eviction is observed even when the host is heavily loaded — sleeping
        // longer than the TTL can only ever leave the key more expired, never
        // less.
        let mut expiring = KeyCache::with_ttl(Duration::from_millis(50));
        expiring.store_key("acct".into(), key.clone());
        std::thread::sleep(Duration::from_millis(300));
        expiring.clear_expired_keys();
        assert!(expiring.get_key("acct").is_none());
    }
}
