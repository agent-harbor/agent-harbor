// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 guard: a test run never reads or creates the real OS-store entries
//! of the chat-history master key (`agent-harbor.chat-history` /
//! `master-key-v1`) or the daemon key (`agent-harbor.daemon-db` /
//! `daemon-key-v1`) through a production loader
//! (`specs/Encrypted-Chat-History-Database.md` § "Key storage", "Keys in
//! tests").
//!
//! The guard points the process-default credential store, which is what a
//! production loader reaches for, at `keyring_core`'s mock store, and checks
//! that store afterwards. The mock stands in for the OS store here because the
//! real one must never be touched by a test (and a Linux test build links
//! none); the mock is the crate's own double with the native stores' `Entry`
//! API. Everything else is real: the production constructors
//! (`ChatHistoryMasterKeyLoader::new`, `daemon_database_key_loader`), the
//! process environment they read, and the key files on disk.
//!
//! The phases share the process-wide default store and environment, so they
//! run in one test, in order. The last phase is the control: with the store
//! declared private, the same loader does reach it, which shows that the
//! first two phases observe the guard and not an unreachable store.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use ah_local_db::chat_history_keys::injected_key_file_name;
use ah_local_db::history::migration::{
    DAEMON_DB_KEYCHAIN_ACCOUNT, DAEMON_DB_KEYCHAIN_SERVICE, daemon_database_key_loader,
};
use ah_local_db::{
    ChatHistoryKeyStorage, ChatHistoryMasterKeyLoader, TEST_INJECTED_KEYS_DIR_ENV,
    TEST_ISOLATED_OS_STORE_ENV, TEST_RUN_MARKER_ENVS, TestKeyCustody,
};

const HISTORY_SERVICE: &str = "agent-harbor.chat-history";
const HISTORY_ACCOUNT: &str = "master-key-v1";

/// Whether `store` holds an entry for `service`/`account`.
fn store_holds(store: &Arc<keyring_core::CredentialStore>, service: &str, account: &str) -> bool {
    match store.build(service, account, None).expect("entry").get_secret() {
        Ok(_) => true,
        Err(keyring_core::Error::NoEntry) => false,
        Err(other) => panic!("the mock store failed: {other:?}"),
    }
}

/// The production entries the guard protects are absent from `store`.
fn assert_store_untouched(store: &Arc<keyring_core::CredentialStore>, phase: &str) {
    assert!(
        !store_holds(store, HISTORY_SERVICE, HISTORY_ACCOUNT),
        "{phase}: the chat-history master key entry was created in the process-default store"
    );
    assert!(
        !store_holds(
            store,
            DAEMON_DB_KEYCHAIN_SERVICE,
            DAEMON_DB_KEYCHAIN_ACCOUNT
        ),
        "{phase}: the daemon key entry was created in the process-default store"
    );
}

#[cfg(unix)]
fn assert_owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(path).expect("key file metadata").permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{} is owner-only", path.display());
}

#[cfg(not(unix))]
fn assert_owner_only(_path: &Path) {}

#[test]
fn a_test_run_never_reaches_the_real_key_entries() {
    // Debug builds only: the custody is compiled into every build, but read
    // only under `debug_assertions`, and the test profile has them.
    if !cfg!(debug_assertions) {
        panic!("the guard runs in a debug build: a release build reads no test custody");
    }

    let store: Arc<keyring_core::CredentialStore> =
        keyring_core::mock::Store::new().expect("mock store");
    keyring_core::set_default_store(Arc::clone(&store));

    let scratch = tempfile::tempdir().expect("tempdir");
    let daemon_db = scratch.path().join("state").join("daemon.sqlite");
    for name in [
        TEST_INJECTED_KEYS_DIR_ENV,
        TEST_ISOLATED_OS_STORE_ENV,
        "AH_CHAT_HISTORY_KEY_FILE",
    ] {
        std::env::remove_var(name);
    }
    // A test run, as cargo-nextest marks one.
    std::env::set_var(TEST_RUN_MARKER_ENVS[0], "guard-run");

    // Phase 1: injected keys. Both production loaders use files in the
    // injected directory and nothing else.
    let injected = scratch.path().join("injected-keys");
    std::env::set_var(TEST_INJECTED_KEYS_DIR_ENV, &injected);
    let history = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore);
    assert_eq!(
        history.test_custody(),
        &TestKeyCustody::Injected(injected.clone())
    );
    let history_key = history.load_or_provision().expect("injected history key");
    let daemon = daemon_database_key_loader(ChatHistoryKeyStorage::OsStore, &daemon_db);
    let daemon_key = daemon.load_or_provision().expect("injected daemon key");
    assert_ne!(
        history_key.as_bytes(),
        daemon_key.as_bytes(),
        "each entry has its own key"
    );
    let history_file = injected.join(injected_key_file_name(HISTORY_SERVICE, HISTORY_ACCOUNT));
    let daemon_file = injected.join(injected_key_file_name(
        DAEMON_DB_KEYCHAIN_SERVICE,
        DAEMON_DB_KEYCHAIN_ACCOUNT,
    ));
    assert_eq!(
        std::fs::read(&history_file).expect("the injected history key file"),
        history_key.as_bytes().to_vec()
    );
    assert_eq!(
        std::fs::read(&daemon_file).expect("the injected daemon key file"),
        daemon_key.as_bytes().to_vec()
    );
    assert_owner_only(&history_file);
    assert_owner_only(&daemon_file);
    // A fresh loader (another process of the same test) gets the same key.
    let again = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore)
        .load_or_provision()
        .expect("reload");
    assert_eq!(again.as_bytes(), history_key.as_bytes());
    assert!(
        !daemon_db.parent().expect("parent").exists(),
        "the daemon key file beside the database is not used"
    );
    assert_store_untouched(&store, "injected keys");

    // An injection that is not an absolute path fails closed, it does not
    // fall back to the OS store.
    std::env::set_var(TEST_INJECTED_KEYS_DIR_ENV, "relative/keys");
    let error = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore)
        .load_or_provision()
        .expect_err("a relative injection is refused");
    assert!(
        error.to_string().contains(TEST_INJECTED_KEYS_DIR_ENV),
        "{error}"
    );
    assert_store_untouched(&store, "relative injection");

    // Phase 2: a test run without injected keys. The process-default store
    // is treated as absent: Linux uses its key file, as on a host without a
    // Secret Service; macOS and Windows have no key.
    std::env::remove_var(TEST_INJECTED_KEYS_DIR_ENV);
    let key_file = scratch.path().join("explicit").join("chat-history.master.key");
    std::env::set_var("AH_CHAT_HISTORY_KEY_FILE", &key_file);
    let without = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore);
    assert_eq!(
        without.test_custody(),
        &TestKeyCustody::TestRunWithoutOsStore
    );
    let outcome = without.load_or_provision();
    if cfg!(any(target_os = "macos", windows)) {
        let error = outcome.expect_err("no key without the OS store");
        assert!(
            error.to_string().contains(TEST_INJECTED_KEYS_DIR_ENV),
            "{error}"
        );
    } else {
        let key = outcome.expect("the Linux key file");
        assert_eq!(
            std::fs::read(&key_file).expect("key file"),
            key.as_bytes().to_vec()
        );
    }
    let daemon_outcome =
        daemon_database_key_loader(ChatHistoryKeyStorage::OsStore, &daemon_db).load_or_provision();
    assert_eq!(
        daemon_outcome.is_ok(),
        !cfg!(any(target_os = "macos", windows)),
        "the daemon key follows the same rule"
    );
    assert_store_untouched(&store, "test run without injected keys");

    // Phase 3 (control): a harness that declared the store private reaches
    // it through the very same constructor.
    std::env::set_var(TEST_ISOLATED_OS_STORE_ENV, "1");
    let isolated = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore);
    assert_eq!(isolated.test_custody(), &TestKeyCustody::IsolatedOsStore);
    isolated.load_or_provision().expect("the declared-private store");
    assert!(
        store_holds(&store, HISTORY_SERVICE, HISTORY_ACCOUNT),
        "with the store declared private the loader uses it, so the phases above observed \
         the guard"
    );

    for name in [
        TEST_INJECTED_KEYS_DIR_ENV,
        TEST_ISOLATED_OS_STORE_ENV,
        "AH_CHAT_HISTORY_KEY_FILE",
        TEST_RUN_MARKER_ENVS[0],
    ] {
        std::env::remove_var(name);
    }
}

/// The custody is a function of the build kind and the environment: a
/// release build reads none of the variables, and outside a test run a debug
/// build keeps the production policy.
#[test]
fn custody_resolution() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    };
    // An absolute path on whichever platform runs this test: `/keys` is not
    // absolute on Windows (no drive letter), which `TestKeyCustody::resolve`
    // would otherwise read as `InvalidInjection`. A `const` (not `let`), so
    // the `injected` array below stays a constant expression eligible for
    // `'static` rvalue promotion, as `env`'s signature requires.
    #[cfg(windows)]
    const ABS_KEYS_DIR: &str = r"C:\keys";
    #[cfg(not(windows))]
    const ABS_KEYS_DIR: &str = "/keys";
    let injected: &[(&str, &str)] = &[
        (TEST_INJECTED_KEYS_DIR_ENV, ABS_KEYS_DIR),
        ("NEXTEST_RUN_ID", "run"),
    ];
    assert_eq!(
        TestKeyCustody::resolve(false, env(injected)),
        TestKeyCustody::Production,
        "a release build ignores the injection"
    );
    assert_eq!(
        TestKeyCustody::resolve(true, env(injected)),
        TestKeyCustody::Injected(ABS_KEYS_DIR.into())
    );
    assert_eq!(
        TestKeyCustody::resolve(true, env(&[(TEST_INJECTED_KEYS_DIR_ENV, "keys")])),
        TestKeyCustody::InvalidInjection("keys".into())
    );
    assert_eq!(
        TestKeyCustody::resolve(true, env(&[])),
        TestKeyCustody::Production,
        "a debug build outside a test run (a developer's daemon) keeps the production policy"
    );
    assert_eq!(
        TestKeyCustody::resolve(true, env(&[("AH_TEST_SUITE_RUN_ID", "suite")])),
        TestKeyCustody::TestRunWithoutOsStore
    );
    assert_eq!(
        TestKeyCustody::resolve(
            true,
            env(&[("NEXTEST_RUN_ID", "run"), (TEST_ISOLATED_OS_STORE_ENV, "1")])
        ),
        TestKeyCustody::IsolatedOsStore
    );
    assert_eq!(
        TestKeyCustody::resolve(
            true,
            env(&[
                ("NEXTEST_RUN_ID", "run"),
                (TEST_ISOLATED_OS_STORE_ENV, "yes")
            ])
        ),
        TestKeyCustody::TestRunWithoutOsStore,
        "only exactly `1` declares the store private"
    );
    assert_eq!(
        TestKeyCustody::resolve(true, env(&[("NEXTEST_RUN_ID", "")])),
        TestKeyCustody::Production,
        "an empty marker is no marker"
    );
    assert_eq!(
        injected_key_file_name("agent-harbor.chat-history", "../../etc/x y"),
        "agent-harbor.chat-history..._.._etc_x_y.key"
    );
}
