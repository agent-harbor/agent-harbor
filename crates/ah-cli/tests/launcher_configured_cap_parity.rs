// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operator's `[credentials.selection] max-concurrent-per-account` reaches
//! the local launcher exactly as it reaches the proxy host (`MAS-INV7`,
//! `MAS-CON1`; `specs/Credentials-Management.md` § #mas-admission, milestone
//! EWS5): the launcher used to rank on the shipped cap of 2 whatever the file
//! said, and used to read no `[credentials.selection]` table at all.
//!
//! # Mocks
//!
//! None. ONE configuration file is written to the user configuration location
//! (`$AH_HOME/config.toml`) and read the way each site really reads it: the
//! proxy host through `RegistryCredentialSource::selection_settings` (its
//! file-reading entry, `SelectionSettings::from_file`), the launcher through
//! `ah_cli::agent::credential_selection::launcher_credentials_config` (the
//! function every launch path builds its credentials configuration with, which
//! loads the resolved configuration). Both rank real registry [`Account`]
//! values over a real `LimitBook` fed with the Anthropic unified limit headers,
//! through the real proxy `candidate_order_admitted` and the real launcher
//! `select_credential_with_admission`. The fixtures are invented and carry no
//! credential. The process environment is redirected to a temporary directory
//! and restored; the test is `serial(env)` for that reason.

use std::path::Path;

use ah_cli::agent::credential_selection::{
    launcher_credentials_config, select_credential_with_admission,
};
use ah_credentials::{
    Account, AdmissionInputs, LaunchClass, LiveSessionCounts, RotationState, SelectionStrategy,
};
use ah_domain_types::AgentSoftware;
use chrono::Utc;
use llm_api_proxy::remote::injection::RegistryCredentialSource;
use llm_api_proxy::remote::selection::{LimitBook, OrderInputs, candidate_order_admitted};

#[path = "common/env_restore.rs"]
mod env_restore;
use env_restore::EnvRestore;

const HOUR: i64 = 3_600;

/// `busy` reports only its weekly window (80 % used, resets in 40 h), so it has
/// no binding window: the weekly gate decides it within the configured cap
/// (`#mas-weekly-admission`, `OD-40`), and its 20 points cover the tapering
/// reserve (about 8 points at 40 h) and the expected use of 26 sessions, so at
/// every load of the test only the cap excludes it; it is also the
/// account the expiry-weighted ordering prefers. `idle` reports a weekly window
/// (10 % used, resets in 100 h) and a 5-hour window (10 % used), carries no
/// load and is the only alternative.
fn limit_book(wall: i64) -> LimitBook {
    let book = LimitBook::default();
    // (account, weekly used, weekly reset in hours, 5-hour used and reset in hours)
    type FiveHour = Option<(&'static str, i64)>;
    let fixture: [(&str, &str, i64, FiveHour); 2] = [
        ("busy", "0.80", 40, None),
        ("idle", "0.10", 100, Some(("0.10", 4))),
    ];
    for (name, weekly_used, weekly_hours, five_hour) in fixture {
        let weekly_reset = (wall + weekly_hours * HOUR).to_string();
        let mut pairs = vec![
            (
                "anthropic-ratelimit-unified-7d-status",
                "allowed".to_string(),
            ),
            (
                "anthropic-ratelimit-unified-7d-utilization",
                weekly_used.to_string(),
            ),
            ("anthropic-ratelimit-unified-7d-reset", weekly_reset),
        ];
        if let Some((used, hours)) = five_hour {
            pairs.extend([
                (
                    "anthropic-ratelimit-unified-5h-status",
                    "allowed".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    used.to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    (wall + hours * HOUR).to_string(),
                ),
            ]);
        }
        let recorded = book.observe_headers(
            AgentSoftware::Claude,
            name,
            pairs.iter().map(|(key, value)| (*key, value.as_str())),
            wall * 1000,
        );
        assert!(!recorded.is_empty(), "the headers of {name} were not read");
    }
    book
}

fn accounts() -> Vec<Account> {
    ["busy", "idle"]
        .iter()
        .map(|name| Account::new((*name).to_string(), AgentSoftware::Claude))
        .collect()
}

/// The account the proxy host's step-4 selection chooses at `live_busy` live
/// sessions on `busy`, under the settings it reads from `config_file`.
fn proxy_choice(config_file: &Path, book: &LimitBook, live_busy: u32) -> (String, u32) {
    let source = RegistryCredentialSource::new(Some(config_file.to_path_buf()), None);
    let settings = source.selection_settings();
    let weights = settings.weights_for(&AgentSoftware::Claude);
    let accounts = accounts();
    let live = LiveSessionCounts::from([("busy".to_string(), live_busy), ("idle".to_string(), 0)]);
    let limited = std::collections::HashSet::new();
    let snapshots = book.snapshots();
    let rotation = RotationState::default();
    let order = candidate_order_admitted(
        &OrderInputs {
            agent: AgentSoftware::Claude,
            accounts: &accounts,
            policy: None,
            default_account: None,
            session_affinity: None,
            session_affinity_live: false,
            native_session_affinity: None,
            forked_from_affinity: None,
            associated_account: None,
            exclude: &[],
            alternates_only: false,
            live: &live,
            limited: &limited,
            limits: &snapshots,
            weights: &weights,
            overdue: &settings.overdue,
            rotation: &rotation,
            now: Utc::now(),
        },
        &AdmissionInputs::new(LaunchClass::Interactive),
    )
    .expect("the proxy site ranks");
    (
        order.ranked.first().expect("an admitted account").name.clone(),
        weights.max_concurrent_per_account,
    )
}

/// The account the launcher chooses, under the credentials configuration the
/// launcher loads, and the cap that configuration carries.
async fn launcher_choice(book: &LimitBook, live_busy: u32) -> (String, Option<u32>) {
    let mut config = launcher_credentials_config().expect("the launcher's configuration loads");
    // The strategy is not part of what is under test: the balanced strategy is
    // the one that applies the cap.
    config.selection_strategy = SelectionStrategy::Balanced;
    let configured = config.selection.as_ref().and_then(|s| s.max_concurrent_per_account);
    let live = LiveSessionCounts::from([("busy".to_string(), live_busy), ("idle".to_string(), 0)]);
    let selected = select_credential_with_admission(
        &config,
        &AgentSoftware::Claude,
        &accounts(),
        None,
        &live,
        &book.snapshots(),
        LaunchClass::Interactive,
    )
    .await
    .expect("the launcher selects");
    (selected.account.name, configured)
}

/// `test_launcher_and_proxy_site_apply_the_same_configured_cap`: one
/// configuration file, read by both sites, gives the same choice at every load
/// and the cap the file says: with `max-concurrent-per-account = 25` an account
/// with 2 or 3 live sessions is admitted (and chosen) at both sites where the
/// shipped cap of 2 excludes it; with 4 the same holds below 4; unset keeps 2.
#[tokio::test]
#[serial_test::serial(env)]
async fn test_launcher_and_proxy_site_apply_the_same_configured_cap() {
    let home = tempfile::tempdir().expect("tempdir");
    let _env = EnvRestore::redirect(&[
        ("AH_HOME", Some(home.path())),
        ("XDG_CONFIG_HOME", Some(&home.path().join("xdg"))),
        ("HOME", Some(home.path())),
        ("AH_USER_CONFIG_LOCATION", None),
        ("_AH_INTERNAL_CREDENTIALS_STORAGE_PATH", None),
    ]);
    let config_file = home.path().join("config.toml");
    let book = limit_book(Utc::now().timestamp());

    // (the file's `[credentials.selection]` body, the cap it configures)
    let cases: [(&str, Option<u32>, u32); 3] = [
        ("max-concurrent-per-account = 25\n", Some(25), 25),
        ("max-concurrent-per-account = 4\n", Some(4), 4),
        // Unset: a selection table that sets no cap.
        (
            "[credentials.selection.overdue-boost.agents.codex]\ntarget = \"3d\"\n",
            None,
            2,
        ),
    ];
    let mut differing_loads = Vec::new();
    for (body, configured, effective) in cases {
        let text = if body.starts_with('[') {
            body.to_string()
        } else {
            format!("[credentials.selection]\n{body}")
        };
        std::fs::write(&config_file, &text).expect("write the configuration");

        for live_busy in [1_u32, 2, 3, 4, 24, 25, 26] {
            let (proxy, proxy_cap) = proxy_choice(&config_file, &book, live_busy);
            let (launcher, launcher_configured) = launcher_choice(&book, live_busy).await;
            assert_eq!(proxy_cap, effective, "the proxy site's cap under {text:?}");
            assert_eq!(
                launcher_configured, configured,
                "the launcher loaded the file's cap under {text:?}"
            );
            assert_eq!(
                proxy, launcher,
                "both sites choose the same account at {live_busy} live sessions under {text:?}"
            );
            let expected = if live_busy < effective {
                "busy"
            } else {
                "idle"
            };
            assert_eq!(
                launcher, expected,
                "the cap is {effective}: {live_busy} live sessions under {text:?}"
            );
            if live_busy == 2 || live_busy == 3 {
                differing_loads.push((effective, live_busy, launcher));
            }
        }
    }

    // Vacuity guard: the fixture has outcomes that the cap decides. With 2 and
    // 3 live sessions `busy` is chosen under 25 and excluded under the shipped
    // 2, so a launcher still on the shipped cap cannot pass.
    assert!(
        differing_loads.contains(&(25, 2, "busy".to_string()))
            && differing_loads.contains(&(2, 2, "idle".to_string())),
        "the fixture must decide differently at cap 25 and cap 2: {differing_loads:?}"
    );
    assert!(
        differing_loads.contains(&(4, 3, "busy".to_string()))
            && differing_loads.contains(&(2, 3, "idle".to_string())),
        "the fixture must decide differently at cap 4 and cap 2: {differing_loads:?}"
    );

    // The loaded launcher configuration carries the file's cap, not the default.
    std::fs::write(
        &config_file,
        "[credentials.selection]\nmax-concurrent-per-account = 25\n",
    )
    .expect("write the configuration");
    let loaded = launcher_credentials_config().expect("loads");
    assert_eq!(
        loaded.selection.as_ref().and_then(|s| s.max_concurrent_per_account),
        Some(25)
    );
    assert_eq!(loaded.selection_weights().max_concurrent_per_account, 25);
}
