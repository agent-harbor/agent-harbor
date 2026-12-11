// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The installation credential (`specs/Breakage-Ingestion-API.md`
//! § Installation credential, § Authentication: installation credentials),
//! milestone BI5.
//!
//! The token is parsed with the service's grammar, `ahbr1.<32 hex>.<43
//! base64url>`, whose secret is the canonical unpadded encoding of 256 bits
//! (RFC 4648 §5); the rule for its last character is checked over the whole
//! alphabet. The installation file is read through the real
//! `InstallationStore` in a temporary directory: no file is no installation,
//! and a file larger than the 64 KiB read cap is malformed. The default state
//! directory is resolved from this process's environment.
//!
//! # Mocks
//!
//! None: no network and no fixture server, and the store works on real files
//! in a temporary directory. Tokens are synthetic, assembled at run time from
//! a seeded generator and the alphabet, never a literal. One test sets
//! `XDG_STATE_HOME`, `HOME` and `USERPROFILE` in this process and restores
//! them afterwards. No other test of this binary reads them, so no test races
//! on them when the libtest harness runs this binary's tests as threads of one
//! process (nextest runs each test in a process of its own).

mod client_common;
mod common;

use std::ffi::OsString;

use ah_breakage_report::client::{
    ConsentReceipt, InstallationRecord, InstallationStore, InstallationToken, StateError,
    default_state_dir,
};
use client_common::{fake_token, hour};
use common::{BASE16, BASE64URL, SplitMix64, TestLog};

/// The installation file's read cap, 64 KiB.
const READ_CAP_BYTES: usize = 64 * 1024;

/// An installation record with a synthetic token and a current consent
/// receipt.
fn record() -> InstallationRecord {
    InstallationRecord {
        token: InstallationToken::parse(&fake_token(11)).expect("a valid token"),
        consent: ConsentReceipt::now(hour("2026-10-23T14:00:00Z")).expect("in range"),
        stopped: None,
    }
}

/// What `load` returned, for the log, without the record's contents.
fn outcome(loaded: &Result<Option<InstallationRecord>, StateError>) -> String {
    match loaded {
        Ok(Some(_)) => "an installation".to_string(),
        Ok(None) => "no installation".to_string(),
        Err(error) => format!("error: {error}"),
    }
}

/// The secret is 43 base64url characters without padding, the canonical
/// encoding of 32 bytes (spec § Authentication: installation credentials;
/// `InstallationToken::parse`: "43 base64url characters whose last one
/// carries no stray bits (RFC 4648 §5, canonical unpadded encoding of 32
/// bytes)"), so the client never stores or sends a token the service would
/// refuse as malformed. Every character of the alphabet (RFC 4648 Table 2:
/// letters of both cases, digits, `-` and `_`) may appear, and the last one,
/// whose low two bits are padding, parses exactly when its value is a
/// multiple of 4.
#[test]
fn test_bi5_token_secret_is_canonical_base64url() {
    let mut log = TestLog::create("test_bi5_token_secret_is_canonical_base64url");
    let id = SplitMix64::new(0x0B15).token(BASE16, 32);
    let token = |secret: &str| [["ahbr", "1"].concat(), id.clone(), secret.to_string()].join(".");
    // The 42 characters before the last are the alphabet's last 42, so the
    // secret holds every class: letters of both cases, digits, `-` and `_`.
    let body: String = BASE64URL[BASE64URL.len() - 42..].iter().copied().map(char::from).collect();

    let mut accepted = String::new();
    for (value, last) in BASE64URL.iter().copied().map(char::from).enumerate() {
        let parsed = InstallationToken::parse(&token(&format!("{body}{last}"))).is_ok();
        log.line(format!(
            "last character {last} (value {value}): parsed {parsed}"
        ));
        assert_eq!(
            parsed,
            value % 4 == 0,
            "last character {last} (value {value}); see {}",
            log.location()
        );
        if parsed {
            accepted.push(last);
        }
    }
    // Every fourth character of RFC 4648 Table 2, from `A` (value 0).
    assert_eq!(accepted, "AEIMQUYcgkosw048", "see {}", log.location());

    // base64url only, unpadded, exactly 43 characters.
    let standard = body.replace('-', "+").replace('_', "/");
    for (case, secret) in [
        (
            "the standard alphabet's + and / (RFC 4648 §4)",
            format!("{standard}A"),
        ),
        ("the padded encoding", format!("{body}A=")),
        ("44 characters", format!("{body}AA")),
        ("42 characters", body),
    ] {
        let parsed = InstallationToken::parse(&token(&secret)).is_ok();
        log.line(format!("{case}: parsed {parsed}"));
        assert!(!parsed, "{case} is refused; see {}", log.location());
    }
}

/// No installation file is no installation, not an error (spec
/// § Installation credential; `InstallationStore::load`: "The installation
/// file, or `None` when there is none"): before the first `enable`, when the
/// state directory (created on the first write) does not exist and reading
/// does not create it, in an empty state directory, and after the file was
/// deleted. `delete` says whether there was a file.
#[test]
fn test_bi5_missing_installation_file_is_no_installation() {
    let mut log = TestLog::create("test_bi5_missing_installation_file_is_no_installation");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = InstallationStore::new(dir.path().join("breakage-reports"));

    let loaded = store.load();
    log.line(format!("no state directory: {}", outcome(&loaded)));
    assert!(
        matches!(loaded, Ok(None)),
        "no state directory; see {}",
        log.location()
    );
    assert!(
        !store.dir().exists(),
        "reading creates nothing; see {}",
        log.location()
    );

    std::fs::create_dir_all(store.dir()).expect("create the state directory");
    let loaded = store.load();
    log.line(format!("empty state directory: {}", outcome(&loaded)));
    assert!(
        matches!(loaded, Ok(None)),
        "empty state directory; see {}",
        log.location()
    );

    let record = record();
    store.save(&record).expect("save");
    assert_eq!(
        store.load().expect("load").as_ref(),
        Some(&record),
        "see {}",
        log.location()
    );
    assert!(
        store.delete().expect("delete"),
        "there was a file to delete"
    );
    let loaded = store.load();
    log.line(format!("after the deletion: {}", outcome(&loaded)));
    assert!(
        matches!(loaded, Ok(None)),
        "after the deletion; see {}",
        log.location()
    );
    assert!(
        !store.delete().expect("delete again"),
        "nothing is left to delete; see {}",
        log.location()
    );
}

/// The installation file is read up to 64 KiB, and a larger one is malformed
/// even when its contents parse (spec § Implementation, BI5: "64 KiB read
/// cap"; `StateError::Malformed`: "does not parse (or is larger than
/// 64 KiB)"). A real file is about 200 bytes. The saved record is padded with
/// trailing blank lines, which JSON allows, to exactly 64 KiB, which loads,
/// and to one byte more, which is refused.
#[test]
fn test_bi5_installation_file_over_64_kib_is_malformed() {
    let mut log = TestLog::create("test_bi5_installation_file_over_64_kib_is_malformed");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = InstallationStore::new(dir.path().join("breakage-reports"));
    let record = record();
    store.save(&record).expect("save");
    let saved = std::fs::read(store.installation_path()).expect("read the saved file");
    log.line(format!("saved {} bytes", saved.len()));
    assert!(saved.len() < READ_CAP_BYTES, "see {}", log.location());

    for (len, loads) in [(READ_CAP_BYTES, true), (READ_CAP_BYTES + 1, false)] {
        let mut padded = saved.clone();
        padded.resize(len, b'\n');
        std::fs::write(store.installation_path(), &padded).expect("pad the file");
        let loaded = store.load();
        log.line(format!("{len} bytes: {}", outcome(&loaded)));
        if loads {
            assert_eq!(
                loaded.expect("a file of 64 KiB loads").as_ref(),
                Some(&record),
                "{len} bytes; see {}",
                log.location()
            );
        } else {
            assert!(
                matches!(loaded, Err(StateError::Malformed)),
                "{len} bytes; see {}",
                log.location()
            );
        }
    }
}

/// The variables of this process named on creation, restored when dropped.
struct SavedEnv(Vec<(&'static str, Option<OsString>)>);

impl SavedEnv {
    fn save(names: &[&'static str]) -> Self {
        Self(names.iter().map(|&name| (name, std::env::var_os(name))).collect())
    }
}

impl Drop for SavedEnv {
    fn drop(&mut self) {
        for (name, value) in &self.0 {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// The state directory defaults to `$XDG_STATE_HOME/agent-harbor/breakage-reports`,
/// else `~/.local/state/agent-harbor/breakage-reports` (spec § Installation
/// credential and § Local log: `$STATE/agent-harbor/breakage-reports/`;
/// `default_state_dir`, as the other AH state directories), an empty variable
/// counting as unset; without either variable there is none, which
/// `ah breakage-reports` reports instead of writing elsewhere.
///
/// The only test of this binary that reads or writes these variables (see the
/// module documentation).
#[test]
fn test_bi5_default_state_dir_follows_xdg_state_home() {
    const XDG_STATE_HOME: &str = "XDG_STATE_HOME";
    const HOME: &str = "HOME";
    const USERPROFILE: &str = "USERPROFILE";
    let mut log = TestLog::create("test_bi5_default_state_dir_follows_xdg_state_home");
    let _restore = SavedEnv::save(&[XDG_STATE_HOME, HOME, USERPROFILE]);
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("state");
    let home = dir.path().join("home");
    let under_home =
        home.join(".local").join("state").join("agent-harbor").join("breakage-reports");
    let mut check = |case: &str, expected: Option<std::path::PathBuf>| {
        let resolved = default_state_dir();
        log.line(format!("{case}: {resolved:?}"));
        assert_eq!(resolved, expected, "{case}; see {}", log.location());
    };

    std::env::set_var(XDG_STATE_HOME, &state);
    std::env::set_var(HOME, &home);
    std::env::remove_var(USERPROFILE);
    check(
        "XDG_STATE_HOME set",
        Some(state.join("agent-harbor").join("breakage-reports")),
    );

    std::env::set_var(XDG_STATE_HOME, "");
    check("XDG_STATE_HOME empty", Some(under_home.clone()));

    std::env::remove_var(XDG_STATE_HOME);
    check("XDG_STATE_HOME unset", Some(under_home));

    std::env::remove_var(HOME);
    check("neither variable", None);
}
