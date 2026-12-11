// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The request target of every call stays where the call means it to go
//! (audit-mgr #695 and #696).
//!
//! - #695: a typed call percent-encodes every id and query value, so an id
//!   holding path syntax (`a/b`, `x?y=1`, `%2e%2e`) reaches the intended
//!   route only, and one the URL standard would resolve as a dot segment
//!   (`..`) is refused before anything is sent.
//! - #696: the generic calls (`get_json`, `post_json`, ...) refuse a URL
//!   (a scheme, or `//host`) as their path, so the credential is presented
//!   only to the configured origin, and no request follows a redirect to
//!   another origin (neither the JSON calls nor the session-event stream).
//!
//! Each server here is a raw TCP listener that records every request exactly
//! as it arrived (method, request target, `Authorization`), so a test sees the
//! bytes the client sent, before any routing or decoding a real server would
//! do. Each test writes what its servers saw to a log file of its own and
//! names that file in its assertion messages.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_client::{AuthConfig, RestClient, RestClientError};
use futures::StreamExt;
use reqwest::Method;
use reqwest::header::HeaderMap;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The bearer credential every client here presents.
const CREDENTIAL: &str = "secret-credential-695-696";

/// One request as it reached a [`Recorder`].
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    /// The request target of the request line, byte for byte.
    target: String,
    authorization: Option<String>,
}

/// What a [`Recorder`] answers to a request: a whole HTTP/1.1 response.
type Respond = Arc<dyn Fn(&Seen) -> String + Send + Sync>;

/// A loopback HTTP/1.1 server that records each request and answers it with
/// `respond`, one request per connection.
struct Recorder {
    /// `http://127.0.0.1:<port>`, no trailing slash.
    origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Recorder {
    async fn start(respond: Respond) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind a loopback port");
        let origin = format!("http://{}", listener.local_addr().expect("local address"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let record = Arc::clone(&record);
                let respond = Arc::clone(&respond);
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut socket).await else {
                        return;
                    };
                    record.lock().unwrap().push(request.clone());
                    let _ = socket.write_all(respond(&request).as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { origin, seen, task }
    }

    /// Answer every request `200` with the JSON `body`.
    async fn json(body: &'static str) -> Self {
        Self::start(Arc::new(move |_: &Seen| json_response(body))).await
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Read one request's head (and drain its body) from `socket`.
async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<Seen> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();
    let mut authorization = None;
    let mut content_length = 0usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_string();
        match name.trim().to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value),
            "content-length" => content_length = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = buffer.len() - (head_end + 4);
    while body < content_length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body += read;
    }
    Some(Seen {
        method,
        target,
        authorization,
    })
}

fn json_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect_response(location: &str) -> String {
    format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\n\
         Connection: close\r\n\r\n"
    )
}

fn client_of(server: &Recorder) -> RestClient {
    RestClient::from_url(&server.origin, AuthConfig::with_bearer(CREDENTIAL)).expect("a client")
}

/// The log file of one test: every observation is appended to it, and an
/// assertion message names it.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-client-request-target-tests");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn seen(&mut self, what: &str, seen: &[Seen]) {
        self.note(format!("{what}: {seen:?}"));
    }

    fn at(&self) -> String {
        format!("(log: {})", self.path.display())
    }
}

/// #695: an id fills only the one path segment its route gives it, whatever
/// path syntax it holds; an id that is a dot segment (or empty, or a file
/// path climbing out of its tree) is refused before anything is sent.
#[tokio::test]
async fn typed_call_ids_reach_only_the_intended_route() {
    let mut log = TestLog::new("typed_call_ids_reach_only_the_intended_route");
    let server = Recorder::json("{}").await;
    let client = client_of(&server);

    for (id, target) in [
        ("a/b", "/api/v1/sessions/a%2Fb"),
        ("x?y=1", "/api/v1/sessions/x%3Fy%3D1"),
        ("%2e%2e", "/api/v1/sessions/%252e%252e"),
        ("a\\..\\b", "/api/v1/sessions/a%5C..%5Cb"),
        ("s#frag", "/api/v1/sessions/s%23frag"),
    ] {
        let _ = client.get_session(id).await;
        let seen = server.take();
        log.seen(&format!("get_session({id:?})"), &seen);
        assert_eq!(
            seen.len(),
            1,
            "get_session({id:?}) sent one request {}",
            log.at()
        );
        assert_eq!(seen[0].method, "GET", "{}", log.at());
        assert_eq!(seen[0].target, target, "get_session({id:?}) {}", log.at());
    }

    let _ = client.pause_session("a/b").await;
    let seen = server.take();
    log.seen("pause_session(\"a/b\")", &seen);
    assert_eq!(seen.len(), 1, "{}", log.at());
    assert_eq!(
        (seen[0].method.as_str(), seen[0].target.as_str()),
        ("POST", "/api/v1/sessions/a%2Fb/pause"),
        "{}",
        log.at()
    );

    let _ = client.revoke_session_share("s/1", "../g").await;
    let seen = server.take();
    log.seen("revoke_session_share(\"s/1\", \"../g\")", &seen);
    assert_eq!(seen.len(), 1, "{}", log.at());
    assert_eq!(
        (seen[0].method.as_str(), seen[0].target.as_str()),
        ("DELETE", "/api/v1/sessions/s%2F1/shares/..%2Fg"),
        "{}",
        log.at()
    );

    for id in ["..", ".", ""] {
        let result = client.get_session(id).await;
        let seen = server.take();
        log.seen(&format!("get_session({id:?}) -> {result:?}"), &seen);
        assert!(
            matches!(result, Err(RestClientError::UnexpectedResponse(_))),
            "get_session({id:?}) is refused {}",
            log.at()
        );
        assert!(
            seen.is_empty(),
            "get_session({id:?}) sent nothing {}",
            log.at()
        );
    }

    for file in ["../../../tasks/x", "..", "a/../../x"] {
        let result = client.read_agentharborfs_branch_file("b", file).await;
        let seen = server.take();
        log.seen(
            &format!("read_agentharborfs_branch_file(\"b\", {file:?})"),
            &seen,
        );
        assert!(result.is_err(), "file {file:?} is refused {}", log.at());
        assert!(seen.is_empty(), "file {file:?} sent nothing {}", log.at());
    }
    let _ = client.read_agentharborfs_branch_file("b", "src/x?y.rs").await;
    let seen = server.take();
    log.seen(
        "read_agentharborfs_branch_file(\"b\", \"src/x?y.rs\")",
        &seen,
    );
    assert_eq!(seen.len(), 1, "{}", log.at());
    assert_eq!(
        seen[0].target,
        "/api/v1/branches/b/files/src/x%3Fy.rs",
        "{}",
        log.at()
    );
}

/// #695 as the daemon reaches it: a routed `GetSessionDiff` hands a caller's
/// `path` to `diff_session_file`, and a routed subscription hands a route
/// built from a caller's id to `open_event_stream`
/// (`issues/2026-11-01-a-routed-session-read-amplifies-into-credentialed-upstream-requests.org`,
/// parts 2 and 3). A file path keeps its `/` segments and stays under the
/// diff route; one that climbs out of it, and a stream route holding a dot
/// segment, are refused before anything is sent.
#[tokio::test]
async fn caller_chosen_paths_stay_on_the_route_they_were_given() {
    let mut log = TestLog::new("caller_chosen_paths_stay_on_the_route_they_were_given");
    let server = Recorder::json("{}").await;
    let client = client_of(&server);

    for file in ["../../../tasks/x", "a/../../../x", ".."] {
        let result = client.diff_session_file("s1", file, None).await;
        let seen = server.take();
        log.seen(&format!("diff_session_file(\"s1\", {file:?})"), &seen);
        assert!(result.is_err(), "file {file:?} is refused {}", log.at());
        assert!(seen.is_empty(), "file {file:?} sent nothing {}", log.at());
    }
    for (file, target) in [
        ("src/a b.rs", "/api/v1/sessions/s1/diff/src/a%20b.rs"),
        ("a/../b.rs", "/api/v1/sessions/s1/diff/b.rs"),
        ("%2e%2e/x", "/api/v1/sessions/s1/diff/%252e%252e/x"),
        ("dir/x?y#z", "/api/v1/sessions/s1/diff/dir/x%3Fy%23z"),
    ] {
        let _ = client.diff_session_file("s1", file, None).await;
        let seen = server.take();
        log.seen(&format!("diff_session_file(\"s1\", {file:?})"), &seen);
        assert_eq!(seen.len(), 1, "file {file:?} sent one request {}", log.at());
        assert_eq!(seen[0].target, target, "file {file:?} {}", log.at());
    }

    for route in [
        "/api/v1/sessions/../../admin/events",
        "/api/v1/sessions/%2e%2e/events",
        "/api/v1/sessions/s1/.%2E/x",
    ] {
        let result = client.open_event_stream(route).await;
        let seen = server.take();
        log.seen(&format!("open_event_stream({route:?})"), &seen);
        assert!(result.is_err(), "route {route:?} is refused {}", log.at());
        assert!(seen.is_empty(), "route {route:?} sent nothing {}", log.at());
    }
}

/// #695: a query value stays one value: `&`, `=` and `#` inside it cannot add
/// a parameter or cut the query.
#[tokio::test]
async fn typed_call_query_values_stay_one_value() {
    let mut log = TestLog::new("typed_call_query_values_stay_one_value");
    let server = Recorder::json("[]").await;
    let client = client_of(&server);

    let _ = client.list_projects(Some("t1&admin=1#x")).await;
    let seen = server.take();
    log.seen("list_projects(Some(\"t1&admin=1#x\"))", &seen);
    assert_eq!(seen.len(), 1, "{}", log.at());
    assert_eq!(
        seen[0].target,
        "/api/v1/projects?tenantId=t1%26admin%3D1%23x",
        "{}",
        log.at()
    );

    let _ = client.export_conversation("s/1", Some("md&raw=1")).await;
    let seen = server.take();
    log.seen("export_conversation(\"s/1\", Some(\"md&raw=1\"))", &seen);
    assert_eq!(seen.len(), 1, "{}", log.at());
    assert_eq!(
        seen[0].target,
        "/api/v1/sessions/s%2F1/conversation?format=md%26raw%3D1",
        "{}",
        log.at()
    );
}

/// #696: a URL as the path of a generic call is refused before anything is
/// sent, whichever server it names; the credential reaches only the
/// configured origin, through a path on it.
#[tokio::test]
async fn generic_calls_refuse_urls_and_keep_the_credential_home() {
    let mut log = TestLog::new("generic_calls_refuse_urls_and_keep_the_credential_home");
    let home = Recorder::json("{\"ok\":true}").await;
    let foreign = Recorder::json("{\"ok\":true}").await;
    let client = client_of(&home);
    let foreign_authority = foreign.origin.trim_start_matches("http://").to_string();

    let urls = [
        format!("{}/api/v1/steal", foreign.origin),
        format!("//{foreign_authority}/api/v1/steal"),
        format!("\\\\{foreign_authority}\\api\\v1\\steal"),
        format!(" http://{foreign_authority}/api/v1/steal"),
        format!("{}/api/v1/health", home.origin),
    ];
    for url in &urls {
        let get = client.get_json::<Value>(url).await;
        let post = client.post_json::<Value, _>(url, &serde_json::json!({})).await;
        let with_headers = client
            .request_json_with_headers::<Value, Value>(Method::GET, url, HeaderMap::new(), None)
            .await;
        let stream = client.open_event_stream(url).await;
        log.note(format!(
            "{url:?}: get={get:?} post={post:?} with_headers={with_headers:?} stream_ok={}",
            stream.is_ok()
        ));
        for (call, refused) in [
            ("get_json", get.is_err()),
            ("post_json", post.is_err()),
            ("request_json_with_headers", with_headers.is_err()),
            ("open_event_stream", stream.is_err()),
        ] {
            assert!(refused, "{call}({url:?}) is refused {}", log.at());
        }
    }
    let foreign_seen = foreign.take();
    let home_seen = home.take();
    log.seen("foreign", &foreign_seen);
    log.seen("home", &home_seen);
    assert!(
        foreign_seen.is_empty(),
        "nothing reached the foreign origin {}",
        log.at()
    );
    assert!(
        home_seen.is_empty(),
        "a refused URL sends nothing {}",
        log.at()
    );

    let health: Value = client.get_json("/api/v1/health").await.expect("a path on the server");
    assert_eq!(health["ok"], true, "{}", log.at());
    let seen = home.take();
    log.seen("home after get_json(\"/api/v1/health\")", &seen);
    assert_eq!(seen.len(), 1, "{}", log.at());
    assert_eq!(seen[0].target, "/api/v1/health", "{}", log.at());
    assert_eq!(
        seen[0].authorization.as_deref(),
        Some(format!("Bearer {CREDENTIAL}").as_str()),
        "the configured origin gets the credential {}",
        log.at()
    );
}

/// #696: a redirect to another origin is not followed, so neither the
/// request nor its credential reaches it; a redirect on the same origin is
/// followed with the credential, as before.
#[tokio::test]
async fn redirects_never_leave_the_configured_origin() {
    let mut log = TestLog::new("redirects_never_leave_the_configured_origin");
    let foreign = Recorder::json("{\"ok\":true}").await;
    let to_foreign = format!("{}/api/v1/landing", foreign.origin);
    let home = Recorder::start(Arc::new(move |seen: &Seen| match seen.target.as_str() {
        "/api/v1/moved" => redirect_response("/api/v1/landing"),
        "/api/v1/landing" => json_response("{\"ok\":true}"),
        _ => redirect_response(&to_foreign),
    }))
    .await;
    let client = client_of(&home);

    let away = client.get_json::<Value>("/api/v1/away").await;
    let typed = client.get_session("s1").await;
    let posted = client.post_json::<Value, _>("/api/v1/away", &serde_json::json!({"x": 1})).await;
    log.note(format!("away={away:?} typed={typed:?} posted={posted:?}"));
    let foreign_seen = foreign.take();
    log.seen("foreign", &foreign_seen);
    log.seen("home", &home.take());
    assert!(
        away.is_err(),
        "a redirect elsewhere is the caller's 3xx {}",
        log.at()
    );
    assert!(
        foreign_seen.is_empty(),
        "no request followed the redirect to the foreign origin {}",
        log.at()
    );

    let moved: Value = client.get_json("/api/v1/moved").await.expect("a same-origin redirect");
    assert_eq!(moved["ok"], true, "{}", log.at());
    let seen = home.take();
    log.seen("home after get_json(\"/api/v1/moved\")", &seen);
    assert_eq!(seen.len(), 2, "{}", log.at());
    assert_eq!(seen[1].target, "/api/v1/landing", "{}", log.at());
    assert_eq!(
        seen[1].authorization.as_deref(),
        Some(format!("Bearer {CREDENTIAL}").as_str()),
        "the same-origin redirect keeps the credential {}",
        log.at()
    );
}

/// #696: the session-event stream (eventsource-client, which sends its
/// headers on to any redirect target) follows no redirect, so a `307` to
/// another origin never carries the credential there.
#[tokio::test]
async fn session_event_stream_follows_no_redirect_elsewhere() {
    let mut log = TestLog::new("session_event_stream_follows_no_redirect_elsewhere");
    let foreign = Recorder::json("{}").await;
    let to_foreign = format!("{}/api/v1/sessions/s1/events", foreign.origin);
    let home = Recorder::start(Arc::new(move |_: &Seen| redirect_response(&to_foreign))).await;
    let client = client_of(&home);

    match client.stream_session_events("s1").await {
        Ok(mut stream) => {
            let first = tokio::time::timeout(Duration::from_secs(10), stream.next()).await;
            log.note(format!("first item: {first:?}"));
        }
        Err(error) => log.note(format!("connect: {error}")),
    }
    // A redirect would have been followed before the stream's first item;
    // allow a moment for a late connection all the same.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let foreign_seen = foreign.take();
    let home_seen = home.take();
    log.seen("foreign", &foreign_seen);
    log.seen("home", &home_seen);
    assert!(
        !home_seen.is_empty(),
        "the stream connected to its server {}",
        log.at()
    );
    assert!(
        foreign_seen.iter().all(|seen| seen.authorization.is_none()),
        "the credential never reached the foreign origin {}",
        log.at()
    );
    assert!(
        foreign_seen.is_empty(),
        "the stream did not follow the redirect {}",
        log.at()
    );
}
