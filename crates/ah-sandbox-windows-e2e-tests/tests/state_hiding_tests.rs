// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Windows sandbox hides Agent Harbor's sensitive state from its
//! workload (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1,
//! audit SEC-699), checked against the real Windows sandbox: the plan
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
//! Red at base: at the base of SEC-699 the launcher started the workload with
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
    use ah_sandbox_windows_e2e_tests::{find_helper_path, find_shim_dll_path};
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
                .chain(&plan.dirs_to_create)
                .chain(&plan.guarded_ancestors)
                .chain(&plan.override_dirs)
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
            self.probe_with(hiding, op, &path.to_string_lossy(), &[])
        }

        /// [`Self::probe`] with a plain argument and the DLLs to inject (the
        /// interpose shim, as `ah agent start` injects it).
        fn probe_with(&self, hiding: &PreparedHiding, op: &str, arg: &str, dlls: &[&Path]) -> i32 {
            let path = Path::new(arg);
            let helper = find_helper_path();
            let command = vec![
                helper.to_string_lossy().into_owned(),
                "probe".to_string(),
                op.to_string(),
                path.to_string_lossy().into_owned(),
            ];
            let mut env: Vec<(String, String)> = std::env::vars().collect();
            if !dlls.is_empty() {
                // The shim's settings as `ah agent start` hands them: no
                // filesystem redirection, the network allowed.
                env.retain(|(k, _)| !k.to_ascii_uppercase().starts_with("AH_SANDBOX_"));
                env.push(("AH_SANDBOX_OVERLAY_DRIVE".to_string(), String::new()));
                env.push(("AH_SANDBOX_NET_POLICY".to_string(), "allow_all".to_string()));
            }
            let code = ah_sandbox_windows::run_in_job_object_with_dlls_hiding_state(
                &command,
                &self.work(),
                &env,
                dlls,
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

    /// The interpose shim DLL `cargo build -p ah-sandbox-interpose-shim` left
    /// in this workspace's target directory: the uplifted
    /// `target\<profile>\ah_sandbox_interpose_shim.dll`, else the shared
    /// locator (which reads `deps\`). Panics with what the directory holds
    /// when neither has it, rather than skipping.
    fn shim_dll() -> PathBuf {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        let dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\target"))
            .join(&profile);
        let uplifted = dir.join("ah_sandbox_interpose_shim.dll");
        if uplifted.is_file() {
            return uplifted;
        }
        let listing: Vec<String> = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.contains("interpose"))
                    .collect()
            })
            .unwrap_or_default();
        eprintln!(
            "shim not uplifted in {}; interpose files there: {listing:?}",
            dir.display()
        );
        find_shim_dll_path()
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

    /// An owner-only decision key store (`ah_key_custody::owner_only`,
    /// SEC-761) two levels below a hidden root. Its protected DACL inherits
    /// nothing, and the launch re-hides only a hidden root's direct
    /// children, so the key file must carry the sandbox deny itself: the
    /// workload can neither read nor write it, nor rewrite its or its
    /// directory's permissions, while the store still opens it. Mutation:
    /// with the store's own deny entry dropped, the read is `ALLOWED`.
    #[test]
    #[serial]
    fn an_owner_only_key_file_deep_in_a_hidden_root_is_hidden() {
        use std::io::Write as _;
        let f = Fixture::new();
        let keys = f.roaming_root().join(r"key-custody\decision-keys");
        std::fs::create_dir_all(keys.parent().expect("parent")).expect("mkdir");
        ah_key_custody::owner_only::create_dir(&keys).expect("the key directory");
        let key = keys.join("front-end.key");
        ah_key_custody::owner_only::create_new(&key)
            .expect("the key file")
            .write_all(b"ah-decision-key-v1")
            .expect("write");

        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &key);
        assert_eq!(f.probe(&hiding, "set-dacl", &key), DENIED);
        assert_eq!(f.probe(&hiding, "set-dacl", &keys), DENIED);
        assert_eq!(f.probe(&hiding, "list", &keys), DENIED);

        // A key created while the session runs is hidden too.
        let later = keys.join("later.key");
        ah_key_custody::owner_only::create_new(&later)
            .expect("a later key file")
            .write_all(b"ah-decision-key-v1")
            .expect("write");
        f.assert_hidden(&hiding, &later);

        // The hiding left the store's own check satisfied.
        ah_key_custody::owner_only::open(&key).expect("the store still opens its key");
        ah_key_custody::owner_only::check_dir(&keys).expect("and its directory");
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
        // The guarded directories above Agent Harbor's roots still take new
        // files: the profile and `Roaming` are guarded only against moving
        // or deleting what is in them.
        assert_eq!(
            f.probe(&hiding, "write", &f.profile().join("new-note.txt")),
            ALLOWED
        );
        assert_eq!(
            f.probe(
                &hiding,
                "write",
                &f.profile().join(r"AppData\Roaming\new-app.txt")
            ),
            ALLOWED
        );
    }

    /// With Agent Harbor's state in the user's profile (`AH_HOME` set to it),
    /// the profile is guarded but still takes new files, so an agent can
    /// create its configuration files there.
    ///
    /// Falsified by putting the create-deny on every guarded parent.
    #[test]
    #[serial]
    fn a_profile_holding_agent_harbor_state_still_takes_new_files() {
        let f = Fixture::new();
        std::env::set_var("AH_HOME", f.profile());
        let db = f.put(&f.profile().join("daemon.sqlite"), "SQLite format 3");
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &db);
        assert_eq!(
            f.probe(&hiding, "write", &f.profile().join(".gitconfig")),
            ALLOWED
        );
    }

    /// A hidden root cannot be renamed away or deleted, nor can the directory
    /// that holds it, and a hidden file cannot be deleted; the workload
    /// still deletes its own files.
    ///
    /// Falsified by dropping the guard of the directories above hidden
    /// paths: renaming `Roaming` (or the root through it) then succeeds.
    #[test]
    #[serial]
    fn a_hidden_root_cannot_be_moved_away_or_deleted() {
        let f = Fixture::new();
        let db = f.put(&f.roaming_root().join("daemon.sqlite"), "SQLite format 3");
        let mine = f.put(&f.work().join("scratch.txt"), "x");
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(f.probe(&hiding, "rename", &f.roaming_root()), DENIED);
        assert_eq!(f.probe(&hiding, "delete", &f.roaming_root()), DENIED);
        assert_eq!(f.probe(&hiding, "delete", &db), DENIED);
        assert_eq!(
            f.probe(&hiding, "rename", &f.profile().join(r"AppData\Roaming")),
            DENIED
        );
        assert!(db.exists() && f.roaming_root().exists());
        assert_eq!(f.probe(&hiding, "delete", &mine), ALLOWED);
    }

    /// Agent Harbor's own entry directories outside the roots exist before
    /// the workload starts and cannot be moved away, and Agent Harbor's own
    /// directories above them refuse new entries, so a workload cannot put
    /// a directory of its own where Agent Harbor will store a secret.
    /// (A missing directory named by an override: see
    /// `a_missing_override_place_is_created_and_refuses_the_workload`.)
    ///
    /// Falsified by dropping the create-deny of `create_guarded` (the
    /// planted directory and file are then created).
    #[test]
    #[serial]
    fn an_entry_outside_the_roots_cannot_be_moved_away_or_created_first() {
        let f = Fixture::new();
        let hiding = f.prepare(&[f.work()]);
        let config = f.profile().join(r".config\agent-harbor");
        let vault = config.join(r"credentials\vault");
        assert!(
            vault.is_dir(),
            "the vault directory was not created before the launch"
        );
        assert_eq!(f.probe(&hiding, "rename", &vault), DENIED);
        assert_eq!(
            f.probe(&hiding, "write", &vault.join("planted.bin")),
            DENIED
        );
        let planted_dir = config.join(r"credentials\planted");
        assert_eq!(f.probe(&hiding, "mkdir", &planted_dir), DENIED);
        assert!(!planted_dir.exists());
        let planted_file = config.join("planted.toml");
        assert_eq!(f.probe(&hiding, "write", &planted_file), DENIED);
        assert!(!planted_file.exists());
    }

    /// A hidden entry that is a junction hides its target and everything in
    /// it.
    #[test]
    #[serial]
    fn a_junctioned_entry_hides_its_target() {
        let f = Fixture::new();
        let target = f.profile().join("dotfiles-keys");
        let secret = f.put(&target.join("hub.apikey"), "ahk_secret");
        let config = f.profile().join(r".config\agent-harbor");
        std::fs::create_dir_all(&config).expect("config dir");
        let link = config.join("keys");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed");
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &link.join("hub.apikey"));
        f.assert_hidden(&hiding, &secret);
    }

    /// A hidden entry that is a junction stays in place: the workload can
    /// neither delete the junction nor open it to change its permissions,
    /// nor move away the directory its target is in, and what the target
    /// holds stays hidden (a file in it and one level deeper).
    ///
    /// Falsified by dropping `guard_link` from `prepare`: the junction can
    /// then be deleted and opened to change its permissions, and the
    /// target's directory renamed.
    #[test]
    #[serial]
    fn a_hidden_entry_that_is_a_link_stays_in_place() {
        let f = Fixture::new();
        let target_dir = f.profile().join("elsewhere");
        let target = target_dir.join("dotfiles-keys");
        let key = f.put(&target.join("hub.apikey"), "ahk_secret");
        let deeper = f.put(&target.join(r"sub\device.token"), "ahk_deeper");
        let config = f.profile().join(r".config\agent-harbor");
        std::fs::create_dir_all(&config).expect("config dir");
        let link = config.join("keys");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed");
        let hiding = f.prepare(&[f.work()]);
        let link_text = link.to_string_lossy().into_owned();
        let target_dir_text = target_dir.to_string_lossy().into_owned();
        assert_eq!(
            f.probe_with(&hiding, "delete", &link_text, &[]),
            DENIED,
            "delete the junction"
        );
        assert_eq!(
            f.probe_with(&hiding, "open-link-dac", &link_text, &[]),
            DENIED,
            "open the junction to change its permissions"
        );
        assert_eq!(
            f.probe_with(&hiding, "rename", &target_dir_text, &[]),
            DENIED,
            "rename the target's directory"
        );
        f.assert_hidden(&hiding, &key);
        f.assert_hidden(&hiding, &deeper);
        // Still the same junction to the same target.
        assert_eq!(
            std::fs::canonicalize(&link).expect("the junction resolves"),
            std::fs::canonicalize(&target).expect("the target resolves")
        );
    }

    /// An override place that does not exist yet is created by the launch:
    /// the recordings directory is hidden whole, and the database's directory
    /// refuses new entries from the workload, so the workload can create
    /// neither the database nor anything else there first.
    ///
    /// Falsified by dropping the override-directory loop of `prepare` (the
    /// database's directory is then missing, so the workload's probe fails
    /// for a missing directory, not as a refusal).
    #[test]
    #[serial]
    fn a_missing_override_place_is_created_and_refuses_the_workload() {
        let f = Fixture::new();
        let overrides = f.profile().parent().expect("scratch root").join("overrides");
        let recordings = overrides.join("rec");
        let db_dir = overrides.join("db");
        std::env::set_var("AH_RECORDINGS_DIR", &recordings);
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let hiding = f.prepare(&[f.work()]);
        assert!(recordings.is_dir(), "the recordings directory is created");
        assert!(db_dir.is_dir(), "the database's directory is created");
        assert_eq!(
            f.probe(&hiding, "list", &recordings),
            DENIED,
            "list the recordings"
        );
        assert_eq!(
            f.probe(&hiding, "write", &recordings.join("s1.ahr")),
            DENIED,
            "write into the recordings"
        );
        assert_eq!(
            f.probe(&hiding, "write", &db_dir.join("daemon.sqlite")),
            DENIED,
            "create the database first"
        );
        assert_eq!(
            f.probe(&hiding, "mkdir", &db_dir.join("sub")),
            DENIED,
            "add a directory"
        );
        assert_eq!(
            f.probe(&hiding, "rename", &db_dir),
            DENIED,
            "move the directory away"
        );
    }

    /// An override place that already exists is the user's and is left as it
    /// is: the workload may still add its own files there, while the entries
    /// the override names (the database, the recordings) stay hidden.
    #[test]
    #[serial]
    fn an_existing_override_place_is_left_to_the_user_with_its_entries_hidden() {
        let f = Fixture::new();
        let overrides = f.profile().parent().expect("scratch root").join("overrides");
        let recordings = overrides.join("rec");
        let db_dir = overrides.join("db");
        let capture = f.put(&recordings.join("s1.ahr"), "voice");
        let database = f.put(&db_dir.join("daemon.sqlite"), "SQLite format 3");
        std::env::set_var("AH_RECORDINGS_DIR", &recordings);
        std::env::set_var("AH_DAEMON_DB_PATH", &database);
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &capture);
        f.assert_hidden(&hiding, &database);
        assert_eq!(
            f.probe(&hiding, "write", &db_dir.join("workload-notes.txt")),
            ALLOWED,
            "the user's existing directory still takes new files"
        );
    }

    /// An existing override place no launch recorded as created is not
    /// taken for one, whatever it is called, even when it bears Agent
    /// Harbor's own name: it is not hidden whole (the workload may still list
    /// it), and only the entries the override names are hidden.
    ///
    /// Falsified by trusting an existing place by its name (it is then
    /// hidden whole and the workload's listing is refused).
    #[test]
    #[serial]
    fn an_existing_place_no_launch_created_is_the_users_whatever_its_name() {
        let f = Fixture::new();
        let db_dir = f.profile().parent().expect("scratch root").join(r"overrides\agent-harbor");
        let database = f.put(&db_dir.join("daemon.sqlite"), "SQLite format 3");
        std::env::set_var("AH_DAEMON_DB_PATH", &database);
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &database);
        assert_eq!(
            f.probe(&hiding, "list", &db_dir),
            ALLOWED,
            "a place named agent-harbor that no launch created is not hidden whole"
        );
    }

    /// What a launch recognises as a place it created is its own record (by
    /// file ID, out of every workload's reach), not anything on the
    /// directory: one made before the launch and given the entries a created
    /// place carries, including a deny for a SID derived from Agent Harbor's
    /// public labels, is still the user's and is left as it is (named in a
    /// warning), not hidden whole as a place a launch created.
    ///
    /// Falsified by recognising a place by an entry on it (the forged place is
    /// then hidden whole and the write below is refused).
    #[test]
    #[serial]
    fn a_place_forged_to_look_created_is_left_as_the_users() {
        let f = Fixture::new();
        let db_dir = f.profile().parent().expect("scratch root").join(r"overrides\db");
        std::fs::create_dir_all(&db_dir).expect("the forged place");
        // icacls refuses a SID no account maps to; .NET's Set-Acl takes it.
        for label in ["override-place-v1", "hidden"] {
            let sid = state_hiding::sid_string(&state_hiding::derived_sid(label));
            let script = format!(
                "$acl = Get-Acl -LiteralPath '{dir}'; \
                 $sid = New-Object System.Security.Principal.SecurityIdentifier '{sid}'; \
                 $acl.AddAccessRule((New-Object \
                 System.Security.AccessControl.FileSystemAccessRule($sid, 'ReadData', 'Deny'))); \
                 Set-Acl -LiteralPath '{dir}' -AclObject $acl",
                dir = db_dir.display()
            );
            let status = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .stdout(std::process::Stdio::null())
                .status()
                .expect("run powershell");
            assert!(status.success(), "forge a deny for {sid} with Set-Acl");
        }
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(
            f.probe(&hiding, "write", &db_dir.join("notes.txt")),
            ALLOWED,
            "a forged place is not taken for one a launch created"
        );
    }

    /// A place a launch created that is later replaced by another directory
    /// under the same name is no longer recognised: the record holds the
    /// created directory's file ID, which the replacement does not have.
    ///
    /// Falsified by recognising a recorded place by its path alone (the
    /// replacement is then hidden whole and the write below is refused).
    #[test]
    #[serial]
    fn a_created_place_replaced_under_its_name_is_not_recognised() {
        let f = Fixture::new();
        let db_dir = f.profile().parent().expect("scratch root").join(r"overrides\db");
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let _ = f.prepare(&[f.work()]);
        // The user (this process) moves the created place away and makes a
        // directory of their own under its name.
        std::fs::rename(&db_dir, db_dir.with_file_name("db.old")).expect("move the place away");
        std::fs::create_dir(&db_dir).expect("the replacement");
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(
            f.probe(&hiding, "write", &db_dir.join("notes.txt")),
            ALLOWED,
            "the replacement is the user's"
        );
    }

    /// The outermost directory a launch created above an override place
    /// cannot be moved away and replaced, at the launch that created it and
    /// at every later one: the directory holding it refuses the workload
    /// deleting a child.
    ///
    /// Falsified by guarding only the place's immediate parent (the top
    /// created level can then be renamed).
    #[test]
    #[serial]
    fn the_outermost_created_level_cannot_be_moved_away() {
        let f = Fixture::new();
        let top = f.profile().parent().expect("scratch root").join("overrides");
        let db_dir = top.join(r"a\b\db");
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let first = f.prepare(&[f.work()]);
        assert_eq!(
            f.probe(&first, "rename", &top),
            DENIED,
            "move the top level away"
        );
        let later = f.prepare(&[f.work()]);
        assert_eq!(
            f.probe(&later, "rename", &top),
            DENIED,
            "move the top level away at a later launch"
        );
        assert_eq!(
            f.probe(&later, "rename", &top.join("a")),
            DENIED,
            "move a middle level away at a later launch"
        );
    }

    /// An override place the launch creates is hidden whole, so the database
    /// Agent Harbor creates there during the session is hidden from the
    /// moment it exists, not only from the next launch on.
    ///
    /// Falsified by creating the place without the inheritable denies (the
    /// database is then readable until the next launch).
    #[test]
    #[serial]
    fn a_file_agent_harbor_creates_later_in_an_override_place_is_hidden() {
        let f = Fixture::new();
        let db_dir = f.profile().parent().expect("scratch root").join(r"overrides\db");
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let hiding = f.prepare(&[f.work()]);
        // Agent Harbor (this process, the launcher's identity) creates the
        // database after the launch was prepared.
        let database = f.put(&db_dir.join("daemon.sqlite"), "SQLite format 3");
        f.assert_hidden(&hiding, &database);
        // The next launch accepts the place it created and checks it whole.
        let again = f.prepare(&[f.work()]);
        f.assert_hidden(&again, &database);
    }

    /// Every missing directory above an override place is created with its
    /// protection: the workload can add nothing to it and can neither move
    /// it nor change its permissions. Agent Harbor itself can still write
    /// the place.
    ///
    /// Falsified by creating the levels without their descriptors (the
    /// workload can then add a directory to an upper level).
    #[test]
    #[serial]
    fn every_missing_level_above_an_override_place_refuses_the_workload() {
        let f = Fixture::new();
        let upper = f.profile().parent().expect("scratch root").join("overrides");
        let middle = upper.join("a");
        let db_dir = middle.join(r"b\db");
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let hiding = f.prepare(&[f.work()]);
        for level in [&upper, &middle, &middle.join("b")] {
            assert_eq!(
                f.probe(&hiding, "mkdir", &level.join("planted")),
                DENIED,
                "add a directory to {}",
                level.display()
            );
            assert_eq!(
                f.probe(&hiding, "write", &level.join("planted.txt")),
                DENIED,
                "add a file to {}",
                level.display()
            );
            assert_eq!(
                f.probe(&hiding, "set-dacl", level),
                DENIED,
                "change the permissions of {}",
                level.display()
            );
        }
        assert_eq!(
            f.probe(&hiding, "rename", &middle),
            DENIED,
            "move an upper level away"
        );
        std::fs::write(db_dir.join("daemon.sqlite"), "SQLite format 3")
            .expect("Agent Harbor writes the place it created");
    }

    /// An override place that is a junction is not Agent Harbor's, whatever
    /// it is called: it is left as it is (named in a warning), and its
    /// target is not taken over.
    ///
    /// Falsified by hiding an existing place whole without checking it (the
    /// junction's target, the workload's own directory, is then taken over).
    #[test]
    #[serial]
    fn an_override_place_that_is_a_link_is_not_trusted() {
        let f = Fixture::new();
        let elsewhere = f.work().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("the junction's target");
        let parent = f.profile().parent().expect("scratch root").join(r"overrides\agent-harbor");
        std::fs::create_dir_all(&parent).expect("the place's parent");
        let db_dir = parent.join("db");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&db_dir)
            .arg(&elsewhere)
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed");
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(
            f.probe(&hiding, "write", &elsewhere.join("notes.txt")),
            ALLOWED,
            "the junction's target (the workload's own directory) is not hidden"
        );
    }

    /// An override place an earlier launch created is in its record, and a
    /// later launch hides it whole again (a file added between the launches
    /// with permissions of its own is hidden too).
    ///
    /// Falsified by not recording the created place (the later launch then
    /// leaves the place as the user's).
    #[test]
    #[serial]
    fn an_override_place_an_earlier_launch_created_stays_hidden_whole() {
        let f = Fixture::new();
        let db_dir = f.profile().parent().expect("scratch root").join(r"overrides\db");
        std::env::set_var("AH_DAEMON_DB_PATH", db_dir.join("daemon.sqlite"));
        let _ = f.prepare(&[f.work()]);
        let key = f.put(&db_dir.join("chat-history.key"), "k");
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &key);
        assert_eq!(
            f.probe(&hiding, "write", &db_dir.join("planted.txt")),
            DENIED,
            "add a file to the place"
        );
    }

    /// From the launcher's side, a workload's own token denies every other
    /// sandbox: its DACL holds a deny of the sandbox SID covering every token
    /// right, before the user's allow, and the `OWNER RIGHTS` entry grants
    /// only reading the permissions.
    ///
    /// Falsified by dropping the default DACL of the sandbox token.
    #[test]
    #[serial]
    fn a_workloads_token_denies_other_sandboxes_from_the_launchers_side() {
        let f = Fixture::new();
        let hiding = f.prepare(&[f.work()]);
        let pid_file = f.work().join("w.pid");
        let pid_arg = pid_file.to_string_lossy().into_owned();
        let work = f.work();
        let helper = find_helper_path();
        let workload = std::thread::spawn(move || {
            let env: Vec<(String, String)> = std::env::vars().collect();
            let command = vec![
                helper.to_string_lossy().into_owned(),
                "probe".to_string(),
                "pid-sleep".to_string(),
                pid_arg,
            ];
            ah_sandbox_windows::run_in_job_object_with_dlls_hiding_state(
                &command,
                &work,
                &env,
                &[],
                &hiding,
            )
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let pid: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = text.trim().parse() {
                    break pid;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the workload never started"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        let entries = token_dacl_of(pid);
        let hidden = state_hiding::hidden_sid();
        // TOKEN_ALL_ACCESS: what GENERIC_ALL maps to on a token.
        const TOKEN_ALL: u32 = 0x000F_01FF;
        const READ_CONTROL: u32 = 0x0002_0000;
        const OWNER_RIGHTS: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 3, 4, 0, 0, 0];
        let deny = entries
            .iter()
            .position(|(allow, mask, sid)| {
                !allow && sid == &hidden && mask & TOKEN_ALL == TOKEN_ALL
            })
            .unwrap_or_else(|| panic!("no deny of the sandbox SID in {entries:?}"));
        let first_wide_allow = entries
            .iter()
            .position(|(allow, mask, sid)| {
                *allow
                    && mask & TOKEN_ALL == TOKEN_ALL
                    && sid != &hidden
                    && sid.get(..8) != Some(&[1, 4, 0, 0, 0, 0, 0, 9][..])
            })
            .unwrap_or(usize::MAX);
        assert!(
            deny < first_wide_allow,
            "the sandbox deny comes after a broad allow: {entries:?}"
        );
        for (allow, mask, sid) in &entries {
            if sid[..] == OWNER_RIGHTS[..] {
                assert!(
                    *allow && *mask == READ_CONTROL,
                    "OWNER RIGHTS grants {mask:#x}"
                );
            }
        }
        let _ = workload.join();
    }

    /// The entries of the DACL of process `pid`'s token, as (allow, mask,
    /// SID bytes), read with this process's own identity.
    fn token_dacl_of(pid: u32) -> Vec<(bool, u32, Vec<u8>)> {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
        use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
        use windows_sys::Win32::Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetLengthSid,
            PSECURITY_DESCRIPTOR,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        const READ_CONTROL: u32 = 0x0002_0000;
        const ACCESS_ALLOWED: u8 = 0;
        const ACCESS_DENIED: u8 = 1;
        // SAFETY: plain handle and security calls on handles this function
        // owns and closes; every pointer is checked before use.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            assert!(!process.is_null(), "open the workload process");
            let mut token: HANDLE = std::ptr::null_mut();
            let opened = OpenProcessToken(process, READ_CONTROL, &mut token);
            CloseHandle(process);
            assert!(
                opened != 0,
                "open the workload's token for reading its DACL"
            );
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let rc = GetSecurityInfo(
                token,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            );
            CloseHandle(token);
            assert_eq!(rc, 0, "read the token's DACL");
            assert!(!dacl.is_null(), "the token has a DACL");
            let mut info = ACL_SIZE_INFORMATION {
                AceCount: 0,
                AclBytesInUse: 0,
                AclBytesFree: 0,
            };
            GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            );
            let mut entries = Vec::new();
            for index in 0..info.AceCount {
                let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
                if GetAce(dacl, index, &mut raw) == 0 || raw.is_null() {
                    continue;
                }
                let header = &*(raw as *const ACE_HEADER);
                if header.AceType != ACCESS_ALLOWED && header.AceType != ACCESS_DENIED {
                    continue;
                }
                let body = &*(raw as *const ACCESS_ALLOWED_ACE);
                let sid_ptr = std::ptr::addr_of!(body.SidStart) as *mut std::ffi::c_void;
                let len = GetLengthSid(sid_ptr) as usize;
                let sid = std::slice::from_raw_parts(sid_ptr as *const u8, len).to_vec();
                entries.push((header.AceType == ACCESS_ALLOWED, body.Mask, sid));
            }
            LocalFree(sd);
            entries
        }
    }

    /// A file moved into a hidden root keeps the permissions it had; the next
    /// launch hides it.
    #[test]
    #[serial]
    fn a_file_moved_in_with_its_own_permissions_is_hidden() {
        let f = Fixture::new();
        let _ = f.prepare(&[f.work()]);
        let outside = f.put(
            &f.profile().join(r"elsewhere\backup.sqlite"),
            "SQLite format 3",
        );
        let moved = f.roaming_root().join("backup.sqlite");
        std::fs::rename(&outside, &moved).expect("move into the hidden root");
        let hiding = f.prepare(&[f.work()]);
        f.assert_hidden(&hiding, &moved);
    }

    /// The workload cannot open the launcher's process to read its memory.
    ///
    /// Falsified by dropping `protect_current_process` from `prepare`, or its
    /// `OWNER RIGHTS` entries (the permissions can then be rewritten first).
    #[test]
    #[serial]
    fn the_workload_cannot_open_the_launchers_process() {
        let f = Fixture::new();
        let hiding = f.prepare(&[f.work()]);
        let me = std::process::id().to_string();
        assert_eq!(f.probe_with(&hiding, "open-process", &me, &[]), DENIED);
        // Not by rewriting its permissions first (the workload runs as the
        // owner), nor through one of its threads.
        assert_eq!(f.probe_with(&hiding, "open-process-dac", &me, &[]), DENIED);
        assert_eq!(f.probe_with(&hiding, "open-thread-ctx", &me, &[]), DENIED);
        // Nor its token (querying the process alone would open it).
        assert_eq!(f.probe_with(&hiding, "open-token", &me, &[]), DENIED);
        // Positive control: the workload opens its own process, and its own
        // token (whose permissions are the workload's, not the launcher's).
        assert_eq!(f.probe_with(&hiding, "open-process", "self", &[]), ALLOWED);
        assert_eq!(f.probe_with(&hiding, "open-token", "self", &[]), ALLOWED);
        assert_eq!(
            f.probe_with(&hiding, "open-process-dac", "self", &[]),
            ALLOWED
        );
    }

    /// A helper process the launcher starts after it protected itself is
    /// refused to the workload from the moment it exists: its process and its
    /// thread take the launcher's default permissions, which deny the sandbox.
    ///
    /// Falsified by dropping the default-DACL step of
    /// `protect_current_process`.
    #[test]
    #[serial]
    fn a_helper_the_launcher_starts_later_is_refused_to_the_workload() {
        let f = Fixture::new();
        let hiding = f.prepare(&[f.work()]);
        /// The helper, stopped however the test ends.
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        // `pid-sleep` writes its pid there and sleeps.
        let pid_file = f.work().join("helper.pid");
        let helper = KillOnDrop(
            std::process::Command::new(env!("CARGO_BIN_EXE_sandbox_test_helper"))
                .args(["probe", "pid-sleep"])
                .arg(&pid_file)
                .spawn()
                .expect("start a helper process"),
        );
        let pid = helper.0.id().to_string();
        assert_eq!(
            f.probe_with(&hiding, "open-process", &pid, &[]),
            DENIED,
            "open the helper process"
        );
        assert_eq!(
            f.probe_with(&hiding, "open-thread-ctx", &pid, &[]),
            DENIED,
            "open the helper's thread"
        );
    }

    /// One session's workload cannot open another session's processes; each
    /// opens its own.
    ///
    /// Falsified by dropping the default DACL of the sandbox token, or its
    /// `OWNER RIGHTS` entry.
    #[test]
    #[serial]
    fn sessions_cannot_open_each_others_processes() {
        let f = Fixture::new();
        let pid_file = f.work().join("b.pid");
        let hiding_b = f.prepare(&[f.work()]);
        let pid_arg = pid_file.to_string_lossy().into_owned();
        let work = f.work();
        let helper = find_helper_path();
        let b = std::thread::spawn(move || {
            let env: Vec<(String, String)> = std::env::vars().collect();
            let command = vec![
                helper.to_string_lossy().into_owned(),
                "probe".to_string(),
                "pid-sleep".to_string(),
                pid_arg,
            ];
            ah_sandbox_windows::run_in_job_object_with_dlls_hiding_state(
                &command,
                &work,
                &env,
                &[],
                &hiding_b,
            )
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let pid = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                if !text.is_empty() {
                    break text;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "session B never started"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        let hiding_a = f.prepare(&[f.work()]);
        for op in ["open-process", "open-process-dac", "open-thread-ctx"] {
            assert_eq!(f.probe_with(&hiding_a, op, pid.trim(), &[]), DENIED, "{op}");
        }
        assert_eq!(
            b.join().expect("session B").expect("run session B"),
            ALLOWED
        );
    }

    /// The workload holds no privilege the launcher holds beyond bypassing
    /// traverse checks (`DISABLE_MAX_PRIVILEGE`).
    #[test]
    #[serial]
    fn the_workload_holds_no_privileges() {
        let f = Fixture::new();
        let hiding = f.prepare(&[f.work()]);
        let held_by_launcher = |name: &str| {
            std::process::Command::new(find_helper_path())
                .args(["probe", "has-privilege", name])
                .status()
                .map(|s| s.code() == Some(ALLOWED))
                .unwrap_or(false)
        };
        let mut checked = 0;
        for name in [
            "SeImpersonatePrivilege",
            "SeCreateGlobalPrivilege",
            "SeIncreaseWorkingSetPrivilege",
            "SeShutdownPrivilege",
            "SeTimeZonePrivilege",
            "SeUndockPrivilege",
            "SeBackupPrivilege",
            "SeRestorePrivilege",
            "SeDebugPrivilege",
        ] {
            if held_by_launcher(name) {
                checked += 1;
                assert_eq!(
                    f.probe_with(&hiding, "has-privilege", name, &[]),
                    DENIED,
                    "the workload kept {name}"
                );
            }
        }
        assert!(
            checked > 0,
            "the launcher holds none of the checked privileges"
        );
        assert_eq!(
            f.probe_with(&hiding, "has-privilege", "SeChangeNotifyPrivilege", &[]),
            ALLOWED
        );
    }

    /// The launch `ah agent start` makes, with the interpose shim injected
    /// (Detours creates the workload through the restricted-token routine),
    /// hides the same paths, in the workload and in its child.
    #[test]
    #[serial]
    fn a_launch_with_the_interpose_shim_hides_too() {
        let f = Fixture::new();
        let db = f.put(&f.roaming_root().join("daemon.sqlite"), "SQLite format 3");
        let mine = f.put(&f.work().join("readme.txt"), "hello");
        let hiding = f.prepare(&[f.work()]);
        let shim = shim_dll();
        let dlls = [shim.as_path()];
        let db_arg = db.to_string_lossy().into_owned();
        assert_eq!(f.probe_with(&hiding, "read", &db_arg, &dlls), DENIED);
        assert_eq!(f.probe_with(&hiding, "child-read", &db_arg, &dlls), DENIED);
        assert_eq!(
            f.probe_with(&hiding, "read", &mine.to_string_lossy(), &dlls),
            ALLOWED
        );
    }

    /// A workload that restricts its own token to its user SID (dropping the
    /// sandbox SID, since restricting an already restricted token intersects
    /// the restricting SIDs) and impersonates the result must still not read
    /// a hidden file.
    ///
    /// EXPECTED TO FAIL until SEC-738 is fixed: the hiding is not a boundary
    /// against code that manipulates its own token
    /// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1). The
    /// `should_panic` names this test's own assertion, so it passes only
    /// while the workload really reads the file that way; the redesign makes
    /// the assertion hold and must remove the attribute.
    #[test]
    #[serial]
    #[should_panic(
        expected = "a workload regained access to hidden state by restricting its own token"
    )]
    fn a_workload_that_filters_its_own_token_still_cannot_read_hidden_state() {
        let f = Fixture::new();
        let db = f.put(&f.roaming_root().join("daemon.sqlite"), "SQLite format 3");
        let hiding = f.prepare(&[f.work()]);
        assert_eq!(
            f.probe(&hiding, "filter-read", &db),
            DENIED,
            "a workload regained access to hidden state by restricting its own token"
        );
    }
}
