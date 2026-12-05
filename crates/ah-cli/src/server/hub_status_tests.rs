// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of [`super`] (`hub_status.rs`): the appliance block of
//! `ah server status`, `specs/One-Click-Cloud-Launchers.md` § "Runtime
//! Selection of TLS Mode and Database (Appliance Image)" §3 and §5.
//!
//! # What is real and what is injected
//!
//! The selection is the real one ([`run_selection`]) over a temporary hub: its
//! real record and tmpfs outputs, real certificates from `rcgen` and from the
//! internal CA's own `ensure_internal_tls`, a real SQLite file. `status` then
//! reads them as it would on the appliance. The one thing injected is the
//! PostgreSQL probe (a closure): no test host runs a PostgreSQL server with
//! `peer` authentication for the hub's account, so that probe is proved by the
//! appliance VM test (`ah-oss-hub-appliance-boot-test.nix`, PostgreSQL
//! scenario); here the closure only proves that the PostgreSQL probe is asked
//! (with the URL the selector wrote to `hub.env`) when PostgreSQL is selected
//! and never when SQLite is, and the other way round for the SQLite probe.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use super::super::hub_selection::{SelectOptions, run_selection};
use super::*;

const NOW: &str = "2026-11-22T10:00:00Z";
const PG_URL: &str = "postgresql:///ah?host=/run/postgresql&port=5432&user=ah";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(NOW).unwrap().with_timezone(&Utc)
}

struct Hub {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Hub {
    fn new() -> Hub {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("state")).unwrap();
        fs::write(
            root.join("mountinfo"),
            format!(
                "100 1 8:16 / {} rw - ext4 /dev/vdb rw\n",
                root.join("state").display()
            ),
        )
        .unwrap();
        Hub { _tmp: tmp, root }
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn env(&self) -> PathBuf {
        self.root.join("hub-launcher.env")
    }

    fn paths(&self) -> StatusPaths {
        StatusPaths {
            run_dir: self.root.join("run"),
            state_dir: self.state(),
            launcher_env: self.env(),
        }
    }

    /// Run the real selection on `env` (the launcher document's text).
    fn select(&self, env: &str) -> Result<(), String> {
        fs::write(self.env(), env).unwrap();
        run_selection(&SelectOptions {
            launcher_env: self.env(),
            tls_env: self.root.join("hub-tls.env"),
            state_dir: self.state(),
            runtime_dir: self.root.join("run"),
            mountinfo: self.root.join("mountinfo"),
            meminfo: self.root.join("meminfo-absent"),
            // These tests are about the status, not the memory minimum.
            postgres_min_memory_mib: 0,
            owner: None,
            postgres_url: Some(PG_URL.to_string()),
            coordination_db_claimed: false,
            now: NOW.to_string(),
        })
        .map(|_| ())
        .map_err(|refusal| refusal.to_string())
    }

    fn put_sqlite(&self) -> PathBuf {
        let db = self.state().join("db");
        fs::create_dir_all(&db).unwrap();
        let path = db.join("daemon.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .unwrap();
        path
    }

    /// A self-signed certificate with `common_name`, valid until `not_after`.
    fn put_cert(&self, path: &Path, common_name: &str, not_after: (i32, u8, u8)) {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params =
            rcgen::CertificateParams::new(vec!["hub.example.test".to_string()]).unwrap();
        params.distinguished_name.push(rcgen::DnType::CommonName, common_name);
        params.not_before = rcgen::date_time_ymd(2025, 1, 1);
        params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, params.self_signed(&key).unwrap().pem()).unwrap();
    }
}

fn never_sqlite(_: &Path) -> Connectivity {
    panic!("the SQLite probe ran although PostgreSQL is selected");
}

fn never_postgres(_: &str) -> Connectivity {
    panic!("the PostgreSQL probe ran although SQLite is selected");
}

/// The real in-process SQLite probe, and a PostgreSQL probe that must not run.
fn collect_sqlite(hub: &Hub) -> Option<SelectionStatus> {
    collect(
        &hub.paths(),
        now(),
        &Probes {
            sqlite: &probe_sqlite,
            postgres: &never_postgres,
        },
    )
}

#[test]
fn a_machine_that_is_not_the_appliance_has_no_block() {
    let hub = Hub::new();
    assert_eq!(collect_sqlite(&hub), None);
}

#[test]
fn internal_ca_with_sqlite_reports_the_roots_fingerprint_and_expiry() {
    let hub = Hub::new();
    hub.select("").unwrap();
    let tls = hub.state().join("identity/tls-internal");
    ah_rest_server::tls_internal::ensure_internal_tls(&tls, &["10.0.0.5".to_string()]).unwrap();
    hub.put_sqlite();
    let status = collect_sqlite(&hub).expect("an appliance block");
    assert_eq!(status.tls_mode.as_deref(), Some("internal-ca"));
    let fingerprint =
        ah_rest_server::tls_internal::root_fingerprint_of_file(&tls.join("root-ca.crt")).unwrap();
    let text = status.render();
    assert!(text.contains("tls: internal-ca\n"), "{text}");
    assert!(
        text.contains(&format!("tls root fingerprint: {fingerprint}\n")),
        "{text}"
    );
    assert!(text.contains("tls root expires: 20"), "{text}");
    assert!(text.contains("tls certificate expires: 20"), "{text}");
    assert!(text.contains("database: sqlite\n"), "{text}");
    assert!(text.contains("database connectivity: ok ("), "{text}");
    assert!(
        text.contains("selection: recorded 2026-11-22T10:00:00Z, from the launcher document\n"),
        "{text}"
    );
    assert!(text.contains("selection drift: none\n"), "{text}");
    assert!(!status.failed(), "{text}");
}

#[test]
fn custom_reports_the_certificates_subject_and_expiry() {
    let hub = Hub::new();
    let cert = hub.root.join("operator.crt");
    let key = hub.root.join("operator.key");
    hub.put_cert(&cert, "ah.operator.example", (2026, 12, 2));
    // The selector checks that the key belongs to the certificate: generate a
    // matching pair instead of a stray key.
    let pair = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["hub.example.test".to_string()]).unwrap();
    params.distinguished_name.push(rcgen::DnType::CommonName, "ah.operator.example");
    params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    params.not_after = rcgen::date_time_ymd(2026, 12, 2);
    fs::write(&cert, params.self_signed(&pair).unwrap().pem()).unwrap();
    fs::write(&key, pair.serialize_pem()).unwrap();
    hub.select(&format!(
        "AH_TLS_CUSTOM_CERT_FILE={}\nAH_TLS_CUSTOM_KEY_FILE={}\n",
        cert.display(),
        key.display()
    ))
    .unwrap();
    hub.put_sqlite();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(text.contains("tls: custom\n"), "{text}");
    assert!(text.contains("CN=ah.operator.example"), "{text}");
    assert!(
        text.contains("tls certificate expires: 2026-12-02T00:00:00Z (in 9 days)\n"),
        "{text}"
    );
}

#[test]
fn an_expired_custom_certificate_says_so() {
    let hub = Hub::new();
    let cert = hub.root.join("operator.crt");
    let key = hub.root.join("operator.key");
    let pair = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["hub.example.test".to_string()]).unwrap();
    params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    params.not_after = rcgen::date_time_ymd(2026, 11, 1);
    fs::write(&cert, params.self_signed(&pair).unwrap().pem()).unwrap();
    fs::write(&key, pair.serialize_pem()).unwrap();
    hub.select(&format!(
        "AH_TLS_CUSTOM_CERT_FILE={}\nAH_TLS_CUSTOM_KEY_FILE={}\n",
        cert.display(),
        key.display()
    ))
    .unwrap();
    hub.put_sqlite();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(
        text.contains("tls certificate expires: 2026-11-01T00:00:00Z (EXPIRED 21 days ago)\n"),
        "{text}"
    );
}

#[test]
fn acme_before_the_first_certificate_says_none_was_issued() {
    let hub = Hub::new();
    hub.select("AH_PUBLIC_DOMAIN=ah.example.com\nAH_ACME_EMAIL=ops@example.com\n")
        .unwrap();
    hub.put_sqlite();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(text.contains("tls: acme\n"), "{text}");
    assert!(text.contains("tls domain: ah.example.com\n"), "{text}");
    assert!(
        text.contains("tls certificate: none issued yet (port 443 serves a placeholder)\n"),
        "{text}"
    );
    assert!(text.contains("acme: no run has finished yet\n"), "{text}");
}

#[test]
fn acme_failure_state_is_the_units_own_status_file() {
    let hub = Hub::new();
    hub.select("AH_PUBLIC_DOMAIN=ah.example.com\nAH_ACME_EMAIL=ops@example.com\n")
        .unwrap();
    hub.put_sqlite();
    fs::write(
        hub.root.join("run/acme-status"),
        "failed 2026-11-22T09:59:00Z issuing the certificate for ah.example.com at https://acme.test/dir failed\n",
    )
    .unwrap();
    let status = collect_sqlite(&hub).unwrap();
    let text = status.render();
    assert!(
        text.contains("acme: last run failed at 2026-11-22T09:59:00Z: issuing the certificate for ah.example.com at https://acme.test/dir failed\n"),
        "{text}"
    );
    // A failed issuance is not a selection failure (spec section 3).
    assert!(!status.failed(), "{text}");
}

#[test]
fn acme_with_a_certificate_reports_its_expiry_and_last_success() {
    let hub = Hub::new();
    hub.select("AH_PUBLIC_DOMAIN=ah.example.com\nAH_ACME_EMAIL=ops@example.com\n")
        .unwrap();
    hub.put_sqlite();
    hub.put_cert(
        &hub.state().join("acme/certificates/ah.example.com.crt"),
        "ah.example.com",
        (2027, 2, 20),
    );
    fs::write(
        hub.root.join("run/acme-status"),
        "ok 2026-11-22T09:00:00Z the certificate is current\n",
    )
    .unwrap();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(
        text.contains("tls certificate expires: 2027-02-20T00:00:00Z (in 89 days)\n"),
        "{text}"
    );
    assert!(
        text.contains("acme: last run ok at 2026-11-22T09:00:00Z: the certificate is current\n"),
        "{text}"
    );
}

#[test]
fn postgresql_is_probed_with_the_selectors_url_and_sqlite_is_not() {
    let hub = Hub::new();
    hub.select("AH_DATABASE_BACKEND=postgresql\n").unwrap();
    let asked = RefCell::new(Vec::new());
    let postgres = |url: &str| {
        asked.borrow_mut().push(url.to_string());
        Connectivity {
            ok: true,
            detail: "connected as ah over the local socket".into(),
        }
    };
    let status = collect(
        &hub.paths(),
        now(),
        &Probes {
            sqlite: &never_sqlite,
            postgres: &postgres,
        },
    )
    .unwrap();
    assert_eq!(*asked.borrow(), vec![PG_URL.to_string()]);
    let text = status.render();
    assert!(text.contains("database: postgresql\n"), "{text}");
    assert!(
        text.contains("database connectivity: ok (connected as ah over the local socket)\n"),
        "{text}"
    );
    assert!(!status.failed());
}

#[test]
fn a_database_that_does_not_answer_fails_the_status() {
    let hub = Hub::new();
    hub.select("AH_DATABASE_BACKEND=postgresql\n").unwrap();
    let postgres = |_: &str| Connectivity {
        ok: false,
        detail: "role ah does not exist".into(),
    };
    let status = collect(
        &hub.paths(),
        now(),
        &Probes {
            sqlite: &never_sqlite,
            postgres: &postgres,
        },
    )
    .unwrap();
    assert!(
        status
            .render()
            .contains("database connectivity: FAILED (role ah does not exist)\n")
    );
    assert!(status.failed());
}

#[test]
fn the_sqlite_probe_accepts_a_good_file_and_names_a_damaged_one() {
    let hub = Hub::new();
    let path = hub.put_sqlite();
    let good = probe_sqlite(&path);
    assert!(good.ok, "{good:?}");
    // Damage a page after the header: still "SQLite format 3", no longer sound.
    let mut bytes = fs::read(&path).unwrap();
    for byte in bytes.iter_mut().skip(100).take(2000) {
        *byte = 0xA5;
    }
    fs::write(&path, bytes).unwrap();
    let bad = probe_sqlite(&path);
    assert!(!bad.ok, "{bad:?}");
    let missing = probe_sqlite(&hub.state().join("db/absent.sqlite"));
    assert!(
        !missing.ok && missing.detail.contains("absent.sqlite"),
        "{missing:?}"
    );
}

#[test]
fn an_encrypted_sqlite_file_is_reported_as_unchecked_not_as_sound() {
    let hub = Hub::new();
    let db = hub.state().join("db");
    fs::create_dir_all(&db).unwrap();
    fs::write(db.join("daemon.sqlite"), vec![0x5Au8; 4096]).unwrap();
    let result = probe_sqlite(&db.join("daemon.sqlite"));
    assert!(
        result.ok && result.detail.contains("encrypted") && result.detail.contains("not checked"),
        "{result:?}"
    );
}

#[test]
fn a_refusal_prints_its_message_and_nothing_of_a_choice() {
    let hub = Hub::new();
    let refusal = hub.select("AH_TLS_MODE=acme\n").unwrap_err();
    let status = collect_sqlite(&hub).unwrap();
    assert_eq!(status.refusal.as_deref(), Some(refusal.as_str()));
    let text = status.render();
    assert!(text.starts_with("selection: refused\n"), "{text}");
    assert!(text.contains("AH_PUBLIC_DOMAIN"), "{text}");
    assert!(
        !text.contains("tls:") && !text.contains("database"),
        "{text}"
    );
    assert!(status.failed());
}

#[test]
fn a_changed_env_file_is_drift_with_the_keys_and_the_recorded_choice_in_force() {
    let hub = Hub::new();
    hub.select("").unwrap();
    hub.put_sqlite();
    ah_rest_server::tls_internal::ensure_internal_tls(
        &hub.state().join("identity/tls-internal"),
        &["10.0.0.5".to_string()],
    )
    .unwrap();
    // Edited after the first boot: another domain and a PostgreSQL request.
    fs::write(
        hub.env(),
        "AH_PUBLIC_DOMAIN=other.example.com\nAH_DATABASE_BACKEND=postgresql\n",
    )
    .unwrap();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(
        text.contains("tls: internal-ca\n") && text.contains("database: sqlite\n"),
        "{text}"
    );
    assert!(
        text.contains("selection drift: changed AH_DATABASE_BACKEND AH_PUBLIC_DOMAIN; the recorded choice stays in force\n"),
        "{text}"
    );
}

#[test]
fn an_env_file_that_became_invalid_is_drift_too() {
    let hub = Hub::new();
    hub.select("").unwrap();
    hub.put_sqlite();
    fs::write(hub.env(), "AH_NOT_A_KEY=1\n").unwrap();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(
        text.contains("selection drift: the launcher file is invalid now ("),
        "{text}"
    );
    assert!(
        text.contains("the recorded choice stays in force"),
        "{text}"
    );
}

#[test]
fn after_a_reset_a_stale_boot_drift_is_not_reported_as_a_recorded_choice() {
    // Found on the real image (milestone M6, REAL IMAGE BOOT, DECISION A): the
    // selection unit leaves its `drift` file in tmpfs, and `ah server hub-select
    // --reset` removes the record but not the tmpfs outputs. Status then printed
    // "selection: no record has been written" followed by "selection drift:
    // changed ...; the recorded choice stays in force", which contradicts itself:
    // there is no recorded choice any more to stay in force.
    let hub = Hub::new();
    hub.select("").unwrap();
    hub.put_sqlite();
    // A later boot with an edited file: the unit records the drift in tmpfs.
    hub.select("AH_PUBLIC_DOMAIN=other.example.com\nAH_TLS_MODE=internal-ca\n")
        .unwrap();
    assert!(hub.root.join("run/selection/drift").exists());
    // The operator's `hub-select --reset` removes the record only.
    fs::remove_file(hub.state().join("config/hub-selection.toml")).unwrap();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(
        text.contains("selection: no record has been written\n"),
        "{text}"
    );
    assert!(
        !text.contains("the recorded choice stays in force"),
        "{text}"
    );
}

#[test]
fn an_adopted_volume_names_its_source() {
    let hub = Hub::new();
    hub.put_sqlite();
    // A volume with hub state and no record, as an older image left it.
    let conn = rusqlite::Connection::open(hub.state().join("db/daemon.sqlite")).unwrap();
    conn.execute_batch("CREATE TABLE ah_schema_migrations (version INTEGER PRIMARY KEY, applied TEXT); INSERT INTO ah_schema_migrations VALUES (1, 'x');").unwrap();
    drop(conn);
    hub.select("").unwrap();
    let text = collect_sqlite(&hub).unwrap().render();
    assert!(
        text.contains(", from a volume adopted without a record\n"),
        "{text}"
    );
}

#[test]
fn json_carries_the_same_facts() {
    let hub = Hub::new();
    hub.select("").unwrap();
    hub.put_sqlite();
    let value = serde_json::to_value(collect_sqlite(&hub).unwrap()).unwrap();
    assert_eq!(value["tls_mode"], "internal-ca");
    assert_eq!(value["database"], "sqlite");
    assert_eq!(value["database_connectivity"]["ok"], true);
    assert_eq!(value["drift"], serde_json::Value::Null);
    assert_eq!(value["refusal"], serde_json::Value::Null);
}

#[test]
fn an_unreadable_record_is_said_not_guessed() {
    use std::os::unix::fs::PermissionsExt as _;
    if nix::unistd::geteuid().is_root() {
        return; // root reads any file; the appliance's `admin` is the case
    }
    let hub = Hub::new();
    hub.select("").unwrap();
    hub.put_sqlite();
    let record = hub.state().join("config/hub-selection.toml");
    fs::set_permissions(&record, fs::Permissions::from_mode(0o000)).unwrap();
    let status = collect_sqlite(&hub).unwrap();
    let text = status.render();
    // The tmpfs outputs still answer what was selected; the source needs the record.
    assert!(
        text.contains("tls: internal-ca\n") && text.contains("database: sqlite\n"),
        "{text}"
    );
    assert!(
        text.contains("selection: the record is not readable by this user; run with sudo\n"),
        "{text}"
    );
}
