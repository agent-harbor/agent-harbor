// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's cloud-session registry routes
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)";
//! milestone CLD-M2 of `milestones/2026-11-19-Cloud-Sessions.milestones.org`,
//! test `registry_merge_rules`).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database, with an operator API key so the routes take the
//! server's normal authentication) is served on loopback TCP and driven with
//! plain HTTP. The rows are read back through a second, independently opened
//! database handle on the same file, so nothing but the table can answer. The
//! same scenario is run through `ah_local_db::CloudSessionStore` on a second,
//! separate database (the CLI's local copy), and the two must agree record
//! for record and refusal for refusal: the hub and the local store apply one
//! merge rule.
//!
//! # Mocks
//!
//! None. No cloud API is contacted: the records are invented fixtures.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::time::Duration;

use ah_domain_types::cloud_session::{
    CloudSessionFilter, CloudSessionRecord, CloudSessionState, CloudSessionsExchange,
};
use ah_local_db::{CloudSessionStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use reqwest::{StatusCode, header};
use tokio::task::JoinHandle;

use failure_log::FailureLog;

const API_KEY: &str = "cld-m2-invented-operator-api-key";

struct RunningServer {
    base: String,
    /// A second, independent handle on the server's database file.
    reader: Database,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    async fn start() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let database_path = temp.path().join("hub.sqlite");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: database_path.to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            api_key: Some(API_KEY.to_string()),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("dependencies");
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let http = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !http
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the server did not become healthy"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let reader = Database::open_sqlite_path(&database_path, &PoolConfig::default())
            .await
            .expect("open the reader's connection");
        Self {
            base,
            reader,
            handle,
            _temp: temp,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/cloud-sessions{path}", self.base)
    }

    async fn post(&self, records: &[CloudSessionRecord]) -> (StatusCode, String) {
        let response = reqwest::Client::new()
            .post(self.url(""))
            .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
            .json(&CloudSessionsExchange {
                records: records.to_vec(),
                ..CloudSessionsExchange::default()
            })
            .send()
            .await
            .expect("post cloud sessions");
        let status = response.status();
        (status, response.text().await.expect("body"))
    }

    async fn get(&self, path_and_query: &str) -> (StatusCode, String) {
        let response = reqwest::Client::new()
            .get(self.url(path_and_query))
            .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
            .send()
            .await
            .expect("get cloud sessions");
        let status = response.status();
        (status, response.text().await.expect("body"))
    }

    /// Every row, read through the second handle.
    async fn rows(&self) -> Vec<CloudSessionRecord> {
        CloudSessionStore::new(self.reader.pool())
            .list(DEFAULT_TENANT_ID, &CloudSessionFilter::default())
            .await
            .expect("read the hub's rows")
            .into_iter()
            .map(|stored| stored.record)
            .collect()
    }
}

fn record(session_id: &str) -> CloudSessionRecord {
    CloudSessionRecord {
        session_id: session_id.to_string(),
        url: format!("https://claude.ai/code/{session_id}"),
        state: CloudSessionState::Running,
        worker_status: "running".to_string(),
        title: "Fix the flaky test".to_string(),
        observed_at_ms: 1_000,
        ..CloudSessionRecord::default()
    }
}

/// One step of the scenario: a batch, and whether it is accepted.
struct Step {
    what: &'static str,
    batch: Vec<CloudSessionRecord>,
    /// The field a refusal names (`None`: accepted).
    refused_field: Option<&'static str>,
}

/// The scenario both stores run: set-once launch facts, a conflict refused
/// whole, observed facts by `(last_event_seq, observed_at_ms)`, and the
/// branches union.
fn scenario() -> Vec<Step> {
    let launched = CloudSessionRecord {
        account: "work".to_string(),
        batch_id: "batch-1".to_string(),
        task_key: "ISSUE-7".to_string(),
        launch_host: "exec-a".to_string(),
        repo: "org/app".to_string(),
        revision: "abc123".to_string(),
        ..record("session_01launch")
    };
    // A later read from a device that knows none of the launch facts.
    let observed = CloudSessionRecord {
        state: CloudSessionState::Idle,
        worker_status: "idle".to_string(),
        branches: vec!["claude/fix-b".to_string()],
        last_event_seq: Some(12),
        last_event_at_ms: Some(1_500),
        observed_at_ms: 2_000,
        ..record("session_01launch")
    };
    // An older read (lower sequence) arriving late, with another branch.
    let stale = CloudSessionRecord {
        state: CloudSessionState::Running,
        branches: vec!["claude/fix-a".to_string()],
        last_event_seq: Some(3),
        observed_at_ms: 9_000,
        ..record("session_01launch")
    };
    // The same sequence, read later: the read time decides.
    let reread = CloudSessionRecord {
        state: CloudSessionState::Finished,
        worker_status: "idle".to_string(),
        last_event_seq: Some(12),
        observed_at_ms: 2_500,
        ..record("session_01launch")
    };
    // A different repository for the same session: a conflict. It travels
    // with a valid new session, which the refusal must not store either.
    let conflicting = CloudSessionRecord {
        repo: "org/other".to_string(),
        last_event_seq: Some(20),
        observed_at_ms: 3_000,
        ..record("session_01launch")
    };
    let bystander = CloudSessionRecord {
        account: "home".to_string(),
        batch_id: "batch-2".to_string(),
        ..record("cse_02bystander")
    };
    let invalid = CloudSessionRecord {
        title: "two\nlines".to_string(),
        ..record("session_03invalid")
    };
    vec![
        Step {
            what: "launch",
            batch: vec![launched],
            refused_field: None,
        },
        Step {
            what: "observed without launch facts",
            batch: vec![observed],
            refused_field: None,
        },
        Step {
            what: "a stale read",
            batch: vec![stale],
            refused_field: None,
        },
        Step {
            what: "the same sequence, read later",
            batch: vec![reread],
            refused_field: None,
        },
        Step {
            what: "a conflict with a bystander",
            batch: vec![bystander.clone(), conflicting],
            refused_field: Some("repo"),
        },
        Step {
            what: "an invalid record",
            batch: vec![invalid],
            refused_field: Some("title"),
        },
        Step {
            what: "the bystander alone",
            batch: vec![bystander],
            refused_field: None,
        },
    ]
}

/// The milestone test (CLD-M2, `registry_merge_rules`): the hub's
/// `/api/v1/cloud-sessions` routes and the CLI's local store apply the same
/// merge rule. Each step of [`scenario`] is posted to the real hub and
/// merged into a separate local database; after every step both hold the
/// same records, and a refusal is a refusal in both, naming the same field
/// (a `400` on the hub) and storing nothing of its batch.
#[tokio::test]
#[serial_test::parallel(env)]
async fn registry_merge_rules() {
    let mut log = FailureLog::new("cloud_sessions_api", "registry_merge_rules");
    let hub = RunningServer::start().await;
    let local_dir = tempfile::tempdir().expect("tempdir");
    let local_db =
        Database::open_sqlite_path(&local_dir.path().join("state.db"), &PoolConfig::default())
            .await
            .expect("open the local database");
    let local = CloudSessionStore::new(local_db.pool());

    for (index, step) in scenario().into_iter().enumerate() {
        let before = hub.rows().await;
        let (status, body) = hub.post(&step.batch).await;
        log.record(format_args!(
            "step {index} ({}): {status} {body}",
            step.what
        ));
        let local_answer = local.exchange(DEFAULT_TENANT_ID, &step.batch, 10 + index as i64).await;
        match step.refused_field {
            None => {
                assert_eq!(status, StatusCode::OK, "{}: {body}", step.what);
                let answer: CloudSessionsExchange = serde_json::from_str(&body).expect("answer");
                let local_answer = local_answer.expect("the local store accepts it");
                assert_eq!(
                    answer.records, local_answer,
                    "{}: the same merge",
                    step.what
                );
            }
            Some(field) => {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{}: {body}", step.what);
                assert!(
                    body.contains(field),
                    "{}: the refusal names {field}: {body}",
                    step.what
                );
                let session = &step.batch.last().expect("a record").session_id;
                assert!(body.contains(session.as_str()), "and the session: {body}");
                let error = local_answer.expect_err("the local store refuses it too");
                log.record(format_args!("local refusal: {error}"));
                assert!(error.to_string().contains(field), "{error}");
                assert_eq!(hub.rows().await, before, "{}: nothing stored", step.what);
            }
        }
        let local_rows: Vec<CloudSessionRecord> = local
            .list(DEFAULT_TENANT_ID, &CloudSessionFilter::default())
            .await
            .expect("local rows")
            .into_iter()
            .map(|stored| stored.record)
            .collect();
        assert_eq!(
            hub.rows().await,
            local_rows,
            "after {}: both stores agree",
            step.what
        );
    }

    // The merged record: launch facts set once (none lost to the reads that
    // lacked them, none replaced by the conflict), the observed facts of the
    // highest (last_event_seq, observed_at_ms), and the union of the branches.
    let (status, body) = hub.get("/session_01launch").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let merged: CloudSessionRecord = serde_json::from_str(&body).expect("record");
    log.record(format_args!("merged: {merged:?}"));
    assert_eq!(merged.account, "work");
    assert_eq!(merged.repo, "org/app", "the conflict replaced nothing");
    assert_eq!(merged.revision, "abc123");
    assert_eq!(merged.launch_host, "exec-a");
    assert_eq!(
        merged.state,
        CloudSessionState::Finished,
        "seq 12 read at 2500 wins"
    );
    assert_eq!(merged.last_event_seq, Some(12));
    assert_eq!(merged.observed_at_ms, 2_500);
    assert_eq!(merged.branches, ["claude/fix-a", "claude/fix-b"]);
    assert_eq!(
        merged.last_event_at_ms, None,
        "observed facts come whole from the winner"
    );

    // 404 for an absent session, 400 for a malformed id.
    let (status, _) = hub.get("/session_absent").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = hub.get("/not-a-session").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Filters.
    let listed = |body: String| -> Vec<String> {
        serde_json::from_str::<CloudSessionsExchange>(&body)
            .expect("listing")
            .records
            .into_iter()
            .map(|record| record.session_id)
            .collect()
    };
    let (status, body) = hub.get("").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(listed(body), ["cse_02bystander", "session_01launch"]);
    let (_, body) = hub.get("?account=home").await;
    assert_eq!(listed(body), ["cse_02bystander"]);
    let (_, body) = hub.get("?batch_id=batch-1").await;
    assert_eq!(listed(body), ["session_01launch"]);
    let (_, body) = hub.get("?state=finished").await;
    assert_eq!(listed(body), ["session_01launch"]);
    let (_, body) = hub.get("?state=running&account=home").await;
    assert_eq!(listed(body), ["cse_02bystander"]);
    let (status, _) = hub.get("?state=sleeping").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unknown state is refused"
    );

    // More than 500 records are refused whole.
    let many: Vec<CloudSessionRecord> =
        (0..501).map(|n| record(&format!("session_bulk{n}"))).collect();
    let (status, body) = hub.post(&many).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // The server's normal authentication.
    let unauthenticated = reqwest::Client::new()
        .get(hub.url(""))
        .send()
        .await
        .expect("unauthenticated get");
    log.record(format_args!(
        "unauthenticated: {}",
        unauthenticated.status()
    ));
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let unauthenticated_one = reqwest::Client::new()
        .get(hub.url("/session_01launch"))
        .send()
        .await
        .expect("unauthenticated get of one record");
    assert_eq!(unauthenticated_one.status(), StatusCode::UNAUTHORIZED);
    let rows_before = hub.rows().await;
    let unauthenticated_post = reqwest::Client::new()
        .post(hub.url(""))
        .json(&CloudSessionsExchange {
            records: vec![record("session_04intruder")],
            ..CloudSessionsExchange::default()
        })
        .send()
        .await
        .expect("unauthenticated post");
    log.record(format_args!(
        "unauthenticated post: {}",
        unauthenticated_post.status()
    ));
    assert_eq!(unauthenticated_post.status(), StatusCode::UNAUTHORIZED);
    let wrong_key = reqwest::Client::new()
        .post(hub.url(""))
        .header(header::AUTHORIZATION, "ApiKey not-the-operator-key")
        .json(&CloudSessionsExchange {
            records: vec![record("session_04intruder")],
            ..CloudSessionsExchange::default()
        })
        .send()
        .await
        .expect("post with a wrong key");
    assert_eq!(wrong_key.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        hub.rows().await,
        rows_before,
        "nothing stored without authentication"
    );
}

/// CLD-M3 (spec § "Records in the registry"): the same route carries the
/// launcher's preflight records and usage readings. `POST` merges them by
/// their rule (the newer copy wins, whichever arrives first) and answers the
/// merged copies; `GET` answers them, filtered by `account`; an invalid
/// account record refuses the whole batch, session records included.
#[tokio::test]
async fn account_records_travel_with_the_session_records() {
    use ah_domain_types::cloud_account::{
        CloudAccountUsageRecord, CloudCheckStatus, CloudPreflightCheck, CloudPreflightRecord,
        CloudUsageWindow,
    };
    let mut log = FailureLog::new(
        "cloud_sessions_api",
        "account_records_travel_with_the_session_records",
    );
    let hub = RunningServer::start().await;
    let reading = |account: &str, at: i64, utilization: f64| CloudAccountUsageRecord {
        account: account.into(),
        host: "host-1".into(),
        observed_at_ms: at,
        source: "session:session_01".into(),
        five_hour: None,
        seven_day: Some(CloudUsageWindow {
            utilization,
            resets_at_ms: Some(9_000),
            status: "allowed".into(),
        }),
    };
    let preflight = CloudPreflightRecord {
        account: "acct-a".into(),
        host: "host-1".into(),
        checked_at_ms: 10,
        passed: false,
        failed_check: "github".into(),
        repos: vec!["github.com/o/r".into()],
        batch_size: 1,
        session_share: 0.003,
        session_share_source: "configured".into(),
        checks: vec![CloudPreflightCheck {
            name: "github".into(),
            status: CloudCheckStatus::Failed,
            detail: "no GitHub connection".into(),
        }],
    };
    let post = |exchange: CloudSessionsExchange| {
        let url = hub.url("");
        async move {
            let response = reqwest::Client::new()
                .post(url)
                .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
                .json(&exchange)
                .send()
                .await
                .expect("post");
            let status = response.status();
            (status, response.text().await.expect("body"))
        }
    };
    let (status, body) = post(CloudSessionsExchange {
        preflights: vec![preflight.clone()],
        usage: vec![reading("acct-a", 30, 0.4), reading("acct-b", 5, 0.1)],
        ..CloudSessionsExchange::default()
    })
    .await;
    log.record(format_args!("first post: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: CloudSessionsExchange = serde_json::from_str(&body).expect("answer");
    assert_eq!(answer.preflights, vec![preflight.clone()]);
    // An older reading loses: the answer is the hub's newer copy.
    let (status, body) = post(CloudSessionsExchange {
        usage: vec![reading("acct-a", 20, 0.9)],
        ..CloudSessionsExchange::default()
    })
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: CloudSessionsExchange = serde_json::from_str(&body).expect("answer");
    assert_eq!(answer.usage, vec![reading("acct-a", 30, 0.4)]);
    // GET filters by account.
    let (status, body) = hub.get("?account=acct-a").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed: CloudSessionsExchange = serde_json::from_str(&body).expect("listing");
    assert_eq!(listed.preflights, vec![preflight.clone()]);
    assert_eq!(listed.usage, vec![reading("acct-a", 30, 0.4)]);
    // An invalid account record refuses the batch: its session is not stored.
    let mut bad = preflight.clone();
    bad.checks[0].detail = "sk-ant-oat01-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();
    let (status, body) = post(CloudSessionsExchange {
        records: vec![record("session_05withbad")],
        preflights: vec![bad],
        ..CloudSessionsExchange::default()
    })
    .await;
    log.record(format_args!("bad post: {status} {body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.contains("checks.detail") && !body.contains("sk-ant"),
        "{body}"
    );
    assert!(hub.rows().await.iter().all(|r| r.session_id != "session_05withbad"));
}
