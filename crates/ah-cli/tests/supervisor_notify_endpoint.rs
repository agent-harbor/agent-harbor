// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **append-only endpoint** a sandboxed sub-session publishes through, over
//! a real Unix socket and a real notification store
//! (`specs/Agent-Notification-Channel.md` § "A launched sub-session and its
//! supervisor", milestone M6's third deliverable).
//!
//! ## What this layer exists to prove, and why the end-to-end cell cannot
//!
//! `tests/launched_sub_session_notifications.rs`'s sandboxed cell proves the
//! endpoint is *reachable* across the sandbox boundary and that a confirmation
//! arrives. What it cannot drive is the peer: inside it the peer is the real
//! `ah agent issue confirmed`, which only ever sends well-formed, honest
//! requests. The endpoint's value, though, is in what it refuses — it is handed
//! to an untrusted process, so every bound of the capability has to be
//! exercised by a peer willing to exceed it.
//!
//! So these cells are the peer. They bind the production endpoint with a
//! production scope and then send, over the real socket, exactly the requests a
//! sandboxed agent could send and should not be served: a claim for an artifact
//! that is not there, one that points the existence check out of the workspace,
//! one that attributes the finding to another session, and a withdrawal of a
//! finding that is still recorded. Each asserts the refusal **and** that the
//! supervisor's queue is unchanged, because "it was refused" and "nothing was
//! appended" are different claims.
//!
//! Nothing is faked: the socket, the listener, the store, the queue, the
//! admission allowlist and the artifacts on disk are all the production ones.
//!
//! @tag notifications
//! @tag agent-notification-channel

#![cfg(unix)]

use std::path::{Path, PathBuf};
#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

use ah_cli::supervisor_notify::{
    PROTOCOL_VERSION, SupervisorNotifyEndpoint, SupervisorNotifyOp, SupervisorNotifyRequest,
    SupervisorNotifyResponse, SupervisorNotifyScope, WireArtifact, request,
};
use ah_notification_routing::NotificationStore;

/// The default tenant, which is what an unauthenticated single-user deployment
/// resolves.
const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// The supervising agent: the queue every event here is addressed to.
const SUPERVISOR: &str = "ses_super";

/// The session the substrate launched: the only session the endpoint will
/// attribute a confirmation to.
const SUB_SESSION: &str = "ses_child";

/// The issue the sub-session files.
const ISSUE: &str = "2026-10-04-the-sandboxed-sub-session-found-this.md";

/// A structured reviewer report, the second artifact kind the endpoint admits
/// and the only one whose existence check is steered by `reports_dir` rather
/// than by `repo_root`.
const REPORT: &str = "ah-review-security.json";

/// A supervisor's ledger, a launched sub-session's workspace, and the endpoint
/// bound between them.
struct Bound {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    outside: tempfile::TempDir,
    store: NotificationStore,
    endpoint: SupervisorNotifyEndpoint,
}

impl Bound {
    async fn new() -> Self {
        Self::with_server(None).await
    }

    async fn with_server(remote_server: Option<String>) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&ah_home).expect("create the supervisor's home");
        std::fs::create_dir_all(workspace.join("issues")).expect("create the workspace");
        // A `.git` entry, because the scope below resolves its workspace root
        // through the production helper — the enclosing repository of the
        // launch's working directory — rather than being handed one.
        std::fs::write(workspace.join(".git"), "gitdir: elsewhere\n").expect("mark the repository");

        let database = ah_home.join("daemon.sqlite");
        let url = format!("sqlite:{}", database.display());
        let db = ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("migrate the supervisor's local database");
        drop(db);
        let store = NotificationStore::open_at_url(&url)
            .await
            .expect("migrate the notification schema");
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(SUPERVISOR)
            .bind("running")
            .bind("2026-10-04T00:00:00Z")
            .bind(ORG)
            .execute(store.pool())
            .await
            .expect("record the supervising session");

        let endpoint = SupervisorNotifyEndpoint::bind(SupervisorNotifyScope {
            remote_server,
            recipient_session: SUPERVISOR.to_string(),
            parent_session: None,
            database,
            org_id: ORG.to_string(),
            confirming_session: SUB_SESSION.to_string(),
            workspace_root: ah_cli::supervisor_notify::workspace_root_for(&workspace),
        })
        .expect("bind the production endpoint");

        Self {
            _root: root,
            workspace,
            outside: tempfile::tempdir().expect("a directory outside the workspace"),
            store,
            endpoint,
        }
    }

    /// File the issue inside the launch's own workspace.
    fn file_the_issue(&self) {
        std::fs::write(
            self.workspace.join("issues").join(ISSUE),
            "# The sandboxed sub-session found this\n",
        )
        .expect("file the issue");
    }

    /// File an identically named issue in a directory the launch was **not**
    /// given, so a request pointing there would find something if the
    /// containment rule did not hold.
    fn plant_one_outside(&self) -> PathBuf {
        let decoy = self.outside.path().join("issues");
        std::fs::create_dir_all(&decoy).expect("create the decoy issues directory");
        std::fs::write(decoy.join(ISSUE), "# planted\n").expect("plant the decoy");
        self.outside.path().to_path_buf()
    }

    /// Archive a passing-shaped reviewer report with one blocking issue in a
    /// directory the launch was **not** given, so a request pointing
    /// `reports_dir` there would find a real entry if the containment rule did
    /// not hold on that field too.
    fn plant_a_report_outside(&self) -> PathBuf {
        std::fs::write(
            self.outside.path().join(REPORT),
            r#"{"reviewer":"security","verdict":"fail","blocking_issues":[{"title":"planted","detail":"d"}]}"#,
        )
        .expect("plant the decoy report");
        self.outside.path().to_path_buf()
    }

    fn socket(&self) -> &Path {
        self.endpoint.socket_path()
    }

    /// Send one request as the untrusted peer would.
    async fn send(&self, request_body: SupervisorNotifyRequest) -> SupervisorNotifyResponse {
        request(self.socket(), &request_body).await.expect("the endpoint must answer")
    }

    /// Send raw bytes, and collect every line the endpoint answers before it
    /// closes.
    ///
    /// Not [`request`], because the bounds under test are the *frame's* and
    /// `request` only ever writes one well-formed line: a peer that sends two
    /// requests, no newline, or more bytes than the endpoint will read cannot
    /// be expressed through it.
    async fn raw(&self, payload: &[u8]) -> Vec<String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let stream = tokio::net::UnixStream::connect(self.socket())
            .await
            .expect("reach the endpoint");
        let (reader, mut writer) = stream.into_split();
        // An endpoint that stops reading at its frame bound and closes may do
        // so while this write is still going. Whether the writer sees that
        // depends on the kernel's AF_UNIX buffering: Linux buffers a 64 KiB
        // frame whole, so the write completes; macOS buffers about 8 KiB, so
        // the rest of the write meets the closed socket with EPIPE (or
        // ECONNRESET). Either way the endpoint has already answered, and that
        // answer is what the tests assert on, so a write cut short by the
        // endpoint is not a failure here.
        let cut_short = |error: std::io::Error| {
            assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ),
                "send the bytes: {error}"
            );
        };
        match writer.write_all(payload).await {
            Ok(()) => {
                if let Err(error) = writer.flush().await {
                    cut_short(error);
                }
            }
            Err(error) => cut_short(error),
        }
        let _ = writer.shutdown().await;
        let mut reader = BufReader::new(reader);
        let mut lines = Vec::new();
        while lines.len() < 4 {
            let mut line = String::new();
            match tokio::time::timeout(
                std::time::Duration::from_secs(10),
                reader.read_line(&mut line),
            )
            .await
            {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                Ok(Ok(_)) => lines.push(line.trim().to_string()),
            }
        }
        lines
    }

    /// Everything in the supervisor's queue, however it was addressed.
    async fn queue(&self) -> Vec<(String, String, String)> {
        sqlx::query_as("SELECT session_id, kind, summary FROM agent_session_events ORDER BY id ASC")
            .fetch_all(self.store.pool())
            .await
            .expect("read the supervisor's queue")
    }
}

/// A plain confirmation request for the issue, with nothing narrowed.
fn confirm() -> SupervisorNotifyRequest {
    SupervisorNotifyRequest {
        protocol: PROTOCOL_VERSION,
        op: SupervisorNotifyOp::Confirm,
        artifact: WireArtifact::IssueFile {
            file: ISSUE.to_string(),
        },
        confirming_session: None,
        repo_root: None,
        reports_dir: None,
    }
}

fn refusal(response: &SupervisorNotifyResponse) -> &str {
    match response {
        SupervisorNotifyResponse::Refused { reason } => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// The endpoint publishes only what **it** can see, in the workspace the launch
/// was given.
///
/// Three arms, in one cell because the contrast is the content: an artifact in
/// the launch's own workspace publishes; the same name with nothing on disk is
/// refused; and the same name planted in a directory outside the workspace,
/// pointed at by the request's own `repo_root`, is refused even though a file
/// is there to be found.
///
/// Fails if the gate moved to the peer's side of the boundary — which is the
/// obvious shape of this feature and the wrong one, because the peer is the
/// untrusted agent and a pointer-shaped event whose pointer the substrate never
/// checked can dangle. Also fails if the containment rule is dropped, which
/// would turn an append-only notification channel into a filesystem probe over
/// the whole host.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
async fn an_endpoint_publishes_only_what_the_substrate_can_see_in_the_launchs_own_workspace() {
    let bound = Bound::new().await;

    // Nothing on disk yet.
    let refused = bound.send(confirm()).await;
    let reason = refusal(&refused);
    assert!(
        reason.contains("no durable artifact"),
        "the refusal must name the gate it failed: {reason}",
    );
    assert!(
        bound.queue().await.is_empty(),
        "a refused claim must leave the supervisor's queue untouched",
    );

    // Planted outside the workspace, and pointed at explicitly.
    let outside = bound.plant_one_outside();
    let mut steered = confirm();
    steered.repo_root = Some(outside.clone());
    let refused = bound.send(steered).await;
    let reason = refusal(&refused);
    assert!(
        reason.contains("is not inside it"),
        "a request may narrow the workspace and not leave it: {reason}",
    );
    assert!(
        bound.queue().await.is_empty(),
        "and a steered claim must append nothing, even though a file of that name exists at \
         the directory it named",
    );

    // Filed where the launch actually works.
    bound.file_the_issue();
    let response = bound.send(confirm()).await;
    let SupervisorNotifyResponse::Published {
        recipient_session,
        summary,
        follow_up,
        ..
    } = response
    else {
        panic!("a confirmation the substrate can see must publish, got {response:?}");
    };
    assert_eq!(
        recipient_session, SUPERVISOR,
        "the recipient is the scope's, and a request has no field that could change it",
    );
    assert_eq!(
        summary,
        format!("session {SUB_SESSION} confirmed an issue: issues/{ISSUE}"),
    );
    assert_eq!(
        follow_up.as_deref(),
        Some(&format!("ah agent issue show {ISSUE}")[..])
    );

    let queue = bound.queue().await;
    assert_eq!(queue.len(), 1, "one confirmation is one entry: {queue:?}");
    assert_eq!(queue[0].0, SUPERVISOR);
    assert_eq!(queue[0].1, "issue.confirmed");
}

/// The containment rule holds on `reports_dir` too, which is the **other**
/// field that steers where the substrate looks.
///
/// A separate cell from the one above because it is a separate field with a
/// separate branch, and a reviewer's `blocking_issue` is the artifact kind that
/// travels through it: `artifact_path` resolves a report under `reports_dir`
/// alone, so for that kind `reports_dir` *is* the existence check's whole
/// address. Dropping the rule on this field and keeping it on `repo_root`
/// leaves the probe the rule exists to prevent — with the report's own JSON as
/// the oracle, since an unparseable file, a missing `blocking_issues` array and
/// an out-of-range entry are three distinguishable refusals.
///
/// The positive arm is a report inside the workspace, so the refusal reads as
/// "not that directory" rather than "this kind never publishes".
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
async fn an_endpoint_reads_reviewer_reports_only_inside_the_launchs_own_workspace() {
    let bound = Bound::new().await;

    let blocking = |reports_dir: Option<PathBuf>| SupervisorNotifyRequest {
        protocol: PROTOCOL_VERSION,
        op: SupervisorNotifyOp::Confirm,
        artifact: WireArtifact::BlockingIssue {
            report: REPORT.to_string(),
            entry: 1,
        },
        confirming_session: None,
        repo_root: None,
        reports_dir,
    };

    let outside = bound.plant_a_report_outside();
    let refused = bound.send(blocking(Some(outside.clone()))).await;
    let reason = refusal(&refused);
    assert!(
        reason.contains("reviewer reports are read inside") && reason.contains("is not inside it"),
        "a request may narrow where reports are read and not leave the workspace: {reason}",
    );
    assert!(
        bound.queue().await.is_empty(),
        "and must append nothing, even though a report with that entry is really at the \
         directory it named",
    );

    // The same report, archived where the launch actually works.
    let inside = bound.workspace.join("target").join("ah-review");
    std::fs::create_dir_all(&inside).expect("create the run directory");
    std::fs::copy(outside.join(REPORT), inside.join(REPORT)).expect("archive the report");
    let response = bound.send(blocking(Some(inside))).await;
    assert!(
        matches!(response, SupervisorNotifyResponse::Published { .. }),
        "a report inside the workspace publishes, so the refusal above is about the \
         directory: {response:?}",
    );
    let queue = bound.queue().await;
    assert_eq!(queue.len(), 1, "{queue:?}");
    assert!(
        queue[0].2.contains(REPORT) && queue[0].2.contains("entry 1"),
        "and the payload stays a pointer at the entry rather than its text: {queue:?}",
    );
}

/// The frame: one bounded line per connection, and a peer that sends nothing
/// cannot hold the channel.
///
/// Four bounds, none of which [`request`] can exceed and all of which an
/// untrusted peer can. Each is here because dropping it fails nothing else:
///
///   1. **the protocol version** is checked rather than interpreted, so a
///      future shape is refused by an older host instead of being read with
///      this one's meaning;
///   2. **the size** is bounded, so a peer cannot make the host of the endpoint
///      buffer for it;
///   3. **one** line is served however many arrive, so a connection is one
///      claim and a second request on it cannot publish;
///   4. **liveness**: a peer that connects and says nothing is inside every
///      size bound there is. Measured before the deadline and the
///      per-connection read existed: one such peer wedged the endpoint for the
///      rest of the launch, and `ah agent issue` then blocks forever because a
///      bound endpoint is never fallen back from. The holder of this endpoint
///      is the untrusted agent, so "it would only be denying itself" is not a
///      bound — it is an assumption about the peer.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
async fn an_endpoint_admits_one_bounded_frame_per_connection() {
    let bound = Bound::new().await;
    bound.file_the_issue();
    let honest = format!(
        r#"{{"protocol":1,"op":"confirm","artifact":{{"kind":"issue_file","file":"{ISSUE}"}}}}
"#
    );

    // 1. A version this endpoint does not speak.
    let answered = bound
        .raw(
            format!(
                r#"{{"protocol":{},"op":"confirm","artifact":{{"kind":"issue_file","file":"{ISSUE}"}}}}
"#,
                PROTOCOL_VERSION + 1
            )
            .as_bytes(),
        )
        .await;
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert!(
        answered[0].contains("refused") && answered[0].contains("speaks protocol"),
        "a request announcing another protocol is refused rather than read with this one's \
         meaning: {answered:?}",
    );
    assert!(bound.queue().await.is_empty(), "and appends nothing");

    // 2. More bytes than the endpoint will read, in a name that would be a
    //    valid one if it were short.
    let oversized = format!(
        r#"{{"protocol":1,"op":"confirm","artifact":{{"kind":"issue_file","file":"{}.md"}}}}
"#,
        "a".repeat(64 * 1024)
    );
    let answered = bound.raw(oversized.as_bytes()).await;
    // The assertion is on *which* refusal, and that is the whole arm: a
    // 64 KiB name is a perfectly valid name over `[A-Za-z0-9._-]` with the
    // right extension, so without the size bound the request parses, resolves
    // and is refused one gate later for naming an artifact that is not on
    // disk. "It was refused" is therefore true either way and measures
    // nothing; "it was refused as a frame, before anything was parsed" is the
    // claim.
    assert!(
        answered.first().is_some_and(|line| {
            line.contains("admits one JSON object per line")
                && !line.contains("no durable artifact")
        }),
        "a frame past the size bound is refused as a frame, not read and then refused a gate \
         later: {answered:?}",
    );
    assert!(bound.queue().await.is_empty(), "and appends nothing");

    // 3. Two requests on one connection: one answer, and the second never ran.
    //    The first is refused (an artifact that is not there) and the second
    //    would publish, so a queue that is still empty is the proof.
    let two = format!(
        r#"{{"protocol":1,"op":"confirm","artifact":{{"kind":"issue_file","file":"2026-10-04-absent.md"}}}}
{honest}"#
    );
    let answered = bound.raw(two.as_bytes()).await;
    assert_eq!(
        answered.len(),
        1,
        "one connection is one claim: {answered:?}",
    );
    assert!(answered[0].contains("no durable artifact"), "{answered:?}");
    assert!(
        bound.queue().await.is_empty(),
        "and the second line on that connection was never served, so it published nothing",
    );

    // 4. A peer that connects and says nothing must not hold the channel.
    let silent = tokio::net::UnixStream::connect(bound.socket())
        .await
        .expect("open a connection and send nothing");
    let served = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        bound.raw(honest.as_bytes()),
    )
    .await
    .expect("the endpoint must still answer while a silent peer holds a connection");
    assert_eq!(served.len(), 1, "{served:?}");
    assert!(
        served[0].contains("published"),
        "an honest confirmation is served while a silent peer is connected: {served:?}",
    );
    drop(silent);
    let queue = bound.queue().await;
    assert_eq!(queue.len(), 1, "exactly the honest one: {queue:?}");
    assert_eq!(queue[0].0, SUPERVISOR);
}

/// An endpoint reports for the one sub-session it was bound for, into the one
/// queue it was bound to.
///
/// Fails if a holder can attribute a finding to another session — the event's
/// payload says *who found the defect*, and a sub-session that can name another
/// session there can make a sibling look like the source of a finding it never
/// made. The bound session is asserted to still work afterwards, so the refusal
/// reads as "that session, not this one" rather than "the field is ignored".
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag security
/// @tag integration
#[tokio::test]
async fn an_endpoint_cannot_be_made_to_report_for_another_session() {
    let bound = Bound::new().await;
    bound.file_the_issue();

    let mut impersonating = confirm();
    impersonating.confirming_session = Some("ses_a_sibling".to_string());
    let refused = bound.send(impersonating).await;
    let reason = refusal(&refused);
    assert!(
        reason.contains("ses_a_sibling") && reason.contains(SUB_SESSION),
        "the refusal must name both the session that was claimed and the one this endpoint is \
         scoped to: {reason}",
    );
    assert!(bound.queue().await.is_empty(), "and must append nothing",);

    let mut honest = confirm();
    honest.confirming_session = Some(SUB_SESSION.to_string());
    assert!(
        matches!(
            bound.send(honest).await,
            SupervisorNotifyResponse::Published { .. }
        ),
        "naming its own session is not an error — it is what `--session` resolves to",
    );
    let queue = bound.queue().await;
    assert_eq!(queue.len(), 1);
    assert!(
        queue[0].2.contains(SUB_SESSION),
        "and the payload names the session the substrate launched: {queue:?}",
    );
}

/// A retraction crosses the same boundary, under the same gate read backwards.
///
/// Fails if a withdrawal is admitted while the artifact is still recorded — a
/// sub-session that can retract a live finding hides a defect from the one
/// reader that cannot poll for it — or if the retraction cannot be sent at all,
/// which would leave every closed finding standing in a supervisor's queue for
/// the whole class of sandboxed sub-sessions.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[tokio::test]
async fn an_endpoint_retracts_only_once_the_artifact_is_gone() {
    let bound = Bound::new().await;
    bound.file_the_issue();
    assert!(matches!(
        bound.send(confirm()).await,
        SupervisorNotifyResponse::Published { .. }
    ));

    let withdraw = SupervisorNotifyRequest {
        op: SupervisorNotifyOp::Withdraw,
        ..confirm()
    };
    let refused = bound.send(withdraw).await;
    let reason = refusal(&refused);
    assert!(
        !reason.is_empty(),
        "a withdrawal of a live finding must be refused with a reason",
    );
    let standing = bound.queue().await;
    assert_eq!(
        standing.len(),
        1,
        "and must not add a retraction: {standing:?}",
    );

    // Closing an issue is deleting its file (`ah-lib/guides/Recording-Issues.md`).
    std::fs::remove_file(bound.workspace.join("issues").join(ISSUE)).expect("close the issue");
    let withdraw = SupervisorNotifyRequest {
        op: SupervisorNotifyOp::Withdraw,
        ..confirm()
    };
    let response = bound.send(withdraw).await;
    let SupervisorNotifyResponse::Retracted {
        recipient_session,
        superseded_event_id,
        retraction_event_id,
    } = response
    else {
        panic!("a withdrawal whose artifact is gone must retract, got {response:?}");
    };
    assert_eq!(recipient_session, SUPERVISOR);
    assert!(
        retraction_event_id > superseded_event_id,
        "the retraction supersedes the entry it follows: {superseded_event_id} then \
         {retraction_event_id}",
    );
    let after = bound.queue().await;
    assert_eq!(
        after.len(),
        2,
        "the standing entry plus its retraction, so a reader already past the first is told \
         too: {after:?}",
    );
}

/// Parent messaging must not turn the carried socket into an arbitrary host
/// HTTP proxy, or let a child attribute a request to a sibling.
#[tokio::test]
async fn r5_parent_message_rejects_changed_coordinates() {
    let bound = Bound::new().await;
    let mut log = FailureLog::new("r5", "parent-message-scope");
    for (sender, recipient, reason) in [
        ("sibling", SUPERVISOR, "fixed sender"),
        (SUB_SESSION, "another-parent", "fixed recipient"),
    ] {
        let request = serde_json::json!({
            "op": "message", "protocol": PROTOCOL_VERSION,
            "sender": sender, "recipient": recipient, "message": "need identity",
            "await_reply": false, "category": null, "advisory": false,
        });
        let responses = bound.raw(format!("{request}\n").as_bytes()).await;
        log.note(&format!("{request}\n{responses:?}"));
        assert_eq!(responses.len(), 1);
        let response: SupervisorNotifyResponse = serde_json::from_str(&responses[0]).unwrap();
        assert!(refusal(&response).contains(reason), "{response:?}");
        assert!(bound.queue().await.is_empty());
    }
}

/// The HTTP acknowledgement fixture isolates transport from server policy,
/// already tested in cross_agent_server_m3. The CLI, Unix listener, scope and
/// host dispatcher are real. An agent-supplied URL must not steer that host.
#[tokio::test]
async fn r5_parent_message_cli_uses_the_carried_socket_and_fixed_upstream() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut log = FailureLog::new("r5", "parent-message-transport");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let bound = Bound::with_server(Some(server)).await;
    let response = tokio::spawn(async move {
        let (mut stream, _) =
            tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                .await
                .unwrap()
                .unwrap();
        let mut request = Vec::new();
        loop {
            let mut bytes = [0; 4096];
            let count = stream.read(&mut bytes).await.unwrap();
            assert!(count > 0);
            request.extend_from_slice(&bytes[..count]);
            let text = String::from_utf8_lossy(&request);
            if let Some((headers, body)) = text.split_once("\r\n\r\n") {
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|value| value.parse::<usize>().ok())
                    })
                    .unwrap();
                if body.len() >= length {
                    break;
                }
            }
        }
        let body = r#"{"resolved":["ses_super"],"reply":null}"#;
        stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        String::from_utf8(request).unwrap()
    });
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .env("AH_HOME", bound._root.path().join("ah-home"))
        .env("AH_SESSION_ID", SUB_SESSION)
        .env("AH_PARENT_SESSION_ID", SUPERVISOR)
        .env("AH_SUPERVISOR_NOTIFY_SOCKET", bound.socket())
        .env("AH_REMOTE_SERVER", "http://127.0.0.1:9")
        .args([
            "agent",
            "command",
            "message",
            SUPERVISOR,
            "--message",
            "need identity",
        ])
        .output()
        .await
        .unwrap();
    log.output("parent message CLI", &output);
    assert!(output.status.success(), "CLI failed");
    assert!(String::from_utf8_lossy(&output.stdout).contains("supervisor Unix endpoint"));
    assert!(String::from_utf8_lossy(&output.stdout).contains("dispatched to server"));
    let request = response.await.unwrap();
    log.note(&request);
    assert!(
        request.starts_with(&format!("POST /api/v1/sessions/{SUB_SESSION}/messages ")),
        "{request}"
    );
    assert!(
        request.contains(SUPERVISOR) && request.contains("need identity"),
        "{request}"
    );
}
