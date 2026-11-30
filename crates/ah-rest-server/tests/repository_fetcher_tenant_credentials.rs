// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M2: a multi-tenant server's repository state fetcher fetches a
//! tenant's private repository with that tenant's own credential, and with
//! no other (`specs/Repository-State-Fetcher.md` § "Credentials",
//! "Per-tenant credentials"; decision (c) of 2026-11-26).
//!
//! The fetcher is the one a multi-tenant server builds
//! (`ah_rest_server::repository_fetcher::server_fetcher_parts`, the function
//! `start_repository_fetcher` uses): `NetworkOnly`, the operator's
//! `workspace-feed.fetch-allow`, and the server's repository credential store
//! (`<project-materializer-dir>/credentials/<org-id>/<reference>.json`). Two
//! organizations each keep a secret under the same reference name; each one's
//! enrolled repository names that reference. A loopback smart-HTTP server
//! (`common/git_http_server.rs`, Git's own `git http-backend` behind a
//! minimal front) demands a different password for each organization's
//! repository and records the `Authorization` header of every request.
//!
//! Checked, round by round (the requests each round caused are taken
//! between rounds, so each is attributed to one organization's remote):
//!
//! * each organization's repository is fetched and modelled, the request
//!   carrying that organization's credential and no other;
//! * organization A naming organization B's repository with A's own
//!   reference is `auth_required`: B's secret is never offered for it;
//! * a local `file://` URL and an SSH URL are never registered (no model
//!   row), whatever reference they name;
//! * a reference the store lacks is fetched anonymously and reported
//!   `auth_required`, naming the reference;
//! * no secret appears in any Git process's argv or environment (a
//!   recording wrapper around the real Git), in the mirrors, in the
//!   database file or in the log;
//! * host vetting still refuses a loopback repository that
//!   `workspace-feed.fetch-allow` does not admit, before any request, although
//!   the repository names a credential reference the store holds.
//!
//! # Stand-ins
//!
//! * The HTTP front (see its module documentation); past it, Git's own
//!   server.
//! * The fetcher's Git program is a shell wrapper that records each
//!   process's arguments and environment and then runs the real Git: the
//!   only way to observe what the fetcher hands its Git processes. Every
//!   other part of the fetcher is the server's own construction.
//!
//! Unix only: the credential broker is a Unix socket, the wrapper a shell
//! script, and the multi-tenant server runs on Linux.
#![cfg(unix)]
// The fixture HTTP server reports its own I/O errors on stderr, which
// `specs/Logging-Guidelines.md` permits in tests.
#![allow(clippy::disallowed_methods)]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/git_http_server.rs"]
mod git_http_server;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_local_db::{Database, PoolConfig, RemoteState};
use ah_repository_fetcher::remote::remote_key;
use ah_repository_fetcher::{
    EnrolledRepository, Exclusions, RepositoryFetcher, RoundReport, SetInputs,
};
use ah_rest_server::config::{DeploymentMode, ServerConfig};
use ah_rest_server::outbound_address::OutboundAllowList;
use ah_rest_server::repository_fetcher::server_fetcher_parts;
use base64::Engine as _;
use failure_log::FailureLog;
use git_http_server::{BasicAuth, GitHttpServer, ServerOptions, bare_repository, real_git};
use serial_test::serial;

const ORG_A: &str = "org-tenant-a";
const ORG_B: &str = "org-tenant-b";
/// The reference both organizations use, each for a secret of its own.
const REFERENCE: &str = "acme-git";
const USER_A: &str = "alice";
const SECRET_A: &str = "tenant-a-only-secret-7f3e";
const USER_B: &str = "bob";
const SECRET_B: &str = "tenant-b-only-secret-91c2";

fn basic(user: &str, secret: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{secret}"))
    )
}

/// Tracing output collected in memory, so the test can search the log.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Write `<base>/credentials/<org>/<reference>.json`, private as the store
/// requires (the operator's provisioning).
fn provision(base: &Path, org: &str, reference: &str, user: &str, secret: &str) {
    let dir = base.join("credentials").join(org);
    std::fs::create_dir_all(&dir).expect("credential dir");
    for level in [base.join("credentials"), dir.clone()] {
        std::fs::set_permissions(&level, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    let file = dir.join(format!("{reference}.json"));
    std::fs::write(
        &file,
        serde_json::json!({ "username": user, "secret": secret }).to_string(),
    )
    .expect("credential file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

/// A wrapper that records each Git process's arguments and environment,
/// then runs the real Git.
fn recording_git(dir: &Path) -> (PathBuf, PathBuf) {
    let records = dir.join("git-records");
    std::fs::create_dir_all(&records).expect("records");
    let wrapper = dir.join("recording-git");
    ah_test_process_tree::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > '{records}/args.'$$\n\
             env -0 > '{records}/env.'$$\nexec '{git}' \"$@\"\n",
            records = records.display(),
            git = real_git().display(),
        ),
    )
    .expect("wrapper");
    (wrapper, records)
}

/// Every byte of every regular file under `dir`.
fn all_bytes(dir: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => {
                    bytes.extend(std::fs::read(&path).unwrap_or_default());
                }
                _ => {}
            }
        }
    }
    bytes
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

fn remote_id(url: &str) -> String {
    remote_key(url, url, Path::new("/")).expect("remote key").0.remote_id()
}

/// Run one round and answer it, with the requests it caused.
async fn round(
    fetcher: &RepositoryFetcher,
    server: &GitHttpServer,
    org: &str,
    url: &str,
) -> (ah_local_db::RemoteRecord, Vec<git_http_server::SeenRequest>) {
    let id = remote_id(url);
    match fetcher.run_round(org, &id).await.expect("the round runs") {
        RoundReport::Recorded { .. } => {}
        RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
    }
    let record = fetcher.remote(org, &id).await.expect("model").expect("a model row");
    (record, server.take_requests())
}

fn authorizations(requests: &[git_http_server::SeenRequest]) -> Vec<String> {
    requests
        .iter()
        .filter_map(|(_, _, authorization)| authorization.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_tenants_private_remote_is_fetched_with_its_own_credential_only() {
    let mut log = FailureLog::new("repository-fetcher", "tenant_credentials");
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .finish();
    // Global, not per thread: the fetcher logs from the runtime's worker
    // and blocking threads, which a thread-local default would not see. The
    // test is alone in its binary.
    tracing::subscriber::set_global_default(subscriber).expect("the test's subscriber");

    let dir = tempfile::tempdir().expect("tempdir");
    let served = dir.path().join("served");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&served).expect("served");
    std::fs::create_dir_all(&scratch).expect("scratch");
    let tip_a = bare_repository(&served, &scratch, "private-a");
    let tip_b = bare_repository(&served, &scratch, "private-b");
    bare_repository(&served, &scratch, "private-c");
    let server = GitHttpServer::start(
        &served,
        ServerOptions {
            more_auth: vec![
                BasicAuth {
                    prefix: "/private-a.git/".into(),
                    user: USER_A.into(),
                    expected: basic(USER_A, SECRET_A),
                },
                BasicAuth {
                    prefix: "/private-b.git/".into(),
                    user: USER_B.into(),
                    expected: basic(USER_B, SECRET_B),
                },
                BasicAuth {
                    prefix: "/private-c.git/".into(),
                    user: USER_A.into(),
                    expected: basic(USER_A, SECRET_A),
                },
            ],
            ..ServerOptions::default()
        },
    )
    .expect("bind the test Git server");
    let (url_a, url_b, url_c) = (
        server.url("private-a"),
        server.url("private-b"),
        server.url("private-c"),
    );

    // The server: multi-tenant, a project materializer directory holding the
    // credential store, loopback allow-listed as an operator would an
    // internal forge.
    let base = dir.path().join("project-materializer");
    provision(&base, ORG_A, REFERENCE, USER_A, SECRET_A);
    provision(&base, ORG_B, REFERENCE, USER_B, SECRET_B);
    let database_path = dir.path().join("server.sqlite");
    let mut config = ServerConfig {
        database_path: database_path.display().to_string(),
        deployment_mode: DeploymentMode::MultiTenant,
        workspace_feed_fetch_allow: OutboundAllowList::parse(&["127.0.0.1"]).expect("allow"),
        ..ServerConfig::default()
    };
    config.execution.project_materializer_dir = Some(base.clone());
    let db = Arc::new(
        Database::open_sqlite_path(&database_path, &PoolConfig::default())
            .await
            .expect("database"),
    );
    let (wrapper, records) = recording_git(dir.path());
    let mut parts = server_fetcher_parts(&config)
        .expect("the server's fetcher configuration")
        .expect("a multi-tenant server runs the fetcher (RSF-M2)");
    parts.settings.git_program = wrapper.clone();
    parts.settings.probe_timeout = Duration::from_secs(30);
    let fetcher = Arc::new(RepositoryFetcher::new(
        Arc::clone(&db),
        parts.location,
        parts.settings,
    ));

    let file_url = format!("file://{}", served.join("private-a.git").display());
    // Its own path: a canonical form drops the scheme and the port, so the
    // same path over SSH would be the HTTP repository's remote.
    let ssh_url = "ssh://git@127.0.0.1/private-ssh.git";
    // The enrolled repositories, as the server's set source plans them: each
    // names a credential reference of its own organization, except one that
    // names none, and A also names B's repository.
    let enrolled = |org: &str, url: &str, credential: Option<&str>| EnrolledRepository {
        org_id: org.to_string(),
        workspace_id: format!("ws_{org}"),
        url: url.to_string(),
        credential: credential.map(str::to_string),
    };
    fetcher
        .compute_set(
            &SetInputs {
                enrolled: vec![
                    enrolled(ORG_A, &url_a, Some(REFERENCE)),
                    enrolled(ORG_B, &url_b, Some(REFERENCE)),
                    enrolled(ORG_A, &url_b, Some(REFERENCE)),
                    enrolled(ORG_A, &url_c, Some("missing-ref")),
                    enrolled(ORG_B, &url_a, None),
                    // Not anonymous network URLs: the server's own files
                    // and an SSH host, never fetched, so never registered.
                    enrolled(ORG_A, &file_url, Some(REFERENCE)),
                    enrolled(ORG_A, ssh_url, Some(REFERENCE)),
                ],
                ..SetInputs::default()
            },
            &Exclusions::default(),
            Duration::from_secs(3600),
        )
        .await
        .expect("the set");

    for url in [file_url.as_str(), ssh_url] {
        assert!(
            fetcher.remote(ORG_A, &remote_id(url)).await.expect("model").is_none(),
            "{url} is not registered by a multi-tenant fetcher"
        );
    }

    // 1. A's repository, with A's credential only.
    let (record, requests) = round(&fetcher, &server, ORG_A, &url_a).await;
    log.record(format_args!("A/a: {record:?}\n{requests:#?}"));
    assert_eq!(
        record.state,
        RemoteState::Ok,
        "A's repository is fetched: {record:?}"
    );
    assert_eq!(
        fetcher.branches(ORG_A, &remote_id(&url_a)).await.expect("branches").get("main"),
        Some(&tip_a),
        "and modelled"
    );
    let sent = authorizations(&requests);
    assert!(
        sent.contains(&basic(USER_A, SECRET_A)),
        "A's credential was sent: {sent:?}"
    );
    assert!(
        sent.iter().all(|value| value == &basic(USER_A, SECRET_A)),
        "only A's credential was sent: {sent:?}"
    );

    // 2. B's repository, with B's credential only.
    let (record, requests) = round(&fetcher, &server, ORG_B, &url_b).await;
    log.record(format_args!("B/b: {record:?}\n{requests:#?}"));
    assert_eq!(
        record.state,
        RemoteState::Ok,
        "B's repository is fetched: {record:?}"
    );
    assert_eq!(
        fetcher.branches(ORG_B, &remote_id(&url_b)).await.expect("branches").get("main"),
        Some(&tip_b)
    );
    let sent = authorizations(&requests);
    assert!(sent.contains(&basic(USER_B, SECRET_B)), "{sent:?}");
    assert!(
        sent.iter().all(|value| value == &basic(USER_B, SECRET_B)),
        "only B's credential was sent: {sent:?}"
    );

    // 3. A names B's repository: A's own reference is all it gets, which B's
    //    repository refuses; B's secret is never offered.
    let (record, requests) = round(&fetcher, &server, ORG_A, &url_b).await;
    log.record(format_args!("A/b: {record:?}\n{requests:#?}"));
    assert_eq!(record.state, RemoteState::AuthRequired, "{record:?}");
    let sent = authorizations(&requests);
    assert!(
        !requests.is_empty(),
        "A's round did ask B's repository: {requests:?}"
    );
    assert!(
        !sent.contains(&basic(USER_B, SECRET_B)),
        "B's secret was offered for A's remote: {sent:?}"
    );
    assert!(
        fetcher.branches(ORG_A, &remote_id(&url_b)).await.expect("branches").is_empty(),
        "nothing of B's repository is modelled for A"
    );

    // 4. A reference the store lacks: fetched anonymously, `auth_required`
    //    naming the reference.
    let (record, requests) = round(&fetcher, &server, ORG_A, &url_c).await;
    log.record(format_args!("A/c: {record:?}\n{requests:#?}"));
    assert_eq!(record.state, RemoteState::AuthRequired, "{record:?}");
    let error = record.last_error.clone().unwrap_or_default();
    assert!(
        error.contains("missing-ref"),
        "the reference is named: {error}"
    );
    assert!(
        authorizations(&requests).is_empty(),
        "a missing reference is fetched anonymously: {requests:?}"
    );

    // 5. No reference at all: anonymous, as before RSF-M2.
    let (record, requests) = round(&fetcher, &server, ORG_B, &url_a).await;
    log.record(format_args!("B/a: {record:?}\n{requests:#?}"));
    assert_eq!(record.state, RemoteState::AuthRequired, "{record:?}");
    assert!(authorizations(&requests).is_empty(), "{requests:?}");

    // No secret in any Git process's argv or environment.
    let mut processes = 0;
    for entry in std::fs::read_dir(&records).expect("records").filter_map(Result::ok) {
        processes += 1;
        let bytes = std::fs::read(entry.path()).expect("record");
        for secret in [SECRET_A, SECRET_B] {
            assert!(
                !contains(&bytes, secret),
                "a secret reached {}",
                entry.path().display()
            );
        }
        let encoded_a = basic(USER_A, SECRET_A);
        let encoded_b = basic(USER_B, SECRET_B);
        for encoded in [&encoded_a, &encoded_b] {
            let token = encoded.trim_start_matches("Basic ");
            assert!(
                !contains(&bytes, token),
                "an encoded secret reached {}",
                entry.path().display()
            );
        }
    }
    assert!(processes > 0, "vacuity: the wrapper recorded the rounds");
    // Nor in the mirrors, the database or the log.
    let fetcher_dir = dir.path().join("repository-fetcher");
    let mirror_bytes = all_bytes(&fetcher_dir);
    assert!(!mirror_bytes.is_empty(), "vacuity: the mirrors exist");
    let db_bytes: Vec<u8> = ["server.sqlite", "server.sqlite-wal"]
        .iter()
        .flat_map(|name| std::fs::read(dir.path().join(name)).unwrap_or_default())
        .collect();
    let log_text = String::from_utf8_lossy(&captured.0.lock().expect("log")).into_owned();
    log.record(format_args!("log:\n{log_text}"));
    assert!(
        log_text.contains("repository fetcher") && log_text.contains("missing-ref"),
        "vacuity: the log captured the fetcher's own lines, from its worker threads"
    );
    for secret in [SECRET_A, SECRET_B] {
        assert!(!contains(&mirror_bytes, secret), "a secret is in a mirror");
        assert!(!contains(&db_bytes, secret), "a secret is in the database");
        assert!(!log_text.contains(secret), "a secret is in the log");
    }

    // Host vetting still applies: without the allow-list, A's repository (a
    // loopback address) is refused before any request is sent.
    config.workspace_feed_fetch_allow = OutboundAllowList::none();
    let mut parts = server_fetcher_parts(&config)
        .expect("configuration")
        .expect("a multi-tenant fetcher");
    parts.settings.git_program = wrapper;
    let vetted = RepositoryFetcher::new(Arc::clone(&db), parts.location, parts.settings);
    vetted
        .compute_set(
            &SetInputs {
                enrolled: vec![enrolled(ORG_A, &url_a, Some(REFERENCE))],
                ..SetInputs::default()
            },
            &Exclusions::default(),
            Duration::from_secs(3600),
        )
        .await
        .expect("the set");
    let (record, requests) = round(&vetted, &server, ORG_A, &url_a).await;
    log.record(format_args!("vetted A/a: {record:?}\n{requests:#?}"));
    assert_ne!(record.state, RemoteState::Ok, "{record:?}");
    let error = record.last_error.clone().unwrap_or_default();
    assert!(
        error.contains("globally routable") && error.contains("workspace-feed.fetch-allow"),
        "{error}"
    );
    assert!(
        requests.is_empty(),
        "a refused host was reached: {requests:?}"
    );
    // The isolated homes and broker sockets of every round are gone.
    let leftovers: Vec<_> = std::fs::read_dir(fetcher_dir.join(".scratch"))
        .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}
