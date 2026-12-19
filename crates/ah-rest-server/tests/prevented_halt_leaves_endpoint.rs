// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/analytics/prevented-halt-leaves` serves the one leaf table in
//! code (`specs/Prevented-Halts-Metric.md` § "Leaf counters and their
//! names": "a UI that cannot link Rust receives them over the API";
//! `specs/REST-Service/API.md` § "Prevented-Halt Leaf Names"), Session-Analytics
//! M7 D5.
//!
//! The request goes to a real server (`Server::with_state` over
//! `DefaultServerDependencies`, bound to an ephemeral port) and the answer is
//! read as JSON, the way the WebUI reads it. Every expected value comes from
//! `ah_analytics::prevented_halts::leaf` (`LEAVES`, `GROUPS`,
//! `STUCK_COMMANDS_NOTE`), never from text written here, so the test checks
//! that the endpoint copies the table and adds nothing.
//!
//! Nothing is mocked.
//!
//! Run: `cargo nextest run -p ah-rest-server --test prevented_halt_leaves_endpoint`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::time::Duration;

use ah_analytics::prevented_halts::leaf;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-prevented-halt-leaves-endpoint");
        std::fs::create_dir_all(&dir).expect("log dir");
        Self {
            path: dir.join(format!("{test}-{}.log", uuid::Uuid::new_v4().simple())),
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
        let _ = std::fs::write(&self.path, self.lines.join("\n"));
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The endpoint answers every leaf of the code table in its order, with its
/// name and group key; every group with its name; the "Stuck commands" note
/// on the stall group and no note on the others. The handler's own builder
/// (`prevented_halt_leaf_table`, which the cross-surface fixture is written
/// from) gives the same answer.
///
/// @tag ah-rest-server analytics prevented-halts
/// @spec specs/Prevented-Halts-Metric.md#leaf-counters-and-their-names
#[tokio::test(flavor = "multi_thread")]
async fn prevented_halt_leaves_endpoint_serves_the_code_table() {
    let mut log = TestLog::new("prevented_halt_leaves_endpoint");
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("server.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let response = tokio::time::timeout(
        Duration::from_secs(20),
        reqwest::Client::new()
            .get(format!("{base}/api/v1/analytics/prevented-halt-leaves"))
            .send(),
    )
    .await
    .expect("an answer within 20 s")
    .expect("a response");
    let status = response.status();
    let body = response.text().await.expect("the body");
    log.record(format!(
        "GET /api/v1/analytics/prevented-halt-leaves -> {status}"
    ));
    log.record(&body);
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "the endpoint answers; log: {}",
        log.path.display()
    );
    let answer: serde_json::Value = serde_json::from_str(&body).expect("a JSON body");

    // The leaves: the table's, in its order, each with its name and group.
    let leaves = answer["leaves"].as_array().expect("leaves");
    assert_eq!(
        leaves.len(),
        leaf::LEAVES.len(),
        "one entry per leaf of the table; log: {}",
        log.path.display()
    );
    assert!(
        leaves.len() >= 16,
        "vacuity guard: the table holds every spec leaf"
    );
    for (served, l) in leaves.iter().zip(leaf::LEAVES) {
        assert_eq!(served["key"], l.key, "the table's order");
        assert_eq!(served["name"], l.name, "{}'s name", l.key);
        assert_eq!(served["group"], l.group, "{}'s group", l.key);
    }

    // The groups: the table's, with their names, and the note only where the
    // table gives one.
    let groups = answer["groups"].as_array().expect("groups");
    assert_eq!(groups.len(), leaf::GROUPS.len(), "one entry per group");
    for (served, g) in groups.iter().zip(leaf::GROUPS) {
        assert_eq!(served["key"], g.key, "the groups' order");
        assert_eq!(served["name"], g.name, "{}'s name", g.key);
        match g.note {
            Some(note) => assert_eq!(served["note"], note, "{}'s note", g.key),
            None => assert!(served.get("note").is_none(), "{} has no note", g.key),
        }
    }
    let stall = groups
        .iter()
        .find(|g| g["key"] == leaf::GROUP_STALL)
        .expect("the stalled commands' group");
    assert_eq!(stall["note"], leaf::STUCK_COMMANDS_NOTE);
    // `safety` is a source with one leaf and no group: never headed.
    assert!(groups.iter().all(|g| g["key"] != leaf::SOURCE_SAFETY));

    // The handler's builder is what the endpoint served.
    assert_eq!(
        answer,
        serde_json::to_value(ah_rest_server::handlers::analytics::prevented_halt_leaf_table())
            .expect("the builder's table"),
    );
    serving.abort();
}
