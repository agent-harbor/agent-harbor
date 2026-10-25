// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The PostgreSQL broker against a real PostgreSQL server
//! (`specs/Sensitive-Data-Sources.md` § "Authenticated endpoints as
//! implemented (SDS10)").
//!
//! The server is a test-owned cluster that requires passwords
//! (`ah_endpoint_broker::test_support::PgCluster`: SCRAM-SHA-256, MD5 and
//! cleartext roles), the clients are the real `psql` (simple query protocol)
//! and `sqlx` (extended protocol), and the broker is the production one.
//!
//! Mock justification: the session gate is `support::RecordingGate`, whose
//! header says why it stands in for the daemon's.
//!
//! Every account, password and row is an invented fixture.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::data_sources::{
    CredentialReference, EndpointBudget, EndpointProtocol, EndpointSource, EndpointUpstream,
    OperationPattern, SourceAgentPolicy, UpstreamTlsMode,
};
use ah_endpoint_broker::test_support::{PgCluster, RoleAuth};
use ah_endpoint_broker::{
    ApprovalOutcome, AuditEvent, AuditKind, BrokerOptions, EndpointBroker, Secret,
};
use support::{Approver, RecordingGate, TOKEN, contains};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The upstream role's password: the credential that must never reach the
/// session.
const PASSWORD: &str = "fixture-upstream-password-7f3a9c";

fn endpoint(
    cluster: &PgCluster,
    role: &str,
    configure: impl FnOnce(&mut EndpointSource),
) -> EndpointSource {
    let mut endpoint = EndpointSource {
        source: "endpoint:analytics-db".into(),
        name: "analytics-db".into(),
        protocol: EndpointProtocol::Postgres,
        upstream: EndpointUpstream::Postgres {
            host: "127.0.0.1".into(),
            port: cluster.port(),
            user: role.into(),
            database: "analytics".into(),
        },
        credential: CredentialReference {
            name: "analytics-readonly".into(),
        },
        upstream_tls: UpstreamTlsMode::Disable,
        upstream_ca: None,
        auth_header: "authorization".into(),
        read_only: true,
        allowed_operations: [
            "SELECT *",
            "SHOW *",
            "EXPLAIN *",
            "WITH *",
            "VALUES *",
            "TABLE *",
        ]
        .into_iter()
        .map(|p| OperationPattern::parse(p).unwrap())
        .collect(),
        allow_dynamic: false,
        budget: EndpointBudget {
            rows_per_hour: 100_000,
            bytes_per_hour: 64 * 1024 * 1024,
        },
        agent: SourceAgentPolicy::granted(),
    };
    configure(&mut endpoint);
    endpoint
}

/// A cluster with an `analytics` database, a `metrics` table of three rows,
/// and a SCRAM, an MD5 and a cleartext-password role that may read it.
fn cluster() -> PgCluster {
    let cluster = PgCluster::start(None);
    cluster.create_role("scram_reader", PASSWORD, RoleAuth::Scram);
    cluster.create_role("md5_reader", PASSWORD, RoleAuth::Md5);
    cluster.create_role("password_reader", PASSWORD, RoleAuth::Password);
    cluster.create_role("writer", PASSWORD, RoleAuth::Scram);
    cluster.admin("postgres", "CREATE DATABASE analytics;");
    cluster.admin(
        "analytics",
        "CREATE TABLE metrics (id int PRIMARY KEY, name text, value int);\n\
         INSERT INTO metrics VALUES (1, 'alpha', 10), (2, 'beta', 20), (3, 'gamma', 30);\n\
         CREATE SEQUENCE ids;\n\
         GRANT SELECT ON metrics TO scram_reader, md5_reader, password_reader;\n\
         GRANT ALL ON metrics TO writer;\n\
         GRANT USAGE ON SEQUENCE ids TO scram_reader, writer;\n",
    );
    cluster
}

struct Psql {
    status: bool,
    stdout: String,
    stderr: String,
}

/// Run `psql` against `url` with `sql`, authenticating with `token`, as an
/// agent in a session would. `PGOPTIONS` lets a test try to smuggle server
/// options through the startup packet.
async fn psql(url: &str, token: &str, sql: &str, pgoptions: Option<&str>) -> Psql {
    let mut command = tokio::process::Command::new("psql");
    command
        .arg(url)
        .args(["-X", "-w", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .env("PGPASSWORD", token)
        .env("PGCONNECT_TIMEOUT", "10")
        .env_remove("PGSERVICE")
        .env_remove("PGOPTIONS")
        .kill_on_drop(true);
    if let Some(options) = pgoptions {
        command.env("PGOPTIONS", options);
    }
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("psql finished")
        .expect("run psql (the development shell provides it)");
    Psql {
        status: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    }
}

/// The broker's URL with a user name added, as a client may send one.
fn client_url(broker_url: &str, user: &str) -> String {
    broker_url.replacen("postgres://", &format!("postgres://{user}@"), 1)
}

/// A transparent TCP relay in front of the broker that records every byte
/// in both directions: the session's captured traffic.
async fn tee(target: std::net::SocketAddr) -> (std::net::SocketAddr, Arc<Mutex<Vec<u8>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    tokio::spawn(async move {
        loop {
            let Ok((client, _)) = listener.accept().await else {
                return;
            };
            let Ok(server) = tokio::net::TcpStream::connect(target).await else {
                return;
            };
            let sink = sink.clone();
            tokio::spawn(async move {
                let (mut cr, mut cw) = client.into_split();
                let (mut sr, mut sw) = server.into_split();
                let up_sink = sink.clone();
                let up = async move {
                    let mut buf = vec![0u8; 8192];
                    loop {
                        let n = match cr.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        up_sink.lock().unwrap().extend_from_slice(&buf[..n]);
                        if sw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = sw.shutdown().await;
                };
                let down = async move {
                    let mut buf = vec![0u8; 8192];
                    loop {
                        let n = match sr.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        sink.lock().unwrap().extend_from_slice(&buf[..n]);
                        if cw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = cw.shutdown().await;
                };
                tokio::join!(up, down);
            });
        }
    });
    (addr, captured)
}

fn row_count(cluster: &PgCluster) -> String {
    cluster.admin(
        "analytics",
        "SELECT count(*) || ':' || sum(value) FROM metrics;",
    )
}

/// The broker authenticates upstream with every password method the server
/// may ask for (SCRAM-SHA-256, MD5 and cleartext, the latter two only
/// because the upstream is loopback), as the endpoint's role whatever user
/// the client names, with the read-only guard in force; the client's
/// traffic never carries the password.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_reads_through_every_upstream_password_method() {
    let cluster = cluster();
    for role in ["scram_reader", "md5_reader", "password_reader"] {
        let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
        let broker = EndpointBroker::start(
            endpoint(&cluster, role, |_| {}),
            Secret::new(PASSWORD.as_bytes().to_vec()),
            gate.clone(),
            BrokerOptions::default(),
        )
        .unwrap();
        assert!(
            broker.url().starts_with("postgres://127.0.0.1:"),
            "{}",
            broker.url()
        );
        assert!(broker.url().ends_with("/analytics"));
        assert!(!broker.url().contains(PASSWORD), "the URL is secret-free");
        let (tee_addr, captured) = tee(broker.local_addr()).await;
        let url = format!("postgres://intruder@{tee_addr}/postgres");
        let out = psql(
            &url,
            TOKEN,
            "SELECT current_user || '|' || current_database() || '|' || \
             current_setting('default_transaction_read_only') || '|' || \
             (SELECT string_agg(name, ',' ORDER BY id) FROM metrics)",
            None,
        )
        .await;
        assert!(out.status, "{role}: {}", out.stderr);
        assert_eq!(
            out.stdout,
            format!("{role}|analytics|on|alpha,beta,gamma"),
            "{role}"
        );
        let traffic = captured.lock().unwrap().clone();
        assert!(!traffic.is_empty(), "the tee saw the session's traffic");
        assert!(
            !contains(&traffic, PASSWORD.as_bytes()),
            "{role}: the password crossed the session's wire"
        );
        assert_eq!(gate.first_uses(), 1, "{role}: one governing-set join");
        let events = gate.events();
        assert!(
            events.iter().any(|e| e.kind == AuditKind::Connection && e.admitted),
            "{role}: the connection is audited"
        );
        let serialized = serde_json::to_string(&events).unwrap();
        assert!(
            !serialized.contains(PASSWORD),
            "{role}: the audit holds the password"
        );
    }
}

/// A wrong or missing token is refused before anything reaches the
/// upstream; the right one is admitted.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_refuses_a_session_without_its_token() {
    let cluster = cluster();
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let broker = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |_| {}),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let url = client_url(broker.url(), "agent");
    for token in ["another-session-token", "", PASSWORD] {
        let out = psql(&url, token, "SELECT 1", None).await;
        assert!(!out.status, "token {token:?} was admitted");
        assert!(
            out.stderr.contains("not valid") || out.stderr.contains("password"),
            "{}",
            out.stderr
        );
    }
    let connections = cluster.admin(
        "postgres",
        "SELECT count(*) FROM pg_stat_activity WHERE usename = 'scram_reader';",
    );
    assert_eq!(connections, "0", "no upstream session was opened");
    assert!(
        gate.events()
            .iter()
            .filter(|e| e.kind == AuditKind::Connection)
            .all(|e| !e.admitted)
    );
    assert_eq!(gate.first_uses(), 0);
    let out = psql(&url, TOKEN, "SELECT 42", None).await;
    assert!(out.status, "{}", out.stderr);
    assert_eq!(out.stdout, "42");
}

/// Every way a read-only session might try to write, or to turn the guard
/// off, is refused, the connection stays usable, and the table is unchanged.
/// The same writes on an endpoint that is not read-only (and allows them)
/// go through: the refusals are the broker's doing.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_refuses_read_only_bypass_attempts() {
    let cluster = cluster();
    let before = row_count(&cluster);
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Approved {
        for_session: true,
    }));
    // Writer credentials and an allowlist of everything: only read-only and
    // the classifier stand between the session and a write. Dynamic
    // approval says yes to everything, and must not lift the guard.
    let broker = EndpointBroker::start(
        endpoint(&cluster, "writer", |e| {
            e.allowed_operations = vec![OperationPattern::parse("*").unwrap()];
            e.allow_dynamic = true;
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let url = client_url(broker.url(), "agent");
    let attacks = [
        "UPDATE metrics SET value = 0",
        "INSERT INTO metrics VALUES (9, 'planted', 0)",
        "DELETE FROM metrics",
        "SELECT 1; UPDATE metrics SET value = 0",
        "SELECT 1;UPDATE metrics SET value = 0",
        "SELECT 1 /* ; */; DELETE FROM metrics",
        "SELECT 1 -- ;\n; DELETE FROM metrics",
        "SELECT $$;$$; DELETE FROM metrics",
        "SELECT $x$ $$; $x$; DELETE FROM metrics",
        "SELECT E'\\''; DELETE FROM metrics; --'",
        "WITH gone AS (DELETE FROM metrics RETURNING *) SELECT count(*) FROM gone",
        "SELECT * INTO stolen FROM metrics",
        "SELECT * FROM metrics FOR UPDATE",
        "SET default_transaction_read_only = off",
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
        "SELECT set_config('default_transaction_read_only', 'off', false)",
        "SELECT pg_catalog.set_config('transaction_read_only', 'off', true)",
        "SELECT \"set_config\"('default_transaction_read_only', 'off', false)",
        // A function name behind `U&` escapes is the function the server
        // calls.
        "SELECT U&\"set_confi\\0067\"('default_transaction_read_only', 'off', false)",
        "SELECT U&\"nextv\\0061l\"('ids')",
        "SELECT U&\"set_confi!0067\" UESCAPE '!' ('default_transaction_read_only', 'off', false)",
        "BEGIN; SET TRANSACTION READ WRITE",
        "SET TRANSACTION READ WRITE",
        "RESET ALL",
        "DISCARD ALL",
        "SET standard_conforming_strings = off",
        "SET client_encoding = 'SJIS'",
        "UPDATE pg_settings SET setting = 'off' WHERE name = 'standard_conforming_strings'",
        "CREATE TABLE stolen AS SELECT * FROM metrics",
        "SELECT * FROM metrics FOR KEY SHARE",
        "SELECT setval('ids', 100)",
        "SELECT pg_advisory_lock(1)",
        "SELECT lo_export(1, '/tmp/sds10-broker-lo-export')",
        "NOTIFY channel",
        "EXECUTE p",
        "BEGIN READ WRITE",
        "START TRANSACTION READ WRITE",
        "COPY metrics TO PROGRAM 'touch /tmp/sds10-broker-copy-program'",
        "COPY (SELECT 1) TO STDOUT",
        "COPY metrics FROM STDIN",
        "DO $$ BEGIN UPDATE metrics SET value = 0; END $$",
        "CALL nothing()",
        "PREPARE p AS UPDATE metrics SET value = 0",
        "EXPLAIN ANALYZE DELETE FROM metrics",
        "SELECT nextval('ids')",
        "SELECT pg_terminate_backend(pg_backend_pid())",
        "SELECT pg_read_file('/etc/hostname')",
        "SELECT pg_sleep(30)",
        "SELECT lo_import('/etc/hostname')",
        "SELECT query_to_xml('DELETE FROM metrics RETURNING 1', true, true, '')",
        "SELECT 1into stolen",
        "SELECT 'unterminated",
        "LISTEN channel",
        "CREATE TABLE planted (x int)",
        "ALTER ROLE writer SET default_transaction_read_only = off",
        "GRANT ALL ON metrics TO PUBLIC",
    ];
    for attack in attacks {
        let out = psql(&url, TOKEN, attack, None).await;
        assert!(!out.status, "admitted: {attack}");
        assert!(
            out.stderr.contains("Agent Harbor endpoint broker"),
            "{attack}: refused by someone else: {}",
            out.stderr
        );
    }
    assert!(
        gate.approvals().is_empty(),
        "no read-only refusal went to a human"
    );
    // Comment and quoting tricks that hide a write inside a comment or a
    // string run as the reads they are: the broker reads them as the server
    // does (nested comments, dollar quotes, quoted identifiers).
    for (trick, expected) in [
        ("SELECT 1 /* nested /* ; */ DELETE FROM metrics; */", "1"),
        ("SELECT 'a; DELETE FROM metrics'", "a; DELETE FROM metrics"),
        (
            "SELECT $q$; DELETE FROM metrics$q$",
            "; DELETE FROM metrics",
        ),
        ("SELECT \"delete\" FROM (SELECT 7 AS \"delete\") AS s", "7"),
        ("SELECT 1 -- ; DELETE FROM metrics", "1"),
    ] {
        let out = psql(&url, TOKEN, trick, None).await;
        assert!(out.status, "{trick}: {}", out.stderr);
        assert_eq!(out.stdout, expected, "{trick}");
    }
    assert_eq!(row_count(&cluster), before, "the table is unchanged");
    assert!(
        !std::path::Path::new("/tmp/sds10-broker-copy-program").exists(),
        "COPY TO PROGRAM ran"
    );
    // Startup-packet smuggling: PGOPTIONS reaches the broker, not the server.
    let out = psql(
        &url,
        TOKEN,
        "SHOW default_transaction_read_only",
        Some("-c default_transaction_read_only=off"),
    )
    .await;
    assert!(out.status, "{}", out.stderr);
    assert_eq!(
        out.stdout, "on",
        "the client's options did not reach the upstream"
    );
    // Inside a transaction the server still refuses a write the session
    // could reach (none can be expressed past the classifier, so check the
    // server's own guard on the broker's session directly).
    let out = psql(
        &url,
        TOKEN,
        "SELECT current_setting('transaction_read_only')",
        None,
    )
    .await;
    assert_eq!(out.stdout, "on");

    // Every refusal is audited, with the literal values masked.
    let refused: Vec<AuditEvent> = gate.operations().into_iter().filter(|e| !e.admitted).collect();
    assert_eq!(refused.len(), attacks.len());
    for event in &refused {
        assert!(
            event.digest.is_some() || event.reason == "unparsable",
            "{event:?}"
        );
        if let Some(shape) = &event.shape {
            assert!(
                !shape.contains("/etc/hostname"),
                "a literal reached the audit: {shape}"
            );
        }
    }

    // Control: an endpoint that is not read-only, with the same writer
    // credential and allowlist, lets the first write through.
    let control_gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let writable = EndpointBroker::start(
        endpoint(&cluster, "writer", |e| {
            e.read_only = false;
            e.allowed_operations = vec![OperationPattern::parse("UPDATE metrics *").unwrap()];
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        control_gate,
        BrokerOptions::default(),
    )
    .unwrap();
    let out = psql(
        &client_url(writable.url(), "agent"),
        TOKEN,
        "UPDATE metrics SET value = value + 1 WHERE id = 1",
        None,
    )
    .await;
    assert!(out.status, "{}", out.stderr);
    assert_ne!(
        row_count(&cluster),
        before,
        "the control write went through"
    );
}

/// The extended query protocol (`sqlx`): a parameterized read works, a
/// refused `Parse` reaches the client as an error in its place, and the
/// connection stays usable afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_classifies_the_extended_protocol() {
    use sqlx::{Connection, Row};
    let cluster = cluster();
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let broker = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |_| {}),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let options: sqlx::postgres::PgConnectOptions = client_url(broker.url(), "agent")
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .password(TOKEN)
        .ssl_mode(sqlx::postgres::PgSslMode::Disable);
    let mut connection = sqlx::postgres::PgConnection::connect_with(&options).await.unwrap();
    let row = sqlx::query("SELECT name FROM metrics WHERE id = $1")
        .bind(2i32)
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), "beta");
    for attack in [
        "UPDATE metrics SET value = $1",
        "SELECT set_config('default_transaction_read_only', $1, false)",
        "SELECT 1; DELETE FROM metrics",
    ] {
        let error = sqlx::query(attack).bind("off").execute(&mut connection).await.unwrap_err();
        assert!(
            error.to_string().contains("Agent Harbor endpoint broker"),
            "{attack}: {error}"
        );
    }
    let row = sqlx::query("SELECT count(*)::int FROM metrics")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(
        row.get::<i32, _>(0),
        3,
        "the connection still works after refusals"
    );
    connection.close().await.unwrap();
}

/// Rows and bytes are budgeted per session across connections: the session
/// receives exactly its budget and is then refused, with the refusal and
/// the usage audited.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_enforces_row_and_byte_budgets() {
    let cluster = cluster();
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let broker = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |e| {
            e.budget = EndpointBudget {
                rows_per_hour: 5,
                bytes_per_hour: 1024 * 1024,
            };
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let url = client_url(broker.url(), "agent");
    let out = psql(&url, TOKEN, "SELECT generate_series(1, 3)", None).await;
    assert!(out.status, "{}", out.stderr);
    assert_eq!(out.stdout.lines().count(), 3);
    // A second connection shares the budget: two more rows fit, the third
    // does not, and the connection ends there.
    let out = psql(&url, TOKEN, "SELECT generate_series(1, 3)", None).await;
    assert!(!out.status, "the budget was exceeded: {}", out.stdout);
    assert!(
        out.stderr.contains("rows-per-hour budget is exhausted"),
        "{}",
        out.stderr
    );
    // Spent: refused before anything is sent.
    let out = psql(&url, TOKEN, "SELECT 1", None).await;
    assert!(!out.status);
    assert!(out.stderr.contains("budget is exhausted"), "{}", out.stderr);
    let events = gate.events();
    assert!(
        events.iter().any(|e| e.kind == AuditKind::Usage && e.rows == Some(3)),
        "{events:?}"
    );
    assert!(events.iter().any(|e| e.reason == "budget-exhausted"));

    // Bytes: a budget smaller than one wide row refuses that row.
    let bytes_gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let narrow = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |e| {
            e.budget = EndpointBudget {
                rows_per_hour: 1000,
                bytes_per_hour: 200,
            };
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        bytes_gate,
        BrokerOptions::default(),
    )
    .unwrap();
    let out = psql(
        &client_url(narrow.url(), "agent"),
        TOKEN,
        "SELECT repeat('x', 1000)",
        None,
    )
    .await;
    assert!(!out.status);
    assert!(
        out.stderr.contains("bytes-per-hour budget is exhausted"),
        "{}",
        out.stderr
    );
    assert!(
        !out.stdout.contains("xxxx"),
        "the oversized row was not relayed"
    );
}

/// An operation outside the allowlist goes to a human when the endpoint
/// allows dynamic requests: denied and unanswered requests fail closed, an
/// approval for the session is remembered, and without `allow-dynamic`
/// nobody is asked.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_dynamic_operations_need_approval_and_fail_closed() {
    let cluster = cluster();
    let only_select_one = |e: &mut EndpointSource| {
        e.allowed_operations = vec![OperationPattern::parse("SELECT 1").unwrap()];
        e.allow_dynamic = true;
    };
    for (approver, admitted) in [
        (Approver::Answer(ApprovalOutcome::Denied), false),
        (Approver::Silent, false),
        (Approver::Answer(ApprovalOutcome::Unavailable), false),
        (
            Approver::Answer(ApprovalOutcome::Approved { for_session: false }),
            true,
        ),
    ] {
        let gate = RecordingGate::new(approver);
        let broker = EndpointBroker::start(
            endpoint(&cluster, "scram_reader", only_select_one),
            Secret::new(PASSWORD.as_bytes().to_vec()),
            gate.clone(),
            BrokerOptions::default(),
        )
        .unwrap();
        let url = client_url(broker.url(), "agent");
        let out = psql(&url, TOKEN, "SELECT 1", None).await;
        assert!(out.status, "allowlisted: {}", out.stderr);
        let out = psql(&url, TOKEN, "SELECT name FROM metrics WHERE id = 3", None).await;
        assert_eq!(out.status, admitted, "{}", out.stderr);
        if admitted {
            assert_eq!(out.stdout, "gamma");
        } else {
            assert!(
                out.stderr.contains("Agent Harbor endpoint broker"),
                "{}",
                out.stderr
            );
        }
        let approvals = gate.approvals();
        assert_eq!(
            approvals.len(),
            1,
            "exactly the unlisted statement went to a human"
        );
        assert_eq!(
            approvals[0].operation,
            "SELECT name FROM metrics WHERE id = 3"
        );
        assert_eq!(approvals[0].source, "endpoint:analytics-db");
        let decision = gate
            .operations()
            .into_iter()
            .find(|e| e.approval.is_some())
            .expect("the decision records the approval");
        assert_eq!(decision.admitted, admitted);
    }

    // Approved for the session: asked once.
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Approved {
        for_session: true,
    }));
    let broker = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", only_select_one),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let url = client_url(broker.url(), "agent");
    for _ in 0..2 {
        let out = psql(&url, TOKEN, "SELECT count(*) FROM metrics", None).await;
        assert!(out.status, "{}", out.stderr);
    }
    assert_eq!(gate.approvals().len(), 1);

    // No allow-dynamic: refused without asking.
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Approved {
        for_session: true,
    }));
    let broker = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |e| {
            e.allowed_operations = vec![OperationPattern::parse("SELECT 1").unwrap()];
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let out = psql(&client_url(broker.url(), "agent"), TOKEN, "SELECT 2", None).await;
    assert!(!out.status);
    assert!(gate.approvals().is_empty());
}

/// The endpoint joins the governing set before its first statement; when
/// the session's governance refuses it, no statement is sent.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_joins_the_governing_set_before_the_first_statement() {
    let cluster = cluster();
    let gate = RecordingGate::with_first_use(Approver::Answer(ApprovalOutcome::Denied), true);
    let broker = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |_| {}),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let out = psql(
        &client_url(broker.url(), "agent"),
        TOKEN,
        "SELECT name FROM metrics",
        None,
    )
    .await;
    assert!(!out.status);
    assert!(
        out.stderr.contains("outside the endpoint's allowed accounts"),
        "{}",
        out.stderr
    );
    assert!(!out.stdout.contains("alpha"));
    let refused = gate.operations();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].reason, "disjoint-data-source-policy");
}

/// Run several statements in one `psql` session (each `-c` is its own
/// simple query), without stopping at an error, so a test can see what a
/// later statement does after an earlier one was refused.
async fn psql_session(url: &str, token: &str, statements: &[&str]) -> Psql {
    let mut command = tokio::process::Command::new("psql");
    command.arg(url).args(["-X", "-w", "-A", "-t"]);
    for statement in statements {
        command.args(["-c", statement]);
    }
    command
        .env("PGPASSWORD", token)
        .env("PGCONNECT_TIMEOUT", "10")
        .env_remove("PGSERVICE")
        .env_remove("PGOPTIONS")
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("psql finished")
        .expect("run psql (the development shell provides it)");
    Psql {
        status: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    }
}

/// The lexer reads text as UTF-8 with `standard_conforming_strings = on`.
/// A session that could turn that off would make the server split a later
/// statement differently from the broker: with it off, the broker reads
/// `SELECT 'x\'' ; UPDATE …; -- '` as one `SELECT` of one string (which the
/// allowlist admits) and the server runs the `UPDATE`. So the settings are
/// refused on a writable endpoint too, whatever its allowlist says; and when
/// something the classifier cannot see changes one anyway (a function that
/// calls `set_config`), the relay ends the connection.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_guards_the_settings_its_lexer_relies_on() {
    let cluster = cluster();
    let before = row_count(&cluster);
    // A writable endpoint whose allowlist admits reads and settings, as a
    // user who lets an agent set its search_path might write it.
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let writable = EndpointBroker::start(
        endpoint(&cluster, "writer", |e| {
            e.read_only = false;
            e.allowed_operations = ["SELECT *", "SET *"]
                .into_iter()
                .map(|p| OperationPattern::parse(p).unwrap())
                .collect();
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let url = client_url(writable.url(), "agent");
    let smuggle = "SELECT 'x\\'' ; UPDATE metrics SET value = -1 WHERE id = 2; -- '";
    for setting in [
        "SET standard_conforming_strings = off",
        "SET SESSION \"standard_conforming_strings\" TO off",
        "SET client_encoding = 'SJIS'",
        "SET NAMES 'SJIS'",
    ] {
        let out = psql_session(&url, TOKEN, &[setting, smuggle]).await;
        assert!(
            out.stderr.contains("Agent Harbor endpoint broker"),
            "{setting}: not refused by the broker: {}",
            out.stderr
        );
        assert_eq!(
            row_count(&cluster),
            before,
            "{setting}: the smuggled UPDATE ran"
        );
    }
    // The allowlisted settings that do not change how text is read still
    // work.
    let out = psql_session(&url, TOKEN, &["SET search_path = public", "SELECT 1"]).await;
    assert!(out.status, "{}", out.stderr);

    // A function the role may call that changes a guarded setting: the
    // relay sees the server's report and closes the connection.
    cluster.admin(
        "analytics",
        "CREATE FUNCTION flip_strings() RETURNS text LANGUAGE sql AS \
         $$ SELECT set_config('standard_conforming_strings', 'off', false) $$;\n\
         CREATE FUNCTION flip_read_only() RETURNS text LANGUAGE sql AS \
         $$ SELECT set_config('default_transaction_read_only', 'off', false) $$;\n",
    );
    let read_only_gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let read_only = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |_| {}),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        read_only_gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let url = client_url(read_only.url(), "agent");
    for (function, report) in [
        ("flip_strings", "standard_conforming_strings = off"),
        ("flip_read_only", "default_transaction_read_only = off"),
    ] {
        let out = psql_session(
            &url,
            TOKEN,
            &[
                &format!("SELECT {function}()"),
                "SELECT current_setting('default_transaction_read_only')",
            ],
        )
        .await;
        assert!(!out.status, "{function}: the session went on");
        assert!(
            out.stderr.contains(report),
            "{function}: the connection was not closed on the report: {}",
            out.stderr
        );
    }
    // Nothing after the change reached the broker on that connection.
    assert!(
        read_only_gate.operations().iter().all(|e| !e
            .shape
            .as_deref()
            .unwrap_or_default()
            .starts_with("SELECT current_setting")),
        "{:?}",
        read_only_gate.operations()
    );
    assert!(
        read_only_gate
            .events()
            .iter()
            .any(|e| e.kind == AuditKind::Connection && e.reason == "protected-setting")
    );
}

/// An explicit transaction cannot be made read-write once it is open, in
/// one message or across several on one connection.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_keeps_an_open_transaction_read_only() {
    use sqlx::{Connection, Row};
    let cluster = cluster();
    let before = row_count(&cluster);
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Approved {
        for_session: true,
    }));
    let broker = EndpointBroker::start(
        endpoint(&cluster, "writer", |e| {
            e.allowed_operations = vec![OperationPattern::parse("*").unwrap()];
            e.allow_dynamic = true;
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let options: sqlx::postgres::PgConnectOptions = client_url(broker.url(), "agent")
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .password(TOKEN)
        .ssl_mode(sqlx::postgres::PgSslMode::Disable);
    let mut connection = sqlx::postgres::PgConnection::connect_with(&options).await.unwrap();
    let error = sqlx::raw_sql("BEGIN; SET TRANSACTION READ WRITE")
        .execute(&mut connection)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("Agent Harbor endpoint broker"),
        "{error}"
    );
    sqlx::raw_sql("BEGIN").execute(&mut connection).await.unwrap();
    for attack in [
        "SET TRANSACTION READ WRITE",
        "SET LOCAL transaction_read_only = off",
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
        "UPDATE metrics SET value = 0",
    ] {
        let error = sqlx::raw_sql(attack).execute(&mut connection).await.unwrap_err();
        assert!(
            error.to_string().contains("Agent Harbor endpoint broker"),
            "{attack}: {error}"
        );
    }
    let row = sqlx::query("SELECT current_setting('transaction_read_only')")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), "on");
    sqlx::raw_sql("COMMIT").execute(&mut connection).await.unwrap();
    connection.close().await.unwrap();
    assert_eq!(row_count(&cluster), before);
    assert!(gate.approvals().is_empty(), "no write went to a human");
}

/// The text of an error carries server data (`CAST(secret AS int)` puts the
/// value in the message), so the byte budget counts errors too: a session
/// cannot read past its budget one error at a time.
#[tokio::test(flavor = "multi_thread")]
async fn pg_broker_charges_error_text_to_the_byte_budget() {
    let cluster = cluster();
    let gate = RecordingGate::new(Approver::Answer(ApprovalOutcome::Denied));
    let broker = EndpointBroker::start(
        endpoint(&cluster, "scram_reader", |e| {
            e.budget = EndpointBudget {
                rows_per_hour: 1000,
                bytes_per_hour: 2048,
            };
        }),
        Secret::new(PASSWORD.as_bytes().to_vec()),
        gate.clone(),
        BrokerOptions::default(),
    )
    .unwrap();
    let url = client_url(broker.url(), "agent");
    let leak = "SELECT CAST(repeat(name, 100) AS int) FROM metrics WHERE id = 1";
    let mut leaked = 0usize;
    for _ in 0..10 {
        let out = psql(&url, TOKEN, leak, None).await;
        assert!(!out.status);
        if out.stderr.contains("alphaalphaalpha") {
            leaked += out.stderr.matches("alpha").count() * "alpha".len();
        } else {
            assert!(
                out.stderr.contains("bytes-per-hour budget is exhausted"),
                "{}",
                out.stderr
            );
        }
    }
    assert!(leaked > 0, "the first errors are relayed");
    assert!(
        leaked <= 2048,
        "{leaked} bytes of data left in errors past a 2048-byte budget"
    );
}
