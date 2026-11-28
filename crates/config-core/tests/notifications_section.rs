// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[notifications]` section (`specs/Configuration.md` § "`[notifications]`
//! Section") loads with the two keys that bound the LLM API proxy's re-arm of
//! an ended monitor watch (`specs/Agent-Notification-Channel.md` § "Keeping the
//! monitor armed: proxy re-arm after expiry"), resolves them to their defaults
//! when no layer sets them, keeps the `slow-threshold` keys it already had, and
//! refuses a misspelled key, naming it.
//!
//! Driven through the real `parse_layer` load path with real TOML and the real
//! root schema. No mocks.

use ah_config_types::notifications::{
    DEFAULT_MONITOR_REARM_MAX, DEFAULT_MONITOR_REARM_MIN_INTERVAL, MonitorRearmBounds,
    NotificationsConfig,
};
use config_core::{LayerFault, Scope, loader::parse_layer};

fn bounds_of(toml: &str) -> (MonitorRearmBounds, Vec<String>) {
    let layer = parse_layer(toml, Scope::User).expect("the layer loads");
    NotificationsConfig::from_resolved(&layer.json)
        .expect("the section reads")
        .monitor_rearm_bounds()
}

#[test]
fn the_monitor_rearm_keys_parse_and_default() {
    assert_eq!(DEFAULT_MONITOR_REARM_MIN_INTERVAL.as_secs(), 300);
    assert_eq!(DEFAULT_MONITOR_REARM_MAX, 200);
    assert_eq!(
        bounds_of(""),
        (
            MonitorRearmBounds {
                min_interval_secs: 300,
                max: 200
            },
            vec![]
        ),
        "no layer sets them: 5 minutes and 200"
    );
    assert_eq!(
        bounds_of("[notifications]\nslow-threshold = \"2h\"\n"),
        (MonitorRearmBounds::default(), vec![]),
        "a section with only the slow threshold keeps the re-arm defaults"
    );
    assert_eq!(
        bounds_of(
            "[notifications]\nmonitor-rearm-min-interval = \"10m\"\nmonitor-rearm-max = 48\n\
             slow-threshold = 3600\n[notifications.slow-threshold-per-command]\nreview = \"2h\"\n"
        ),
        (
            MonitorRearmBounds {
                min_interval_secs: 600,
                max: 48
            },
            vec![]
        )
    );
    assert_eq!(
        bounds_of("[notifications]\nmonitor-rearm-min-interval = 90\nmonitor-rearm-max = \"7\"\n")
            .0,
        MonitorRearmBounds {
            min_interval_secs: 90,
            max: 7
        },
        "a bare number is seconds, and a count may be written as a string"
    );
}

#[test]
fn a_malformed_rearm_value_is_named_and_the_default_kept() {
    let (bounds, errors) = bounds_of("[notifications]\nmonitor-rearm-min-interval = \"5 min\"\n");
    assert_eq!(bounds, MonitorRearmBounds::default());
    assert!(
        errors.len() == 1 && errors[0].starts_with("notifications.monitor-rearm-min-interval:"),
        "{errors:?}"
    );
}

#[test]
fn a_misspelled_notifications_key_fails_the_layer_load_and_names_the_key() {
    let faults = parse_layer("[notifications]\nmonitor-rearm-maximum = 3\n", Scope::User)
        .expect_err("a misspelled [notifications] key must refuse the layer");
    let named = faults.iter().any(|fault| match fault {
        LayerFault::Key { key, problem } => {
            key == "notifications" && problem.contains("monitor-rearm-maximum")
        }
        _ => false,
    });
    assert!(named, "the fault names the misspelled key: {faults:?}");
}

/// `ah task --notifications <yes|no>` (`specs/CLI/task.md`) puts a top-level
/// scalar `notifications` key in the flag layer, and a file layer may set it
/// too (`notifications = "no"`, pinned with `enforced`). Typing the
/// `[notifications]` table must not refuse that scalar: a refused layer is
/// dropped whole, so every other key of the file would go with it.
#[test]
fn a_scalar_notifications_toggle_still_loads_its_layer() {
    for toml in [
        "enforced = [\"notifications\"]\nnotifications = \"no\"\ndelivery = \"pr\"\n",
        "notifications = true\n",
    ] {
        let layer = parse_layer(toml, Scope::System)
            .unwrap_or_else(|faults| panic!("the layer loads: {toml:?} {faults:?}"));
        assert!(layer.json.get("notifications").is_some_and(|value| !value.is_object()));
        assert_eq!(
            NotificationsConfig::from_resolved(&layer.json),
            Ok(NotificationsConfig::default()),
            "the toggle is not the [notifications] table: the re-arm keeps its defaults"
        );
    }
}
