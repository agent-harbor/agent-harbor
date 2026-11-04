// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry of reportable subsystems, providers, collection paths,
//! surfaces and variants (`specs/Breakage-Ingestion-API.md` § Registry).
//!
//! Every string in a report other than the field paths and the versions must
//! be a member of this table, so those strings cannot carry disguised data.
//! The service refuses anything its build does not list (`unregistered_*`).
//!
//! Rules for editing this file:
//!
//! - **Append-only.** An id is never renamed, removed or reused, so a breakage
//!   group keeps its meaning. `tests/registry.rs` pins the table against
//!   `tests/fixtures/registry-v1.snapshot` and fails on a removal or rename.
//! - **Server first.** An addition is deployed to the ingest service before a
//!   client release emits it; until then the service refuses the client's
//!   reports as `unregistered_*`.
//! - **Grammar.** Subsystem and provider ids match `^[a-z][a-z0-9-]{0,31}$`,
//!   collection paths `^[a-z][a-z0-9_]{0,31}$`, surfaces
//!   `^[a-z][a-z0-9_]{0,31}(\.[a-z][a-z0-9_]{0,47}){1,2}$` and variants
//!   `^[a-z][a-z0-9_]{0,23}$` ([`grammar`]). `unknown` is an implicit variant
//!   of every surface and is never listed.

/// The variant a report names when no known variant of the surface matched.
pub const UNKNOWN_VARIANT: &str = "unknown";

/// One subsystem: an AH component that parses external surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubsystemSpec {
    /// The subsystem id, e.g. `account-limits`.
    pub id: &'static str,
    /// The providers whose surfaces it reads.
    pub providers: &'static [&'static str],
    /// How it reads them.
    pub collection_paths: &'static [&'static str],
    /// The surfaces it parses.
    pub surfaces: &'static [SurfaceSpec],
}

/// One parsed endpoint or page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceSpec {
    /// The surface id, e.g. `anthropic.oauth_usage`.
    pub id: &'static str,
    /// The provider that owns it; one of the subsystem's providers.
    pub provider: &'static str,
    /// The collection paths it is read through; a subset of the subsystem's.
    pub collection_paths: &'static [&'static str],
    /// The known shapes the parser accepts. `unknown` is implicit.
    pub variants: &'static [&'static str],
}

impl SubsystemSpec {
    /// Whether `provider` is registered for this subsystem.
    pub fn has_provider(&self, provider: &str) -> bool {
        self.providers.contains(&provider)
    }

    /// Whether `collection_path` is registered for this subsystem.
    pub fn has_collection_path(&self, collection_path: &str) -> bool {
        self.collection_paths.contains(&collection_path)
    }

    /// The surface registered for `(provider, collection_path)` under `id`,
    /// if any. A surface that exists but belongs to another provider or is not
    /// read through `collection_path` is not returned: the tuple is what the
    /// registry closes, not the surface id alone.
    pub fn surface_for(
        &self,
        id: &str,
        provider: &str,
        collection_path: &str,
    ) -> Option<&'static SurfaceSpec> {
        self.surfaces.iter().find(|surface| {
            surface.id == id
                && surface.provider == provider
                && surface.collection_paths.contains(&collection_path)
        })
    }
}

impl SurfaceSpec {
    /// Whether a report may name `variant` for this surface: a listed variant
    /// or [`UNKNOWN_VARIANT`].
    pub fn accepts_variant(&self, variant: &str) -> bool {
        variant == UNKNOWN_VARIANT || self.variants.contains(&variant)
    }
}

/// The `account-limits` collection paths: the `LimitSource` spellings of
/// `crates/ah-account-limits/src/model.rs` that observe a provider surface
/// (`legacy_accounts_toml` and `credential_metadata` do not).
const ACCOUNT_LIMITS_COLLECTION_PATHS: &[&str] = &[
    "proxy_header",
    "proxy_body",
    "provider_api",
    "browser_page",
    "agent_output",
];

/// The usage-body surfaces, read passively in the proxy and actively by the
/// provider API collectors (`UsageEndpoint::surface` in
/// `crates/ah-account-limits/src/bodies.rs`).
const USAGE_BODY_PATHS: &[&str] = &["proxy_body", "provider_api"];

/// The first subsystem (spec § Account limits handoff). The surfaces are
/// added by the milestones that create their collectors (AL8, AL14, AL19,
/// AL24 for AL13's pages, AL22 for the header table), server first; the
/// header parser has no variants.
pub const ACCOUNT_LIMITS: SubsystemSpec = SubsystemSpec {
    id: "account-limits",
    // `LimitProvider` spellings with `has_limit_source()` (every provider but
    // `google-api` and `unknown`), in declaration order.
    providers: &[
        "anthropic",
        "anthropic-api",
        "openai-chatgpt",
        "openai-api",
        "google-code-assist",
        "github-copilot",
        "cursor",
        "xai",
        "openrouter",
        "deepseek",
        "moonshot",
        "kimi-code",
        "zai",
        "minimax",
        "qwen",
    ],
    collection_paths: ACCOUNT_LIMITS_COLLECTION_PATHS,
    surfaces: &[
        SurfaceSpec {
            id: "anthropic.oauth_usage",
            provider: "anthropic",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1", "v2"],
        },
        SurfaceSpec {
            id: "openai_chatgpt.wham_usage",
            provider: "openai-chatgpt",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1"],
        },
        // The Code Assist surface also names the collector's first call,
        // `loadCodeAssist` (milestone AL24: `load_code_assist_v1`,
        // `ah_account_limits::bodies::LOAD_CODE_ASSIST_VARIANT`).
        SurfaceSpec {
            id: "google_code_assist.retrieve_user_quota",
            provider: "google-code-assist",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1", "load_code_assist_v1"],
        },
        // Milestone AL14: GitHub Copilot's quota snapshot and OpenRouter's key
        // endpoint (`UsageEndpoint::CopilotInternalUser`, `OpenRouterKey`).
        SurfaceSpec {
            id: "github_copilot.copilot_internal_user",
            provider: "github-copilot",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1"],
        },
        SurfaceSpec {
            id: "openrouter.key",
            provider: "openrouter",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1"],
        },
        // The agents' own usage screens, read by the agent-screen collector
        // (milestone AL19; `ah_account_limits::screens`, whose
        // `surface_variant_ids` lists the same ids per surface). Each
        // surface's variants span its routes: the structured answer and the
        // TUI screen, sign-in screens included.
        SurfaceSpec {
            id: "anthropic.claude_code_usage",
            provider: "anthropic",
            collection_paths: AGENT_SCREEN_PATHS,
            variants: &[
                "p_usage_v1",
                "p_no_usage_v1",
                "p_cost_only_v1",
                "p_signed_out_v1",
                "tui_usage_wide_v1",
                "tui_login_v1",
            ],
        },
        SurfaceSpec {
            id: "openai_chatgpt.codex_status",
            provider: "openai-chatgpt",
            collection_paths: AGENT_SCREEN_PATHS,
            variants: &[
                "app_server_v2",
                "app_server_no_login",
                "app_server_api_key",
                "tui_status_v1",
                "tui_sign_in_v1",
            ],
        },
        SurfaceSpec {
            id: "google_code_assist.gemini_cli_stats",
            provider: "google-code-assist",
            collection_paths: AGENT_SCREEN_PATHS,
            variants: &["tui_model_usage_v1", "tui_model_no_usage_v1", "tui_auth_v1"],
        },
        // The agents' limit messages, read passively from session output by
        // the daemon (milestone AL19b; `ah_account_limits::text`, whose
        // `MessageSurface::variant_ids` lists the same ids per surface). Only
        // an anchored message that does not parse is reported.
        SurfaceSpec {
            id: "anthropic.claude_code_limit_message",
            provider: "anthropic",
            collection_paths: AGENT_SCREEN_PATHS,
            variants: &["hit_your_limit_v1"],
        },
        SurfaceSpec {
            id: "openai_chatgpt.codex_limit_message",
            provider: "openai-chatgpt",
            collection_paths: AGENT_SCREEN_PATHS,
            variants: &[
                "usage_limit_at_v2",
                "usage_limit_in_v1",
                "model_usage_limit_v1",
            ],
        },
        SurfaceSpec {
            id: "google_code_assist.gemini_cli_limit_message",
            provider: "google-code-assist",
            collection_paths: AGENT_SCREEN_PATHS,
            variants: &["usage_limit_reached_v1"],
        },
        // The browser collector's pages (milestones AL13 and AL24;
        // `ah_account_limits::browser_pages::BrowserService`, whose
        // `variant_ids` lists the same ids per surface): the in-page JSON
        // and the DOM fallback are variants of one surface.
        SurfaceSpec {
            id: "anthropic.claude_ai_usage_page",
            provider: "anthropic",
            collection_paths: BROWSER_PAGE_PATHS,
            variants: &["claude_json_v1", "claude_json_v2", "claude_dom_meters_v1"],
        },
        SurfaceSpec {
            id: "openai_chatgpt.usage_page",
            provider: "openai-chatgpt",
            collection_paths: BROWSER_PAGE_PATHS,
            variants: &["chatgpt_json_v1", "chatgpt_dom_meters_v1"],
        },
        SurfaceSpec {
            id: "cursor.dashboard_usage_page",
            provider: "cursor",
            collection_paths: BROWSER_PAGE_PATHS,
            variants: &["cursor_json_v1", "cursor_dom_meters_v1"],
        },
        SurfaceSpec {
            id: "xai.grok_rate_limits",
            provider: "xai",
            collection_paths: BROWSER_PAGE_PATHS,
            variants: &["grok_json_v1"],
        },
        // The proxy's limit-header table, one surface per header family it
        // reads (milestone AL22; `ah_account_limits::HeaderFamily::surface`).
        // The header parser has no variants: a header's name is its schema,
        // so its reports name `unknown`.
        SurfaceSpec {
            id: "anthropic.ratelimit_unified_headers",
            provider: "anthropic",
            collection_paths: PROXY_HEADER_PATHS,
            variants: &[],
        },
        SurfaceSpec {
            id: "anthropic_api.ratelimit_headers",
            provider: "anthropic-api",
            collection_paths: PROXY_HEADER_PATHS,
            variants: &[],
        },
        SurfaceSpec {
            id: "openai_chatgpt.codex_headers",
            provider: "openai-chatgpt",
            collection_paths: PROXY_HEADER_PATHS,
            variants: &[],
        },
        SurfaceSpec {
            id: "openai_api.ratelimit_headers",
            provider: "openai-api",
            collection_paths: PROXY_HEADER_PATHS,
            variants: &[],
        },
        // Milestone AL20: DeepSeek's and the Kimi platform's balances and
        // Z.ai's Coding Plan quota (`UsageEndpoint::DeepSeekBalance`,
        // `MoonshotBalance`, `ZaiQuotaLimit`). Appended, server first.
        SurfaceSpec {
            id: "deepseek.balance",
            provider: "deepseek",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1"],
        },
        SurfaceSpec {
            id: "moonshot.balance",
            provider: "moonshot",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1"],
        },
        SurfaceSpec {
            id: "zai.quota_limit",
            provider: "zai",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1"],
        },
        // Milestone AL29: MiniMax's Token Plan remains
        // (`UsageEndpoint::MinimaxRemains`). Appended, server first.
        SurfaceSpec {
            id: "minimax.remains",
            provider: "minimax",
            collection_paths: USAGE_BODY_PATHS,
            variants: &["v1"],
        },
    ],
};

/// The header surfaces' collection path: the observations they yield carry
/// `source = proxy_header` (milestone AL22).
const PROXY_HEADER_PATHS: &[&str] = &["proxy_header"];

/// The browser page surfaces' collection path: the observations they yield
/// carry `source = browser_page` (milestone AL13).
const BROWSER_PAGE_PATHS: &[&str] = &["browser_page"];

/// The agent-screen surfaces' collection path: the observations they yield
/// carry `source = agent_output` (milestone AL19).
const AGENT_SCREEN_PATHS: &[&str] = &["agent_output"];

/// A test-only second subsystem, which proves that the contract is not
/// specific to account limits (BI-AREQ6). Every id is invented.
#[cfg(any(test, feature = "test-registry"))]
pub const BREAKAGE_SELFTEST: SubsystemSpec = SubsystemSpec {
    id: "breakage-selftest",
    providers: &["selftest-provider"],
    collection_paths: &["selftest_api", "selftest_page"],
    surfaces: &[
        SurfaceSpec {
            id: "selftest.alpha",
            provider: "selftest-provider",
            collection_paths: &["selftest_api"],
            variants: &["v1", "v2"],
        },
        SurfaceSpec {
            id: "selftest.beta.page",
            provider: "selftest-provider",
            collection_paths: &["selftest_page"],
            variants: &["v1"],
        },
    ],
};

/// The production registry (no test-only entries), whatever the features.
pub const PRODUCTION_SUBSYSTEMS: &[SubsystemSpec] = &[ACCOUNT_LIMITS];

#[cfg(any(test, feature = "test-registry"))]
const ALL_SUBSYSTEMS: &[SubsystemSpec] = &[ACCOUNT_LIMITS, BREAKAGE_SELFTEST];
#[cfg(not(any(test, feature = "test-registry")))]
const ALL_SUBSYSTEMS: &[SubsystemSpec] = PRODUCTION_SUBSYSTEMS;

/// Every subsystem this build accepts: the production registry, plus
/// `breakage-selftest` when built with `cfg(test)` or the `test-registry`
/// feature.
pub fn subsystems() -> &'static [SubsystemSpec] {
    ALL_SUBSYSTEMS
}

/// The subsystem registered as `id`, if this build accepts it.
pub fn subsystem(id: &str) -> Option<&'static SubsystemSpec> {
    ALL_SUBSYSTEMS.iter().find(|subsystem| subsystem.id == id)
}

/// The grammars of registry ids (spec § Registry). The validator applies the
/// same grammars to the report's strings before looking them up, so a value
/// outside the grammar is refused as `invalid_charset` or `field_too_long`
/// rather than as `unregistered_*`.
pub mod grammar {
    use std::sync::LazyLock;

    use regex::Regex;

    fn compile(pattern: &str) -> Regex {
        // The patterns are literals of this module, covered by unit tests;
        // a failure here is a programming error caught by every test run.
        Regex::new(pattern).expect("registry grammar patterns are valid regular expressions")
    }

    static SUBSYSTEM_OR_PROVIDER: LazyLock<Regex> =
        LazyLock::new(|| compile(r"\A[a-z][a-z0-9-]{0,31}\z"));
    static COLLECTION_PATH: LazyLock<Regex> =
        LazyLock::new(|| compile(r"\A[a-z][a-z0-9_]{0,31}\z"));
    static SURFACE: LazyLock<Regex> =
        LazyLock::new(|| compile(r"\A[a-z][a-z0-9_]{0,31}(\.[a-z][a-z0-9_]{0,47}){1,2}\z"));
    static VARIANT: LazyLock<Regex> = LazyLock::new(|| compile(r"\A[a-z][a-z0-9_]{0,23}\z"));

    /// The longest subsystem or provider id, in bytes.
    pub const MAX_SUBSYSTEM_OR_PROVIDER_BYTES: usize = 32;
    /// The longest collection path, in bytes.
    pub const MAX_COLLECTION_PATH_BYTES: usize = 32;
    /// The longest surface id, in bytes (32 + 2 × 49).
    pub const MAX_SURFACE_BYTES: usize = 130;
    /// The longest variant, in bytes.
    pub const MAX_VARIANT_BYTES: usize = 24;

    /// Whether `id` is a well-formed subsystem id.
    pub fn is_subsystem_id(id: &str) -> bool {
        SUBSYSTEM_OR_PROVIDER.is_match(id)
    }

    /// Whether `id` is a well-formed provider id.
    pub fn is_provider_id(id: &str) -> bool {
        SUBSYSTEM_OR_PROVIDER.is_match(id)
    }

    /// Whether `id` is a well-formed collection path.
    pub fn is_collection_path(id: &str) -> bool {
        COLLECTION_PATH.is_match(id)
    }

    /// Whether `id` is a well-formed surface id.
    pub fn is_surface_id(id: &str) -> bool {
        SURFACE.is_match(id)
    }

    /// Whether `id` is a well-formed variant.
    pub fn is_variant(id: &str) -> bool {
        VARIANT.is_match(id)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn grammars_accept_and_refuse() {
            assert!(is_subsystem_id("account-limits"));
            assert!(!is_subsystem_id("Account-limits"));
            assert!(!is_subsystem_id("account_limits"));
            assert!(!is_subsystem_id(&"a".repeat(33)));
            assert!(is_collection_path("proxy_header"));
            assert!(!is_collection_path("proxy-header"));
            assert!(is_surface_id("anthropic.oauth_usage"));
            assert!(is_surface_id("selftest.beta.page"));
            assert!(!is_surface_id("anthropic"));
            assert!(!is_surface_id("a.b.c.d"));
            assert!(!is_surface_id("anthropic.oauth_usage\n"));
            assert!(is_variant("v1"));
            assert!(is_variant("unknown"));
            assert!(!is_variant("1v"));
            // The documented maximum lengths are the grammar's.
            let longest_surface = format!(
                "a{}.b{}.c{}",
                "x".repeat(31),
                "y".repeat(47),
                "z".repeat(47)
            );
            assert_eq!(longest_surface.len(), MAX_SURFACE_BYTES);
            assert!(is_surface_id(&longest_surface));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_close_the_tuple() {
        let limits = subsystem("account-limits").expect("registered");
        assert!(limits.has_provider("anthropic"));
        assert!(!limits.has_provider("google-api"));
        assert!(limits.has_collection_path("proxy_header"));
        assert!(
            limits
                .surface_for("anthropic.oauth_usage", "anthropic", "provider_api")
                .is_some()
        );
        // Right surface, wrong provider or collection path.
        assert!(
            limits
                .surface_for("anthropic.oauth_usage", "openai-chatgpt", "provider_api")
                .is_none()
        );
        assert!(
            limits
                .surface_for("anthropic.oauth_usage", "anthropic", "browser_page")
                .is_none()
        );
        let surface = limits
            .surface_for("anthropic.oauth_usage", "anthropic", "proxy_body")
            .expect("registered");
        assert!(surface.accepts_variant("v1"));
        assert!(surface.accepts_variant("v2"));
        assert!(surface.accepts_variant(UNKNOWN_VARIANT));
        assert!(!surface.accepts_variant("v99"));
        // cfg(test) includes the self-test subsystem.
        assert!(subsystem("breakage-selftest").is_some());
        assert!(!PRODUCTION_SUBSYSTEMS.iter().any(|s| s.id == "breakage-selftest"));
    }
}
