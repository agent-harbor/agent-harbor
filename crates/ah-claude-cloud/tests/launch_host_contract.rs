// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLD-M3 launcher's host-side contract: the load average the host gate
//! reads, the account files the launcher rewrites only when it could read
//! them, and the ANSI stripping the three lines are read through
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "`ah cloud launch`
//! (CLD-AREQ7)", steps 3 to 5; § "The environment of a launch"; § "A fresh
//! config dir and first-run screens").
//!
//! # Mocks
//!
//! * **The kernel's load average** is not mocked: the test reads
//!   `/proc/loadavg` (Linux), the file glibc's `getloadavg` itself reads, and
//!   compares it with what the launcher reports.
//! * **The account's config dir** is a real directory in a temp dir; its
//!   `.claude.json` and `settings.json` are real files the test writes, one
//!   with bytes that are not UTF-8 text.
//! * **`claude --cloud`'s output** is a hand-made string in the shape of the
//!   verified surface's three lines, with the escape sequences a terminal
//!   program prints around them; no `claude` runs (the pty route is
//!   `tests/launcher_and_preflight.rs`'s).

use std::path::Path;

use ah_claude_cloud::launcher::{
    LaunchedSession, parse_launch_output, seed_default_environment, seed_onboarding, seed_trust,
    strip_ansi,
};

/// The host gate refuses a launch as `host_overloaded` when the one-minute
/// load average exceeds `cloud.launch.max-load` (spec § `ah cloud launch`,
/// step 3), so the figure the launcher reads must be the kernel's, never a
/// constant or nothing. On Linux the kernel prints it as the first field of
/// `/proc/loadavg` (two decimals) and recomputes it every five seconds, so a
/// reading taken between two equal reads of the file is of that figure.
#[cfg(target_os = "linux")]
#[test]
fn the_load_average_is_the_kernels_one_minute_figure() {
    let one_minute_field = || {
        let text = std::fs::read_to_string("/proc/loadavg").expect("read /proc/loadavg");
        text.split_whitespace()
            .next()
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("/proc/loadavg has no one-minute field: {text:?}"))
    };
    for _ in 0..100 {
        let before = one_minute_field();
        let read = ah_claude_cloud::launcher::load_average()
            .expect("Linux reports a one-minute load average");
        if one_minute_field() == before {
            let figure: f64 = before.parse().expect("the field is a decimal figure");
            // glibc parses the same text; a sysinfo-based libc reports the
            // unrounded figure, at most half a hundredth away.
            assert!(
                (read - figure).abs() < 0.006,
                "load_average() answered {read}; /proc/loadavg says {figure}"
            );
            return;
        }
    }
    panic!("/proc/loadavg changed between every pair of reads");
}

/// The launcher rewrites the account's `.claude.json` (the trust entry, the
/// onboarding marks) and `settings.json` (the default environment) only when
/// it read them as JSON objects, keeping every other key (spec § `ah cloud
/// launch`, step 4; § "The environment of a launch"; § "A fresh config dir
/// and first-run screens"). A file it cannot read, here bytes that are not
/// UTF-8 text, is not a JSON object: it is left byte for byte as it was and
/// the step fails as `launch_failed`. Only a missing file starts from an
/// empty object.
#[test]
fn an_account_file_that_cannot_be_read_is_reported_and_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("acct");
    std::fs::create_dir_all(&config).unwrap();
    let unreadable: &[u8] = b"{\"oauthAccount\": {\"emailAddress\": \"\xff\xfe@example.com\"}}";
    let clone = Path::new("/clones/github.com/o/r");

    let account_file = config.join(".claude.json");
    std::fs::write(&account_file, unreadable).unwrap();
    let error = seed_trust(&config, clone).expect_err("the trust entry is not written");
    assert_eq!(error.code(), "launch_failed", "{error}");
    let error = seed_onboarding(&config).expect_err("the onboarding marks are not written");
    assert_eq!(error.code(), "launch_failed", "{error}");
    assert_eq!(std::fs::read(&account_file).unwrap(), unreadable);

    let settings = config.join("settings.json");
    std::fs::write(&settings, unreadable).unwrap();
    let error = seed_default_environment(&config, "env_01AhCloud")
        .expect_err("the default environment is not written");
    assert_eq!(error.code(), "launch_failed", "{error}");
    assert_eq!(std::fs::read(&settings).unwrap(), unreadable);

    // A config dir without the file: the trust entry is written.
    let fresh = tmp.path().join("fresh");
    seed_trust(&fresh, clone).expect("a missing .claude.json starts as an empty object");
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fresh.join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(
        written["projects"]["/clones/github.com/o/r"]["hasTrustDialogAccepted"],
        true
    );
}

/// The three lines are read with ANSI sequences removed (spec § `ah cloud
/// launch`, step 5). An OSC sequence (a window title, an OSC 8 hyperlink)
/// runs to BEL or to the string terminator ESC `\`; a backslash inside it,
/// as in a title naming a Windows path, does not end it, so nothing of the
/// sequence is left in front of the line that follows it.
#[test]
fn an_osc_sequence_ends_only_at_bel_or_the_string_terminator() {
    assert_eq!(strip_ansi("\u{1b}]0;C:\\Users\\me\u{1b}\\after"), "after");
    assert_eq!(
        strip_ansi("a\u{1b}]8;;https://example.com/a\\b\u{7}link\u{1b}]8;;\u{7}z"),
        "alinkz"
    );
    // The title sequence ends with the string terminator, right before the
    // first line on the same terminal line.
    let output = concat!(
        "\u{1b}]0;claude \\ C:\\work\u{1b}\\",
        "Created cloud session: Fix the flaky test\r\n",
        "View: https://claude.ai/code/session_01OscTitle?from=cli&m=0\r\n",
        "Resume with: claude --teleport session_01OscTitle\r\n",
    );
    assert_eq!(
        parse_launch_output(output),
        Some(LaunchedSession {
            title: "Fix the flaky test".into(),
            url: "https://claude.ai/code/session_01OscTitle?from=cli&m=0".into(),
            session_id: "session_01OscTitle".into(),
        })
    );
}
