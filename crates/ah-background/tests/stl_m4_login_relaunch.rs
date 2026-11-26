// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M4 (operator, 2026-11-18, Q20): the Background Process is relaunched
//! after a crash on every platform, throttled like the daemon's login unit.
//!
//! Mocks: none. The renderers are pure functions of a spec, and both specs
//! are the products' own (`background_spec`, `appimage_background_spec`, and
//! the daemon's recipe, rebuilt here from `AutostartSpec` exactly as
//! `daemon_autostart_spec` sets it). What the supervisors then do with the
//! rendered text (launchd's and systemd's own throttling) is theirs; the
//! expected values come from the spec table in
//! specs/Auto-Daemonization.md ("ThrottleInterval 300 s", "Restart=on-failure",
//! "StartLimitIntervalSec=300", "StartLimitBurst=5"), not from the renderer.
//!
//! Windows: the `Run` key starts a program once at logon and has no restart
//! mechanism; the daemon's registration is the same key and has none either,
//! so there is nothing to mirror. That is an open point of the milestone, not
//! a passing assertion here.

use ah_background::{
    BACKGROUND_APP, background_spec, render_linux_systemd_unit, render_macos_launchd_plist,
};
use ah_core::resident::autostart::{AutostartSpec, DAEMON_APP};

/// The plist text from `<key>KeepAlive</key>` to the end of the throttle.
fn keep_alive_block(plist: &str) -> String {
    let start = plist.find("<key>KeepAlive</key>").expect("a KeepAlive key");
    let rest = &plist[start..];
    let end = rest.find("</dict>\n</plist>").expect("the end of the plist");
    rest[..end].to_owned()
}

#[test]
fn test_macos_login_item_relaunches_after_crash_with_throttle() {
    let plist =
        render_macos_launchd_plist(&background_spec("/Applications/Agent Harbor/ah-background"))
            .expect("render the Background Process LaunchAgent");

    let block = keep_alive_block(&plist);
    assert!(
        block.contains("<key>SuccessfulExit</key>\n\t\t<false/>"),
        "relaunch after an unsuccessful exit only (a tray Quit exits 0 and stays quit):\n{plist}"
    );
    assert!(
        block.contains("<key>ThrottleInterval</key>\n\t<integer>300</integer>"),
        "relaunch no more often than every 300 s:\n{plist}"
    );

    // "Like the daemon's": the same keep-alive and throttle text.
    let daemon = render_macos_launchd_plist(
        &AutostartSpec::new(DAEMON_APP, "/usr/local/bin/ah").with_keep_alive_after_failure(true),
    )
    .expect("render the daemon LaunchAgent");
    assert_eq!(keep_alive_block(&plist), keep_alive_block(&daemon));
}

#[test]
fn test_linux_login_unit_relaunches_after_crash_with_throttle() {
    for (name, spec) in [
        ("binary", background_spec("/opt/agent-harbor/ah-background")),
        (
            "appimage",
            ah_background::autostart::appimage_background_spec(
                "/home/u/Agent Harbor.AppImage",
                None,
            ),
        ),
    ] {
        let unit = render_linux_systemd_unit(&spec).expect("render the unit");
        for line in [
            "Restart=on-failure",
            "RestartSec=5s",
            "StartLimitIntervalSec=300",
            "StartLimitBurst=5",
        ] {
            assert!(
                unit.lines().any(|have| have == line),
                "{name}: missing {line}:\n{unit}"
            );
        }
    }
    assert_eq!(BACKGROUND_APP.app_id, "com.agent-harbor.background");
}

#[test]
fn the_default_registration_is_the_same_one_the_installer_writes() {
    // `ah-background install` with no path registers the running executable;
    // it must carry the session binding and the relaunch like an explicit path.
    let spec = ah_background::autostart::background_spec_for_current_exe().expect("current exe");
    assert!(spec.graphical_session);
    assert!(spec.keep_alive_after_failure);
}
