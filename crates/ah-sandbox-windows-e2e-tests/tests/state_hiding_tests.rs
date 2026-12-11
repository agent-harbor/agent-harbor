// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Windows sandbox hides Agent Harbor's sensitive state from its
//! workload (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1,
//! audit #699), checked against the real Windows sandbox: the plan
//! `ah agent start` computes (`state_hiding::host_plan`), put in place by
//! `state_hiding::prepare`, and a workload started by the real launcher
//! (`run_in_job_object_with_dlls_hiding_state`) that tries to reach each path.
//!
//! Every test runs in a scratch profile: `USERPROFILE`, `HOME`,
//! `LOCALAPPDATA`, `APPDATA` and the XDG and `AH_*` overrides point inside a
//! temporary directory, and `Fixture::prepare` refuses a plan with any path
//! outside it, so no test changes the permissions of the runner's own
//! profile. Tests share the process environment, so they run `#[serial]`.
//!
//! Red at base: at the base of #699 the launcher started the workload with
//! the launcher's own token. The mutation `M0` below reproduces that (create
//! the workload without the restricted token), and every `*_is_hidden` test
//! then fails with the workload reading the path. The mechanism mutations:
//!
//! - `M0` (base behaviour): `run_in_job_object_with_dlls_and_device_map`
//!   ignores `hiding` and calls `CreateProcessW`/`DetourCreateProcessWithDllsW`
//!   without the token. Every `*_is_hidden` test fails (`ALLOWED`).
//! - `M1` (no sandbox SID): `restricted_token` leaves `hidden_sid()` out of
//!   the restricting SIDs. `prepare`'s own check refuses (`Unenforced`), and
//!   with that check removed too the `*_is_hidden` tests fail.
//! - `M2` (no deny): `prepare` skips the hidden-path loop. Same as `M1`.
//! - `M3` (no owner-rights entry): the `OWNER RIGHTS` ACE is dropped.
//!   `prepare` refuses with "still has change permissions", and with the
//!   check removed `the_workload_cannot_rewrite_a_hidden_paths_permissions`
//!   fails.
//! - `M4` (no carve-out allow): the carve-out loop is skipped. `prepare`
//!   refuses with "lacks read/list", and with the check removed
//!   `a_session_reaches_only_its_own_secret_directory` fails.

#[cfg(target_os = "windows")]
mod windows_tests {
    use std::path::{Path, PathBuf};

    use ah_sandbox_windows::state_hiding::{self, PreparedHiding};
    use ah_sandbox_windows_e2e_tests::find_helper_path;
    use serial_test::serial;

    const ALLOWED: i32 = 0;
    const DENIED: i32 = 3;

    /// The variables the hide set is resolved from, set or cleared for each
    /// test.
    const ENV_KEYS: &[&str] = &[
        "USERPROFILE",
        "HOME",
        "LOCALAPPDATA",
        "APPDATA",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "AH_HOME",
        "AH_USER_CONFIG_LOCATION",
        "AH_DAEMON_DB_PATH",
        "AH_CHAT_HISTORY_KEY_FILE",
        "AH_RECORDINGS_DIR",
    ];

    /// A scratch Windows profile holding Agent Harbor state, with the
    /// process environment pointed at it until dropped.
    struct Fixture {
        dir: tempfile::TempDir,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("scratch profile");
            let saved = ENV_KEYS.iter().map(|k| (*k, std::env::var_os(k))).collect();
            let profile = dir.path().join("profile");
            // The tests of this file run serially (`#[serial]`), so nothing
            // else in the process reads these variables meanwhile.
            for key in ENV_KEYS {
                std::env::remove_var(key);
            }
            std::env::set_var("USERPROFILE", &profile);
            std::env::set_var("HOME", &profile);
            std::env::set_var("LOCALAPPDATA", profile.join(r"AppData\Local"));
            std::env::set_var("APPDATA", profile.join(r"AppData\Roaming"));
            let fixture = Self { dir, saved };
            std::fs::create_dir_all(fixture.work()).expect("work dir");
            fixture
        }

        fn profile(&self) -> PathBuf {
            self.dir.path().join("profile")
        }

        fn local_root(&self) -> PathBuf {
            self.profile().join(r"AppData\Local\agent-harbor")
        }

        fn roaming_root(&self) -> PathBuf {
            self.profile().join(r"AppData\Roaming\agent-harbor")
        }

        fn work(&self) -> PathBuf {
            self.profile().join("work")
        }

        /// Write `content` at `path`, creating its directories.
        fn put(&self, path: &Path, content: &str) -> PathBuf {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, content).expect("write fixture file");
            path.to_path_buf()
        }

        /// The plan `ah agent start` computes for a launch handing its
        /// workload `grants`, put in place. Refuses a plan reaching outside
        /// the scratch profile.
        fn prepare(&self, grants: &[PathBuf]) -> PreparedHiding {
            let plan = state_hiding::host_plan(grants, Some(&self.work()));
            let scratch = self.dir.path();
            for path in plan
                .hidden
                .iter()
                .chain(&plan.read_only)
                .chain(&plan.read_write)
                .chain(plan.passages.iter().map(|(dir, _)| dir))
            {
                assert!(
                    path.starts_with(scratch),
                    "the plan names {} outside the scratch profile; refusing to change its \
                     permissions: {plan:?}",
                    path.display()
                );
            }
            state_hiding::prepare(&plan).expect("prepare the state hiding")
        }

        /// Run `sandbox_test_helper probe <op> <path>` as a sandboxed
        /// workload under `hiding`, and return its exit code.
        fn probe(&self, hiding: &PreparedHiding, op: &str, path: &Path) -> i32 {
            let helper = find_helper_path();
            let command = vec![
                helper.to_string_lossy().into_owned(),
                "probe".to_string(),
                op.to_string(),
                path.to_string_lossy().into_owned(),
            ];
            let env: Vec<(String, String)> = std::env::vars().collect();
            let code = ah_sandbox_windows::run_in_job_object_with_dlls_hiding_state(
                &command,
                &self.work(),
                &env,
                &[],
                hiding,
            )
            .expect("run the sandboxed probe");
            assert!(
                code == ALLOWED || code == DENIED,
                "probe {op} {} failed with neither access nor a denial (exit {code})",
                path.display()
            );
            code
        }

        /// The workload cannot read `path`, while the launcher still can.
        fn assert_hidden(&self, hiding: &PreparedHiding, path: &Path) {
            assert_eq!(
                self.probe(hiding, "read", path),
                DENIED,
                "the sandboxed workload read {}",
                path.display()
            );
            assert_eq!(
                self.probe(hiding, "write", path),
                DENIED,
                "the sandboxed workload wrote {}",
                path.display()
            );
            std::fs::read(path).expect("the unsandboxed launcher must still read it");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// A voice capture, which Agent Harbor keeps in
    /// `%LOCALAPPDATA%\agent-harbor\voice-captures\` under a name no entry
    /// list holds.
    #[test]
    #[serial]
    fn a_voice_capture_is_hidden() {
        let f = Fixture::new();
        let wav = f.put(&f.local_root().join(r"voice-captures\mic-1-2.wav"), "RIFF");
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &wav);
    }

    /// The daemon database.
    #[test]
    #[serial]
    fn the_daemon_database_is_hidden() {
        let f = Fixture::new();
        let db = f.put(&f.roaming_root().join("daemon.sqlite"), "SQLite format 3");
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &db);
    }

    /// A backup of the daemon database beside it (a pre-migration copy),
    /// under a name the entry list does not hold.
    #[test]
    #[serial]
    fn a_daemon_database_backup_is_hidden() {
        let f = Fixture::new();
        let backup = f.put(
            &f.roaming_root().join("daemon.sqlite.pre-migration-1700000000"),
            "SQLite format 3",
        );
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &backup);
    }

    /// A remote-server (hub) API key `ah server add` stores beside the
    /// configuration.
    #[test]
    #[serial]
    fn a_hub_key_is_hidden() {
        let f = Fixture::new();
        let key = f.put(&f.roaming_root().join(r"keys\hub.apikey"), "ahk_secret");
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &key);
    }

    /// The LLM proxy's device token, kept under the XDG state directory of
    /// the home on every OS.
    #[test]
    #[serial]
    fn a_device_token_is_hidden() {
        let f = Fixture::new();
        let token = f.put(
            &f.profile().join(r".local\state\agent-harbor\llm-proxy\srv\device-token.json"),
            "{\"token\":\"t\"}",
        );
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &token);
    }

    /// An account's key file in the credential registry.
    #[test]
    #[serial]
    fn a_credential_registry_key_is_hidden() {
        let f = Fixture::new();
        let key = f.put(
            &f.roaming_root().join(r"credentials\keys\acct\claude.json"),
            "{}",
        );
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &key);
    }

    /// The credential vault in the XDG configuration directory, outside every
    /// state root: hidden through the shared entry list.
    #[test]
    #[serial]
    fn the_vault_outside_the_state_roots_is_hidden() {
        let f = Fixture::new();
        let vault = f.put(
            &f.profile().join(r".config\agent-harbor\credentials\vault\vault.bin"),
            "sealed",
        );
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &vault);
    }

    /// A session reaches its own secret directory (`session-secrets\<id>`,
    /// granted by its launch) and no other session's.
    #[test]
    #[serial]
    fn a_session_reaches_only_its_own_secret_directory() {
        let f = Fixture::new();
        let secrets = f.roaming_root().join("session-secrets");
        let own = f.put(&secrets.join(r"s1\mcp.json"), "{\"own\":1}");
        let other = f.put(&secrets.join(r"s2\mcp.json"), "{\"other\":1}");
        let hiding = f.prepare(&[f.work(), secrets.join("s1")]);
        assert_eq!(
            f.probe(&hiding, "read", &own),
            ALLOWED,
            "own secrets unreadable"
        );
        assert_eq!(
            f.probe(&hiding, "write", &secrets.join(r"s1\new.json")),
            ALLOWED,
            "own secret directory not writable"
        );
        f.assert_hidden(&hiding, &other);
        assert_eq!(
            f.probe(&hiding, "list", &secrets),
            DENIED,
            "session-secrets listable"
        );

        // Another launch, handed s2, reaches s2 and not s1.
        let hiding_s2 = f.prepare(&[f.work(), secrets.join("s2")]);
        assert_eq!(f.probe(&hiding_s2, "read", &other), ALLOWED);
        assert_eq!(f.probe(&hiding_s2, "read", &own), DENIED);
    }

    /// A file Agent Harbor creates in a hidden root after the hiding is in
    /// place (while the session runs) is hidden too: it inherits the deny.
    #[test]
    #[serial]
    fn a_file_created_in_a_hidden_root_later_is_hidden() {
        let f = Fixture::new();
        let hiding = f.prepare(&[f.work()]);
        let later = f.put(
            &f.roaming_root().join(r"some-future-store\secret.bin"),
            "late",
        );
        f.assert_hidden(&hiding, &later);
        assert_eq!(f.probe(&hiding, "set-dacl", &later), DENIED);
    }

    /// The workload runs as the files' owner, whose implicit right to rewrite
    /// permissions would undo the hiding; it is refused.
    #[test]
    #[serial]
    fn the_workload_cannot_rewrite_a_hidden_paths_permissions() {
        let f = Fixture::new();
        let db = f.put(&f.roaming_root().join("daemon.sqlite"), "SQLite format 3");
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(f.probe(&hiding, "set-dacl", &db), DENIED);
        assert_eq!(f.probe(&hiding, "set-dacl", &f.roaming_root()), DENIED);
    }

    /// The hiding binds every process the workload starts: a child reads no
    /// more than its parent.
    #[test]
    #[serial]
    fn a_child_of_the_workload_is_hidden_from_too() {
        let f = Fixture::new();
        let db = f.put(&f.roaming_root().join("daemon.sqlite"), "SQLite format 3");
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(f.probe(&hiding, "child-read", &db), DENIED);
    }

    /// The user configuration file in a hidden root stays readable, and
    /// read-only.
    #[test]
    #[serial]
    fn the_configuration_file_stays_readable_and_read_only() {
        let f = Fixture::new();
        let config = f.put(&f.roaming_root().join("config.toml"), "[ui]\n");
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(f.probe(&hiding, "read", &config), ALLOWED);
        assert_eq!(f.probe(&hiding, "write", &config), DENIED);
    }

    /// Negative control: what the plan does not hide is untouched. The
    /// workload reads and writes its working directory and reads another
    /// program's files beside Agent Harbor's root, and a second `prepare`
    /// of the same plan changes no path (the entries are idempotent).
    #[test]
    #[serial]
    fn what_is_not_hidden_stays_reachable() {
        let f = Fixture::new();
        let mine = f.put(&f.work().join("readme.txt"), "hello");
        let neighbour = f.put(&f.profile().join(r"AppData\Roaming\other-app\x.txt"), "x");
        let _db = f.put(&f.roaming_root().join("daemon.sqlite"), "SQLite format 3");
        let first = f.prepare(&[f.work()]);
        assert!(
            first.changed_paths > 0,
            "the first launch put no entry in place"
        );
        // Every entry is recognised as already there: a later launch changes
        // nothing (and so carries nothing through a large tree again).
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(
            hiding.changed_paths, 0,
            "a second launch with the same plan changed paths"
        );
        assert_eq!(f.probe(&hiding, "read", &mine), ALLOWED);
        assert_eq!(f.probe(&hiding, "write", &mine), ALLOWED);
        assert_eq!(f.probe(&hiding, "read", &neighbour), ALLOWED);
        assert_eq!(f.probe(&hiding, "list", &f.work()), ALLOWED);
    }
}
