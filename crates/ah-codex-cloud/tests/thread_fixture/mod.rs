// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A fixture Codex ThreadService and a fixture Codex CLI for the CENV-M7
//! tests.
//!
//! # Why fixtures
//!
//! Every real launch starts a paid Codex Cloud thread in a real account, its
//! states (an approval wait, a failed turn, a safety block) cannot be
//! produced on demand, and none of it is reachable from CI. So:
//!
//! * the ThreadService is a **real gRPC server** on 127.0.0.1 (tonic, HTTP/2,
//!   protobuf), answering `ReadThread`, `ListTurns` and `ListItems` with the
//!   envelopes of `ah_codex_cloud::threads::wire`, so the client's real
//!   channel, metadata, codec and status mapping run end to end. Pages hold
//!   [`PAGE_ROWS`] rows, so every history read follows a cursor;
//! * the Codex CLI is a **real executable** (a shell script) that the real
//!   launcher spawns, detached, exactly as it spawns `codex`: it records its
//!   arguments and `CODEX_HOME`, then writes the JSONL events a scenario
//!   names, as `codex exec --cloud --json` does
//!   (`codex-rs/exec/src/exec_events.rs`).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_codex_cloud::threads::{rpc, wire};
use prost::Message as _;
use tonic::codegen::{BoxFuture, Service, http};
use tonic::{Request, Response, Status};

/// Rows per history page.
pub const PAGE_ROWS: usize = 2;
/// The fixture login: the same login as the environment-config fixture
/// (`tests/common`), as one Codex login serves both APIs.
pub const TOKEN: &str = "tok-fixture-SECRET-7f3a";
/// The fixture account.
pub const ACCOUNT: &str = "acct-fixture";

/// One thread as the fixture holds it.
#[derive(Clone, Debug, Default)]
pub struct FakeThread {
    /// `ReadThread`'s answer.
    pub thread: wire::Thread,
    /// The turns, oldest first.
    pub turns: Vec<wire::Turn>,
    /// The items, oldest first.
    pub items: Vec<wire::ItemEntry>,
    /// Every read of this thread answers this status instead.
    pub refuse: Option<(tonic::Code, String)>,
}

/// One recorded call.
#[derive(Clone, Debug)]
pub struct Call {
    /// The RPC path.
    pub path: String,
    /// `authorization`.
    pub authorization: Option<String>,
    /// `chatgpt-account-id`.
    pub account: Option<String>,
    /// The cursor asked for, when any.
    pub cursor: Option<String>,
}

/// The fixture's state.
#[derive(Debug, Default)]
pub struct State {
    /// The threads by id.
    pub threads: BTreeMap<String, FakeThread>,
    /// Every call.
    pub calls: Vec<Call>,
}

/// The shared state.
pub type Shared = Arc<Mutex<State>>;

#[derive(Clone)]
struct FakeService(Shared);

impl tonic::server::NamedService for FakeService {
    const NAME: &'static str = "oaiproto.codex_app_server_backend.ThreadService";
}

fn page_of(rows: &[Vec<u8>], cursor: Option<&str>) -> wire::Page {
    let start: usize = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
    let end = (start + PAGE_ROWS).min(rows.len());
    wire::Page {
        data: Some(wire::Rows {
            values: rows.get(start..end).unwrap_or_default().to_vec(),
        }),
        next_cursor: (end < rows.len()).then(|| end.to_string()),
        backwards_cursor: None,
    }
}

impl FakeService {
    /// Records the call, checks the login and finds the thread.
    fn thread_of(
        &self,
        path: &str,
        metadata: &tonic::metadata::MetadataMap,
        thread_id: &str,
        cursor: Option<String>,
    ) -> Result<FakeThread, Status> {
        let header = |n: &str| metadata.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let mut state = self.0.lock().unwrap();
        state.calls.push(Call {
            path: path.to_owned(),
            authorization: header("authorization"),
            account: header("chatgpt-account-id"),
            cursor,
        });
        if header("authorization") != Some(format!("Bearer {TOKEN}"))
            || header("chatgpt-account-id").as_deref() != Some(ACCOUNT)
        {
            return Err(Status::unauthenticated(format!("bad token {TOKEN}")));
        }
        let thread = state
            .threads
            .get(thread_id)
            .cloned()
            .ok_or_else(|| Status::not_found("no such thread"))?;
        if let Some((code, message)) = &thread.refuse {
            return Err(Status::new(*code, message.clone()));
        }
        Ok(thread)
    }
}

/// One unary handler: decodes `Req`, answers `Resp`.
struct Unary<F>(F);

impl<Req, Resp, F> tonic::server::UnaryService<Req> for Unary<F>
where
    F: Fn(Request<Req>) -> Result<Resp, Status> + Clone + Send + 'static,
    Req: Send + 'static,
    Resp: Send + 'static,
{
    type Response = Resp;
    type Future = BoxFuture<Response<Resp>, Status>;

    fn call(&mut self, request: Request<Req>) -> Self::Future {
        let f = self.0.clone();
        Box::pin(async move { f(request).map(Response::new) })
    }
}

impl Service<http::Request<tonic::body::Body>> for FakeService {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<tonic::body::Body>) -> Self::Future {
        let me = self.clone();
        let path = req.uri().path().to_owned();
        Box::pin(async move {
            let response = match path.as_str() {
                rpc::READ_THREAD => {
                    let codec = tonic_prost::ProstCodec::<
                        wire::ReadThreadResponse,
                        wire::ThreadIdRequest,
                    >::default();
                    let handler = move |r: Request<wire::ThreadIdRequest>| {
                        let t = me.thread_of(
                            rpc::READ_THREAD,
                            r.metadata(),
                            &r.get_ref().thread_id,
                            None,
                        )?;
                        Ok(wire::ReadThreadResponse {
                            thread: Some(t.thread),
                        })
                    };
                    tonic::server::Grpc::new(codec).unary(Unary(handler), req).await
                }
                rpc::LIST_TURNS => {
                    let codec =
                        tonic_prost::ProstCodec::<wire::Page, wire::TurnsRequest>::default();
                    let handler = move |r: Request<wire::TurnsRequest>| {
                        let cursor = r.get_ref().cursor.clone();
                        let t = me.thread_of(
                            rpc::LIST_TURNS,
                            r.metadata(),
                            &r.get_ref().thread_id,
                            cursor.clone(),
                        )?;
                        let rows: Vec<Vec<u8>> =
                            t.turns.iter().map(|x| x.encode_to_vec()).collect();
                        Ok(page_of(&rows, cursor.as_deref()))
                    };
                    tonic::server::Grpc::new(codec).unary(Unary(handler), req).await
                }
                rpc::LIST_ITEMS => {
                    let codec =
                        tonic_prost::ProstCodec::<wire::Page, wire::ItemsRequest>::default();
                    let handler = move |r: Request<wire::ItemsRequest>| {
                        let cursor = r.get_ref().cursor.clone();
                        let t = me.thread_of(
                            rpc::LIST_ITEMS,
                            r.metadata(),
                            &r.get_ref().thread_id,
                            cursor.clone(),
                        )?;
                        let rows: Vec<Vec<u8>> =
                            t.items.iter().map(|x| x.encode_to_vec()).collect();
                        Ok(page_of(&rows, cursor.as_deref()))
                    };
                    tonic::server::Grpc::new(codec).unary(Unary(handler), req).await
                }
                _ => Status::unimplemented(format!("{path} is not served")).into_http(),
            };
            Ok(response)
        })
    }
}

/// The running fixture ThreadService.
pub struct ThreadFixture {
    /// Its origin (`http://127.0.0.1:<port>`).
    pub origin: url::Url,
    /// Its state.
    pub state: Shared,
}

impl ThreadFixture {
    /// Starts the server on an ephemeral loopback port.
    pub async fn start() -> Self {
        let state: Shared = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let service = FakeService(state.clone());
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
                .await
                .unwrap();
        });
        Self {
            origin: format!("http://{addr}").parse().unwrap(),
            state,
        }
    }

    /// Puts (or replaces) a thread.
    pub fn put(&self, id: &str, thread: FakeThread) {
        let mut thread = thread;
        thread.thread.id = Some(id.to_owned());
        self.state.lock().unwrap().threads.insert(id.to_owned(), thread);
    }

    /// Changes a thread in place.
    pub fn update(&self, id: &str, f: impl FnOnce(&mut FakeThread)) {
        let mut state = self.state.lock().unwrap();
        f(state.threads.get_mut(id).expect("the thread exists"));
    }

    /// Every call so far.
    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }
}

/// A thread status.
pub fn status(value: wire::thread_status::Value) -> Option<wire::ThreadStatus> {
    Some(wire::ThreadStatus { value: Some(value) })
}

/// An active status with `flags`.
pub fn active(flags: &[i32]) -> Option<wire::ThreadStatus> {
    status(wire::thread_status::Value::Active(wire::ActiveStatus {
        active_flags: Some(wire::IntList {
            values: flags.to_vec(),
        }),
    }))
}

/// `not_loaded`.
pub fn not_loaded() -> Option<wire::ThreadStatus> {
    status(wire::thread_status::Value::NotLoaded(wire::Empty {}))
}

/// A turn.
pub fn turn(id: &str, status: i32, error: Option<&str>) -> wire::Turn {
    wire::Turn {
        id: Some(id.into()),
        status: Some(status),
        error: error.map(|m| wire::TurnError {
            message: Some(m.into()),
            additional_details: None,
        }),
        started_at: Some(1),
        completed_at: None,
        duration_ms: None,
    }
}

/// A completed file-change item.
pub fn file_change(
    turn_id: &str,
    path: &str,
    kind: wire::change_kind::Kind,
    diff: &str,
) -> wire::ItemEntry {
    wire::ItemEntry {
        turn_id: Some(turn_id.into()),
        item: Some(wire::Item {
            value: Some(wire::item::Value::FileChange(wire::FileChange {
                id: Some(format!("fc-{path}")),
                status: Some(2),
                changes: Some(wire::Changes {
                    values: vec![wire::Change {
                        path: Some(path.into()),
                        diff: Some(diff.into()),
                        kind: Some(wire::ChangeKind { value: Some(kind) }),
                    }],
                }),
            })),
        }),
    }
}

/// An agent message item.
pub fn agent_message(turn_id: &str, text: &str) -> wire::ItemEntry {
    wire::ItemEntry {
        turn_id: Some(turn_id.into()),
        item: Some(wire::Item {
            value: Some(wire::item::Value::AgentMessage(wire::AgentMessage {
                id: None,
                text: Some(text.into()),
            })),
        }),
    }
}

/// A fixture Codex CLI: records `"$@"` (one argument per line) and
/// `CODEX_HOME` into `<dir>/calls/<n>.args`, prints `events` (JSONL) to
/// stdout, sleeps `linger` seconds (the CLI stays attached until the turn
/// ends) and exits with `exit_code`.
pub fn fake_codex(dir: &Path, events: &[&str], linger: u32, exit_code: i32) -> PathBuf {
    std::fs::create_dir_all(dir.join("calls")).unwrap();
    let script = dir.join("codex");
    let mut body = String::from("#!/bin/sh\nset -u\n");
    body.push_str(&format!(
        "n=$(ls '{calls}' | wc -l)\nout='{calls}'/$n.args\n: > \"$out\"\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$out\"; done\nprintf 'CODEX_HOME=%s\\n' \"${{CODEX_HOME:-}}\" >> \"$out\"\nprintf 'PWD=%s\\n' \"$PWD\" >> \"$out\"\n",
        calls = dir.join("calls").display()
    ));
    for event in events {
        body.push_str(&format!("printf '%s\\n' '{event}'\n"));
    }
    body.push_str(&format!("sleep {linger}\nexit {exit_code}\n"));
    std::fs::write(&script, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    script
}

/// The recorded invocations of a fixture CLI, oldest first.
pub fn codex_calls(dir: &Path) -> Vec<Vec<String>> {
    let mut entries: Vec<_> = std::fs::read_dir(dir.join("calls"))
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    entries.sort_by_key(|p| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    });
    entries
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap().lines().map(str::to_owned).collect())
        .collect()
}
