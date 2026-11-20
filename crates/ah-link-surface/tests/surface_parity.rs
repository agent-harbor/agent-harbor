// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parity of the surface decision between the Rust mirror and the Electron
//! parser (AUL-AREQ2, decisions L1-L4).
//!
//! Mocks: none. The decision is a pure function of its inputs, so the test
//! runs the real `decide` over the real table. The same JSON fixture is read by
//! `electron-app/src/main/__tests__/protocol-handler-surface-parity.test.ts`,
//! which drives the real TypeScript parser. A change to one side that the other
//! does not make fails one of the two tests.

use ah_link_surface::{
    Notice, PORTAL_PAGES, Refusal, Surface, SurfaceRequest, TargetKind, decide, portal_page,
};
use serde_json::Value;

const FIXTURE: &str = include_str!("fixtures/surface-links.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("the surface fixture is valid JSON")
}

#[test]
fn fixture_portal_table_is_the_rust_table() {
    let fixture = fixture();
    let rows = fixture["portalPages"].as_array().expect("portalPages is an array");
    assert_eq!(
        rows.len(),
        PORTAL_PAGES.len(),
        "the page tables differ in size"
    );
    for row in rows {
        let page = row["page"].as_str().expect("page");
        let entry = portal_page(page).unwrap_or_else(|| panic!("{page} missing from Rust table"));
        assert_eq!(
            entry.route,
            row["route"].as_str().expect("route"),
            "route of {page}"
        );
        assert_eq!(
            entry.tui,
            row["tui"].as_bool().expect("tui"),
            "tui flag of {page}"
        );
        assert!(
            entry.route.starts_with("/portal/"),
            "{page} routes outside /portal/"
        );
    }
}

#[test]
fn every_surface_case_resolves_as_the_fixture_says() {
    let fixture = fixture();
    let cases = fixture["cases"].as_array().expect("cases is an array");
    assert!(
        cases.len() >= 15,
        "the fixture carries the whole decision table"
    );
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let target = match case["target"].as_str().expect("target") {
            "task" => TargetKind::Task,
            "shared" => TargetKind::Shared,
            "portal" => TargetKind::Portal,
            other => panic!("{name}: unknown target {other}"),
        };
        let page = case["page"].as_str();
        let surface_values: Vec<&str> = case["surfaceParams"]
            .as_array()
            .expect("surfaceParams")
            .iter()
            .map(|v| v.as_str().expect("surface value"))
            .collect();
        let default_surface = parse_surface(case["defaultSurface"].as_str().expect("default"));
        let request = SurfaceRequest {
            target,
            page,
            launch_tui: case["tuiParam"].as_bool().expect("tuiParam"),
            surface_values: &surface_values,
            default_surface,
            tui_available: case["tuiAvailable"].as_bool().expect("tuiAvailable"),
        };
        let expect = &case["expect"];
        match decide(&request) {
            Ok(decision) => {
                assert_eq!(
                    expect["ok"], true,
                    "{name}: expected a refusal, got {decision:?}"
                );
                assert_eq!(
                    decision.surface.as_str(),
                    expect["surface"].as_str().expect("surface"),
                    "{name}: surface"
                );
                let notice = decision.notice.map(Notice::code);
                assert_eq!(notice, expect["notice"].as_str(), "{name}: notice");
            }
            Err(refusal) => {
                assert_eq!(
                    expect["ok"], false,
                    "{name}: expected success, got {refusal:?}"
                );
                assert_eq!(
                    refusal.code(),
                    expect["refusal"].as_str().expect("refusal"),
                    "{name}: refusal code"
                );
            }
        }
    }
}

#[test]
fn every_refusal_code_of_the_surface_decision_is_covered_by_the_fixture() {
    let fixture = fixture();
    let mut seen: Vec<&str> = fixture["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .filter_map(|c| c["expect"]["refusal"].as_str())
        .collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(
        seen,
        vec!["invalid-surface", "surface-contradiction", "unknown-page"]
    );
}

#[test]
fn a_tui_link_cannot_name_a_url_or_a_route() {
    // The only parameter a link may pass to the decision is `surface`; any other
    // value cannot reach the surface, the page or a route. An unknown page with
    // a URL in its name is refused before the surface is read.
    let request = SurfaceRequest {
        target: TargetKind::Portal,
        page: Some("https:%2f%2fevil.example"),
        launch_tui: false,
        surface_values: &["tui"],
        default_surface: Surface::App,
        tui_available: true,
    };
    assert_eq!(decide(&request).unwrap_err(), Refusal::UnknownPage);
}

fn parse_surface(value: &str) -> Surface {
    match value {
        "app" => Surface::App,
        "tui" => Surface::Tui,
        other => panic!("unknown surface in the fixture: {other}"),
    }
}
