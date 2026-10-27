// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry is well-formed and append-only
//! (`specs/Breakage-Ingestion-API.md` § Registry), milestone BI1.
//!
//! `tests/fixtures/registry-v1.snapshot` lists every production registry
//! entry, one fact per line. The registry must contain every line of it:
//! removing or renaming an id fails here. An addition passes, and the test
//! log names the lines to append to the snapshot so the next change pins
//! them too.
//!
//! # Mocks
//!
//! None. The tests read the real registry, the checked-in snapshot and the
//! real account limits model.

mod common;

use std::collections::BTreeSet;

use ah_account_limits::browser_pages::BrowserService;
use ah_account_limits::{LimitProvider, LimitSource, UsageEndpoint};
use ah_breakage_report::registry::{
    self, PRODUCTION_SUBSYSTEMS, SubsystemSpec, UNKNOWN_VARIANT, grammar,
};
use common::TestLog;

const SNAPSHOT: &str = include_str!("fixtures/registry-v1.snapshot");

/// One line per fact of `subsystems`, in the snapshot's format.
fn render(subsystems: &[SubsystemSpec]) -> BTreeSet<String> {
    let mut lines = BTreeSet::new();
    for subsystem in subsystems {
        let id = subsystem.id;
        lines.insert(format!("subsystem {id}"));
        for provider in subsystem.providers {
            lines.insert(format!("subsystem {id} provider {provider}"));
        }
        for path in subsystem.collection_paths {
            lines.insert(format!("subsystem {id} collection_path {path}"));
        }
        for surface in subsystem.surfaces {
            let sid = surface.id;
            lines.insert(format!(
                "subsystem {id} surface {sid} provider {}",
                surface.provider
            ));
            for path in surface.collection_paths {
                lines.insert(format!(
                    "subsystem {id} surface {sid} collection_path {path}"
                ));
            }
            for variant in surface.variants {
                lines.insert(format!("subsystem {id} surface {sid} variant {variant}"));
            }
        }
    }
    lines
}

#[test]
fn test_bi1_registry_matches_snapshot() {
    let mut log = TestLog::create("test_bi1_registry_matches_snapshot");

    // Every id matches its grammar, and the entries are internally
    // consistent.
    for subsystem in registry::subsystems() {
        assert!(grammar::is_subsystem_id(subsystem.id), "{}", subsystem.id);
        let mut providers = BTreeSet::new();
        for provider in subsystem.providers {
            assert!(grammar::is_provider_id(provider), "{provider}");
            assert!(providers.insert(*provider), "duplicate provider {provider}");
        }
        let mut paths = BTreeSet::new();
        for path in subsystem.collection_paths {
            assert!(grammar::is_collection_path(path), "{path}");
            assert!(paths.insert(*path), "duplicate collection path {path}");
        }
        let mut surfaces = BTreeSet::new();
        for surface in subsystem.surfaces {
            assert!(grammar::is_surface_id(surface.id), "{}", surface.id);
            assert!(
                surfaces.insert(surface.id),
                "duplicate surface {}",
                surface.id
            );
            assert!(
                subsystem.has_provider(surface.provider),
                "{}: provider {} is not the subsystem's",
                surface.id,
                surface.provider
            );
            assert!(!surface.collection_paths.is_empty(), "{}", surface.id);
            for path in surface.collection_paths {
                assert!(
                    subsystem.has_collection_path(path),
                    "{}: collection path {path} is not the subsystem's",
                    surface.id
                );
            }
            for variant in surface.variants {
                assert!(grammar::is_variant(variant), "{variant}");
                assert_ne!(*variant, UNKNOWN_VARIANT, "`unknown` is implicit");
            }
        }
    }
    let mut ids = BTreeSet::new();
    for subsystem in registry::subsystems() {
        assert!(
            ids.insert(subsystem.id),
            "duplicate subsystem {}",
            subsystem.id
        );
    }

    // Append-only: the production registry is a superset of the snapshot.
    let snapshot: BTreeSet<String> = SNAPSHOT
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect();
    assert!(!snapshot.is_empty(), "the snapshot has entries");
    let current = render(PRODUCTION_SUBSYSTEMS);
    let removed: Vec<&String> = snapshot.difference(&current).collect();
    let added: Vec<&String> = current.difference(&snapshot).collect();
    for line in &added {
        log.line(format!("append to the snapshot: {line}"));
    }
    for line in &removed {
        log.line(format!("removed or renamed: {line}"));
    }
    assert!(
        removed.is_empty(),
        "the registry is append-only, but {} snapshot entr(y/ies) are gone; see {}",
        removed.len(),
        log.location()
    );

    // The test-only subsystem exists exactly when the feature is on, and is
    // never part of the production registry.
    let selftest = registry::subsystem("breakage-selftest");
    if cfg!(feature = "test-registry") {
        assert!(
            selftest.is_some(),
            "test-registry builds include breakage-selftest"
        );
    } else {
        assert!(
            selftest.is_none(),
            "default builds refuse breakage-selftest"
        );
    }
    assert!(PRODUCTION_SUBSYSTEMS.iter().all(|s| s.id != "breakage-selftest"));
    assert!(snapshot.iter().all(|line| !line.contains("breakage-selftest")));
}

/// The `account-limits` entry agrees with the account limits model it
/// describes (spec § Account limits handoff), so the two cannot drift apart:
/// every surface's registered variants are the ones its parsers declare
/// (spec § Collector health, "Variant recognition", rule 1; milestone AL24).
#[test]
fn test_bi1_registry_account_limits_entry_matches_the_model() {
    let entry = registry::subsystem("account-limits").expect("registered");

    let providers: Vec<&str> = LimitProvider::ALL
        .iter()
        .filter(|provider| provider.has_limit_source())
        .map(|provider| provider.as_str())
        .collect();
    assert_eq!(entry.providers, providers.as_slice());

    let not_collection_paths = [
        LimitSource::LegacyAccountsToml,
        LimitSource::CredentialMetadata,
    ];
    let paths: Vec<&str> = LimitSource::ALL
        .iter()
        .filter(|source| !not_collection_paths.contains(source))
        .map(|source| source.as_str())
        .collect();
    assert_eq!(entry.collection_paths, paths.as_slice());

    for endpoint in UsageEndpoint::ALL {
        for collection_path in [LimitSource::ProxyBody, LimitSource::ProviderApi] {
            let surface = entry
                .surface_for(
                    endpoint.surface(),
                    endpoint.limit_provider().as_str(),
                    collection_path.as_str(),
                )
                .unwrap_or_else(|| {
                    panic!(
                        "{} is registered for {}",
                        endpoint.surface(),
                        collection_path.as_str()
                    )
                });
            // Milestone AL24: the registered variants are exactly the ones
            // the body parsers declare (the Code Assist surface also names
            // the collector's `loadCodeAssist` answer).
            assert_eq!(
                surface.variants,
                endpoint.variant_ids().as_slice(),
                "{}",
                endpoint.surface()
            );
        }
    }
    // Milestone AL19: the agents' usage screens, with every variant the
    // screen parsers declare, read through `agent_output`.
    for surface in ah_account_limits::screens::ScreenSurface::ALL {
        let registered = entry
            .surface_for(
                surface.id(),
                surface.limit_provider().as_str(),
                LimitSource::AgentOutput.as_str(),
            )
            .unwrap_or_else(|| panic!("{} is registered for agent_output", surface.id()));
        assert_eq!(
            registered.variants,
            ah_account_limits::screens::surface_variant_ids(*surface).as_slice(),
            "{}",
            surface.id()
        );
    }
    // Milestone AL19b: the agents' limit messages, with every pattern the
    // message parser declares, read through `agent_output`.
    for surface in ah_account_limits::text::MessageSurface::ALL {
        let registered = entry
            .surface_for(
                surface.id(),
                surface.limit_provider().as_str(),
                LimitSource::AgentOutput.as_str(),
            )
            .unwrap_or_else(|| panic!("{} is registered for agent_output", surface.id()));
        assert_eq!(
            registered.variants,
            surface.variant_ids().as_slice(),
            "{}",
            surface.id()
        );
    }
    // Milestone AL24: the browser collector's page surfaces, with every
    // variant the page parsers declare (the in-page JSON and the DOM
    // fallback), read through `browser_page`.
    for service in BrowserService::ALL {
        let registered = entry
            .surface_for(
                service.surface(),
                service.limit_provider().as_str(),
                LimitSource::BrowserPage.as_str(),
            )
            .unwrap_or_else(|| panic!("{} is registered for browser_page", service.surface()));
        assert_eq!(
            registered.variants,
            service.variant_ids().as_slice(),
            "{}",
            service.surface()
        );
    }
    // Milestone AL22: the header table's families, one `proxy_header`
    // surface each (the Codex credits headers share the Codex surface),
    // with no variant: the header parser has none.
    let mut header_surfaces = BTreeSet::new();
    for family in ah_account_limits::HeaderFamily::ALL {
        let surface = family.surface();
        let registered = entry
            .surface_for(surface, registered_header_provider(surface), "proxy_header")
            .unwrap_or_else(|| panic!("{surface} is registered for proxy_header"));
        assert!(registered.variants.is_empty(), "{surface}");
        header_surfaces.insert(surface);
    }
    // Every surface the registry lists is one of these, so a surface added
    // on either side alone fails here.
    assert_eq!(
        entry.surfaces.len(),
        UsageEndpoint::ALL.len()
            + ah_account_limits::screens::ScreenSurface::ALL.len()
            + ah_account_limits::text::MessageSurface::ALL.len()
            + BrowserService::ALL.len()
            + header_surfaces.len()
    );
}

/// The provider a header surface is registered under: the provider of the
/// convention the family follows.
fn registered_header_provider(surface: &str) -> &'static str {
    match surface.split('.').next() {
        Some("anthropic") => "anthropic",
        Some("anthropic_api") => "anthropic-api",
        Some("openai_chatgpt") => "openai-chatgpt",
        Some("openai_api") => "openai-api",
        other => panic!("no provider known for the header surface {other:?}"),
    }
}
