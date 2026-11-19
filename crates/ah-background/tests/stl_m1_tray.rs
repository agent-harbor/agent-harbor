// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M1: the tray behaviour that had no test (menu model, click mapping,
//! per-state colours and periods, audio overlay distinctness, macOS
//! light/dark ink).
//!
//! Mocks: none. Everything here is a pure function of the tray model
//! (`tray_menu_entries`, `action_for_tray_input`, `ActivityState`,
//! `render_activity_icon`, `render_tray_icon`, `TrayModel`), which is the
//! boundary the platform tray reads; the native menu and status item need a
//! display and are covered by the live pass (STL-M17) and the Linux
//! StatusNotifierItem test.
//!
//! The expected values below are copied from the tables in
//! `specs/Agent-Harbor-GUI.md` ("Activity states"), not from the code.

use std::{collections::HashSet, time::Duration};

use ah_background::{
    RgbaColor, TrayAction, TrayAudioState, TrayInput, TrayMouseButton, TrayMouseButtonState,
    action_for_tray_input,
    tray::{
        ListeningMenu, TRAY_MENU_ACTION_IDS, TRAY_MENU_ALWAYS_ON_ID, TRAY_MENU_FLEET_PREFIX,
        TRAY_MENU_OPEN_LINK_PREFIX, TrayMenuEntry, TrayMenuSections, TrayModel, TrayUpdate,
        menu_opens_on_left_click, render_tray_icon, tray_menu_entries,
    },
    tray_activity::{
        ActivityState, ExecutorActivity, RenderOptions, TrayActivity, TraySettings, compute_alpha,
        render_activity_icon,
    },
    tray_feedback::FeedbackEntry,
};

/// A menu with every optional section present.
fn full_sections() -> TrayMenuSections {
    let mut model = TrayModel::new(false, TraySettings::default());
    let now = 1_800_000_000_000;
    model.apply(
        TrayUpdate::Feedback(vec![FeedbackEntry {
            feedback_id: "f1".to_owned(),
            question: "Ship it?".to_owned(),
            link: "http://127.0.0.1:3001/tasks/t1".to_owned(),
            missing: vec!["answering in place".to_owned()],
            live: true,
            derived_mockup: true,
        }]),
        now,
    );
    model.apply(
        TrayUpdate::Activity(Some(TrayActivity {
            active_agents: 1,
            tokens_per_sec: 10.0,
            fleet: true,
            executors: vec![
                ExecutorActivity {
                    device_name: "builder".to_owned(),
                    active_agents: 1,
                    tokens_per_sec: 10.0,
                    online: true,
                },
                ExecutorActivity {
                    device_name: "sleeper".to_owned(),
                    active_agents: 0,
                    tokens_per_sec: 0.0,
                    online: false,
                },
            ],
            ..TrayActivity::default()
        })),
        now,
    );
    model.apply(
        TrayUpdate::Listening(ListeningMenu {
            enabled: true,
            phrase: "Harbor, please".to_owned(),
            managed: false,
        }),
        now,
    );
    model.menu_sections()
}

#[test]
fn test_tray_menu_ids_all_map_to_reachable_actions() {
    for (name, sections) in [
        ("empty", TrayMenuSections::default()),
        ("full", full_sections()),
    ] {
        let entries = tray_menu_entries(&sections);
        let ids: Vec<&str> = entries
            .iter()
            .filter_map(|entry| match entry {
                TrayMenuEntry::Item { id, .. } => Some(id.as_str()),
                TrayMenuEntry::Separator => None,
            })
            .collect();
        assert!(ids.len() >= 5, "{name}: the menu has its fixed entries");

        // Every enabled item maps to an action; a menu item that maps to
        // nothing is a dead row.
        for entry in &entries {
            if let TrayMenuEntry::Item {
                id,
                label,
                enabled: true,
                ..
            } = entry
            {
                assert!(
                    action_for_tray_input(&TrayInput::MenuItem { id: id.clone() }).is_some(),
                    "{name}: enabled menu item {label:?} (id {id:?}) maps to no action"
                );
            }
            // Headings and disabled rows carry no id of their own that maps.
            if let TrayMenuEntry::Item {
                id,
                enabled: false,
                label,
                ..
            } = entry
            {
                if id.is_empty() {
                    assert_eq!(
                        action_for_tray_input(&TrayInput::MenuItem { id: id.clone() }),
                        None,
                        "{name}: {label:?}"
                    );
                }
            }
        }

        // Every fixed id that maps to an action is reachable from the menu,
        // except the listening switch, which is shown once the listener's
        // state is known.
        for fixed in TRAY_MENU_ACTION_IDS {
            if *fixed == TRAY_MENU_ALWAYS_ON_ID && sections.listening.is_none() {
                assert!(!ids.contains(fixed), "{name}: switch hidden until known");
                continue;
            }
            assert!(
                ids.contains(fixed),
                "{name}: id {fixed:?} maps to an action but is not in the menu"
            );
            assert!(
                action_for_tray_input(&TrayInput::MenuItem {
                    id: (*fixed).to_owned()
                })
                .is_some(),
                "{name}: listed id {fixed:?} maps to no action"
            );
        }

        // And the other way: a fixed (payload-free) id in the menu is listed.
        for id in &ids {
            let payload_row = id.starts_with(TRAY_MENU_OPEN_LINK_PREFIX)
                || id.starts_with(TRAY_MENU_FLEET_PREFIX)
                || id.is_empty();
            assert!(
                payload_row || TRAY_MENU_ACTION_IDS.contains(id),
                "{name}: menu id {id:?} is not in TRAY_MENU_ACTION_IDS"
            );
        }
        let unique: HashSet<&&str> = ids.iter().filter(|id| !id.is_empty()).collect();
        assert_eq!(
            unique.len(),
            ids.iter().filter(|id| !id.is_empty()).count(),
            "{name}: menu ids are unique"
        );
    }

    let full = tray_menu_entries(&full_sections());
    let has = |prefix: &str| {
        full.iter()
            .any(|entry| matches!(entry, TrayMenuEntry::Item { id, .. } if id.starts_with(prefix)))
    };
    assert!(has(TRAY_MENU_OPEN_LINK_PREFIX), "a feedback row is a link");
    assert!(has(TRAY_MENU_FLEET_PREFIX), "a fleet row exists");
}

#[test]
fn test_tray_click_mapping_per_platform() {
    let click = |button, state| TrayInput::IconClick { button, state };
    let left_up = action_for_tray_input(&click(TrayMouseButton::Left, TrayMouseButtonState::Up));

    // The release of the primary button toggles the launcher; presses, the
    // middle button and (menu handled natively) the secondary button map to
    // nothing, on every platform.
    assert_eq!(left_up, Some(TrayAction::ToggleWindow));
    for (button, state) in [
        (TrayMouseButton::Left, TrayMouseButtonState::Down),
        (TrayMouseButton::Right, TrayMouseButtonState::Up),
        (TrayMouseButton::Right, TrayMouseButtonState::Down),
        (TrayMouseButton::Middle, TrayMouseButtonState::Up),
        (TrayMouseButton::Middle, TrayMouseButtonState::Down),
    ] {
        assert_eq!(
            action_for_tray_input(&click(button, state)),
            None,
            "{button:?} {state:?}"
        );
    }

    // The menu: on macOS (the menu bar convention) any click opens it; on
    // Windows and Linux the secondary click does and the primary click
    // toggles the launcher.
    #[cfg(target_os = "macos")]
    assert!(menu_opens_on_left_click());
    #[cfg(target_os = "windows")]
    assert!(!menu_opens_on_left_click());
    #[cfg(target_os = "linux")]
    assert!(!menu_opens_on_left_click());
}

/// `specs/Agent-Harbor-GUI.md` "Activity states": state, body colour, period
/// in ms (None: static) and the depth at the dim trough.
const SPEC_TABLE: [(ActivityState, u32, Option<u64>, f64); 8] = [
    (ActivityState::IdleFresh, 0xf15a3a, Some(1500), 0.65),
    (ActivityState::IdleSettling, 0xf59e0b, Some(2500), 0.85),
    (ActivityState::IdleCalm, 0x9ca3af, None, 1.0),
    (ActivityState::Stalled, 0xef4444, Some(1300), 0.60),
    (ActivityState::Low, 0xf97316, Some(1700), 0.70),
    (ActivityState::BelowTarget, 0xeab308, Some(2200), 0.78),
    (ActivityState::NearTarget, 0x22c55e, None, 1.0),
    (ActivityState::AboveTarget, 0x3b82f6, Some(3500), 0.85),
];

/// The pixel of the top constellation dot, which no badge covers.
fn top_dot_pixel(image: &ah_background::TrayIconImage) -> [u8; 4] {
    let size = image.width;
    let scale = f64::from(size) / 22.0;
    let half_extent = f64::from(size) / 2.0 - scale;
    let y = (f64::from(size) / 2.0 - 0.82 * half_extent).round() as u32;
    let x = size / 2;
    let offset = ((y * size + x) * 4) as usize;
    image.rgba[offset..offset + 4].try_into().expect("pixel")
}

#[test]
fn test_tray_state_colours_and_periods_match_spec_table() {
    assert_eq!(ActivityState::ALL.len(), SPEC_TABLE.len());
    for (state, rgb, period_ms, depth) in SPEC_TABLE {
        let color = state.color();
        assert_eq!(
            (color.r, color.g, color.b, color.a),
            ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 0xff),
            "{state:?} colour"
        );
        assert_eq!(
            state.period(),
            period_ms.map(Duration::from_millis),
            "{state:?} period"
        );
        assert!(
            (state.pulse_depth() - depth).abs() < 1e-9,
            "{state:?} depth {} vs {depth}",
            state.pulse_depth()
        );
        // The pulse reaches exactly the table's depth at its trough and is
        // full brightness at its peak; static states never dim.
        assert!(
            (compute_alpha(state, 0.0) - 1.0).abs() < 1e-9,
            "{state:?} peak"
        );
        assert!(
            (compute_alpha(state, 0.5) - depth).abs() < 1e-9,
            "{state:?} trough"
        );
        // "slow (period >= 1.3s) and shallow (alpha never below 0.6)".
        if let Some(period) = state.period() {
            assert!(period >= Duration::from_millis(1300), "{state:?}");
            assert!(state.pulse_depth() >= 0.6, "{state:?}");
        }

        // The rendered body carries the table colour (no target: every dot
        // lit; phase 0: full brightness).
        for size in [22, 44] {
            let image = render_activity_icon(
                &TrayActivity::default(),
                state,
                RenderOptions {
                    size,
                    phase: 0.0,
                    monochrome: None,
                },
            );
            let [r, g, b, a] = top_dot_pixel(&image);
            assert_eq!(
                (r, g, b, a),
                ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 0xff),
                "{state:?} rendered at {size}px"
            );
        }
    }
    // Eight distinct body colours.
    let colours: HashSet<_> = SPEC_TABLE.iter().map(|row| row.1).collect();
    assert_eq!(colours.len(), 8);
}

#[test]
fn test_tray_audio_overlay_states_are_pairwise_distinct() {
    let states = [
        TrayAudioState::Idle,
        TrayAudioState::ListeningEnabled,
        TrayAudioState::Capturing,
        TrayAudioState::Processing,
        TrayAudioState::Transmitting,
        TrayAudioState::Sent,
        TrayAudioState::Cancelled,
        TrayAudioState::Failed,
    ];
    for (size, ink) in [
        (22, RgbaColor::IDLE_CALM_GRAY),
        (44, RgbaColor::IDLE_CALM_GRAY),
        (44, RgbaColor::BLACK),
        (44, RgbaColor::WHITE),
    ] {
        let images: Vec<_> =
            states.iter().map(|state| render_tray_icon(size, ink, *state)).collect();
        let base = &images[0];
        assert!(
            base.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0),
            "the idle constellation is not blank"
        );

        // Vacuity guard: every pair is compared, and every active state has
        // overlay pixels (pixels that differ from the bare constellation).
        let mut compared = 0;
        for i in 0..states.len() {
            if i > 0 {
                let overlay_pixels = images[i]
                    .rgba
                    .chunks_exact(4)
                    .zip(base.rgba.chunks_exact(4))
                    .filter(|(pixel, bare)| pixel != bare && pixel[3] > 0)
                    .count();
                assert!(
                    overlay_pixels > 0,
                    "{:?} at {size}px draws no overlay",
                    states[i]
                );
            }
            for j in (i + 1)..states.len() {
                compared += 1;
                assert_ne!(
                    images[i].rgba, images[j].rgba,
                    "{:?} and {:?} render the same at {size}px",
                    states[i], states[j]
                );
            }
        }
        assert_eq!(compared, 28, "all pairs of eight states were compared");
    }
}

/// The ink of the first visible pixel of the top constellation dot.
fn ink_of(image: &ah_background::TrayIconImage) -> (u8, u8, u8) {
    let [r, g, b, a] = top_dot_pixel(image);
    assert!(a > 0, "the top dot is drawn");
    (r, g, b)
}

#[test]
fn test_tray_macos_ink_follows_dark_appearance_and_repaints() {
    let now = 1_800_000_000_000;
    let feed = TrayUpdate::Activity(Some(TrayActivity {
        active_agents: 2,
        tokens_per_sec: 100.0,
        target_tokens_per_sec: 100.0,
        ..TrayActivity::default()
    }));
    let near_target = ActivityState::NearTarget.color();
    let near_target = (near_target.r, near_target.g, near_target.b);

    let mut light = TrayModel::new(false, TraySettings::default());
    light.apply(feed.clone(), now);
    let mut dark = TrayModel::new(true, TraySettings::default());
    dark.apply(feed, now);

    if cfg!(target_os = "macos") {
        // The menu bar is monochrome: black ink on a light bar, white on a
        // dark one.
        assert_eq!(ink_of(&light.render(now).image), (0, 0, 0));
        assert_eq!(ink_of(&dark.render(now).image), (0xff, 0xff, 0xff));
        // The system switching appearance repaints the next frame.
        light.apply(TrayUpdate::DarkAppearance(true), now);
        assert_eq!(ink_of(&light.render(now).image), (0xff, 0xff, 0xff));
        light.apply(TrayUpdate::DarkAppearance(false), now);
        assert_eq!(ink_of(&light.render(now).image), (0, 0, 0));
        // With no feed the icon is a template the menu bar tints itself.
        let mut asleep = TrayModel::new(true, TraySettings::default());
        assert!(asleep.render(now).template);
        asleep.apply(TrayUpdate::Audio(TrayAudioState::Capturing), now);
        assert!(!asleep.render(now).template, "an overlay needs its colours");
    } else {
        // Elsewhere the state colour is used, whatever the appearance.
        assert_eq!(ink_of(&light.render(now).image), near_target);
        assert_eq!(ink_of(&dark.render(now).image), near_target);
        light.apply(TrayUpdate::DarkAppearance(true), now);
        assert_eq!(ink_of(&light.render(now).image), near_target);
        assert!(!dark.render(now).template);
    }
}
