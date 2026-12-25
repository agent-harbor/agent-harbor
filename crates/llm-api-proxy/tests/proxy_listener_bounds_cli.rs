// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `llm-api-proxy proxy` command serves with the default bounds of its
//! listener (`specs/Remote-LLM-Proxy.md` § "Client authentication of the
//! forwarding proxy", "Listener bounds").
//!
//! These tests run the real binary and talk to it over real loopback
//! sockets, so they prove that the command wires the bounds in; what each
//! bound does, with short limits, is `tests/proxy_listener_bounds.rs`.
//! Nothing is mocked. No request reaches a provider: the only route used is
//! one the proxy does not have (`404`), and the provider key is a throwaway
//! value.

#[path = "support/remote_proxy.rs"]
mod support;

use support::*;

const CLIENT_TOKEN: &str = "ahcl_test_listener_bounds_token_0001";
/// The default head deadline and bound on connections not admitted yet
/// (`ForwardingLimits::default`), written out: a changed default must be a
/// decision, not a side effect.
const DEFAULT_HEAD_DEADLINE: Duration = Duration::from_secs(10);
const DEFAULT_MAX_UNADMITTED: usize = 256;

/// The real `proxy` process, killed when dropped.
struct ForwardingProxy {
    child: Child,
    addr: SocketAddr,
    dir: tempfile::TempDir,
}

impl Drop for ForwardingProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ForwardingProxy {
    async fn start(log: &mut TestLog, extra: &[String]) -> Self {
        Self::start_as(log, Command::new(proxy_binary()), extra).await
    }

    /// With `command` as the start of the command line that runs the proxy.
    async fn start_as(log: &mut TestLog, mut command: Command, extra: &[String]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let stdout = dir.path().join("proxy.stdout");
        let stderr = dir.path().join("proxy.stderr");
        for (name, _) in std::env::vars_os() {
            let ambient = name.to_str().is_some_and(|name| {
                ["AH_", "ANTHROPIC_", "OPENAI_", "OPENROUTER_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            });
            if ambient {
                command.env_remove(name);
            }
        }
        let child = command
            .current_dir(dir.path())
            .args(["proxy", "--port", "0", "--provider", "anthropic"])
            .args(["--api-key", "invented-unused-default-provider-key"])
            .args(extra)
            .env("RUST_LOG", "info")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout).expect("stdout file"))
            .stderr(std::fs::File::create(&stderr).expect("stderr file"))
            .spawn()
            .expect("spawn llm-api-proxy proxy");
        let mut proxy = Self {
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            dir,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let logged = std::fs::read_to_string(&stdout).unwrap_or_default();
            if let Some(port) = logged.lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                proxy.addr.set_port(port);
                return proxy;
            }
            let exited = matches!(proxy.child.try_wait(), Ok(Some(_)));
            if exited || tokio::time::Instant::now() > deadline {
                let errors = std::fs::read_to_string(&stderr).unwrap_or_default();
                log.fail(format!("the proxy did not start: {errors}"));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// What the proxy has logged so far.
    fn logged(&self) -> String {
        ["proxy.stdout", "proxy.stderr"]
            .map(|name| std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default())
            .concat()
    }

    async fn connect(&self) -> TcpStream {
        TcpStream::connect(self.addr).await.expect("connect to the proxy")
    }
}

/// Whether the peer closes `stream` within `within`, sending nothing.
async fn closes_within(stream: &mut TcpStream, within: Duration) -> bool {
    let mut byte = [0_u8; 1];
    // A reset is a close too.
    matches!(
        timeout(within, stream.read(&mut byte)).await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

/// The status of one `HEAD` request sent on `stream`, whose answer has no
/// body; the connection is left as the server leaves it.
async fn status_of(stream: &mut TcpStream, request: &str) -> Option<u16> {
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = timeout(STEP_TIMEOUT, stream.read(&mut chunk)).await.ok()?.ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&chunk[..read]);
    }
    Some(parse_response(&raw).status)
}

/// The arguments that have the proxy ask for [`CLIENT_TOKEN`], whose hash is
/// written to `dir`.
fn with_client_token(dir: &Path) -> [String; 2] {
    let hashes = dir.join("client-token-hashes");
    let line = format!("{} ci\n", DeviceToken::new(CLIENT_TOKEN).sha256_hex());
    std::fs::write(&hashes, line).expect("write client hashes");
    [
        "--client-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]
}

fn unrouted(token: Option<&str>) -> String {
    let auth = token
        .map(|token| format!("proxy-authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    format!("HEAD /no-such-route HTTP/1.1\r\nhost: localhost\r\n{auth}\r\n")
}

/// A connection that never sends a request is closed at the default head
/// deadline, and not before it.
#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_command_closes_a_silent_connection_at_its_head_deadline() {
    let mut log = TestLog::new("proxy_bounds_cli_silent");
    let proxy = ForwardingProxy::start(&mut log, &[]).await;
    let mut silent = proxy.connect().await;
    let opened = tokio::time::Instant::now();
    let closed = closes_within(&mut silent, DEFAULT_HEAD_DEADLINE * 2).await;
    let held = opened.elapsed();
    log.check(
        closed,
        format!("the silent connection is closed ({held:?})"),
    );
    log.check(
        held >= DEFAULT_HEAD_DEADLINE - Duration::from_secs(1),
        format!("it had its whole deadline ({held:?})"),
    );
    // Negative control: the proxy still serves.
    let mut stream = proxy.connect().await;
    let status = status_of(&mut stream, &unrouted(None)).await;
    log.check(
        status == Some(404),
        format!("a request is served ({status:?})"),
    );
}

/// Silent connections take at most the default number of slots; a client
/// already admitted is served meanwhile, and a new one once they ran out of
/// time.
#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_command_caps_connections_that_have_not_authenticated() {
    let mut log = TestLog::new("proxy_bounds_cli_cap");
    let work = tempfile::tempdir().expect("tempdir");
    let proxy = ForwardingProxy::start(&mut log, &with_client_token(work.path())).await;

    let mut admitted = proxy.connect().await;
    let status = status_of(&mut admitted, &unrouted(Some(CLIENT_TOKEN))).await;
    log.check(
        status == Some(404),
        format!("the client is admitted ({status:?})"),
    );

    let mut silent = Vec::with_capacity(DEFAULT_MAX_UNADMITTED);
    for _ in 0..DEFAULT_MAX_UNADMITTED {
        silent.push(proxy.connect().await);
    }
    let mut over = proxy.connect().await;
    log.check(
        closes_within(&mut over, DEFAULT_HEAD_DEADLINE / 3).await,
        "a connection over the bound is closed at once",
    );
    // Anti-vacuity: the silent ones are still held, so it was the bound.
    log.check(
        !closes_within(&mut silent[0], Duration::from_millis(100)).await,
        "the connections within the bound are still open",
    );
    let again = status_of(&mut admitted, &unrouted(Some(CLIENT_TOKEN))).await;
    log.check(
        again == Some(404),
        format!("the admitted client's connection still serves ({again:?})"),
    );

    let freed = closes_within(
        silent.last_mut().expect("a silent connection"),
        DEFAULT_HEAD_DEADLINE * 2,
    )
    .await;
    log.check(freed, "the silent connections run out of time");
    let mut next = proxy.connect().await;
    let status = status_of(&mut next, &unrouted(Some(CLIENT_TOKEN))).await;
    log.check(
        status == Some(404),
        format!("a new client is served ({status:?})"),
    );
}

/// A refused request closes its connection also when the connection had an
/// admitted one before.
#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_command_closes_an_admitted_connection_on_a_refused_request() {
    let mut log = TestLog::new("proxy_bounds_cli_refused");
    let work = tempfile::tempdir().expect("tempdir");
    let proxy = ForwardingProxy::start(&mut log, &with_client_token(work.path())).await;
    let mut stream = proxy.connect().await;
    for turn in ["first", "second"] {
        let status = status_of(&mut stream, &unrouted(Some(CLIENT_TOKEN))).await;
        log.check(status == Some(404), format!("{turn}: {status:?}"));
    }
    let status = status_of(&mut stream, &unrouted(None)).await;
    log.check(status == Some(401), format!("refused: {status:?}"));
    log.check(
        closes_within(&mut stream, DEFAULT_HEAD_DEADLINE).await,
        "the refusal closes the connection",
    );
}

/// With a descriptor limit too low for every slot, the proxy says so once,
/// serves as many connections as fit, and closes the ones over that.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_command_fits_its_slots_to_the_descriptor_limit() {
    /// Of 256 descriptors 128 are kept back; a connection may need two.
    const SLOTS: usize = 64;
    let mut log = TestLog::new("proxy_bounds_cli_descriptors");
    let mut command = Command::new("sh");
    command.args(["-c", "ulimit -n 256 && exec \"$0\" \"$@\""]).arg(proxy_binary());
    let proxy = ForwardingProxy::start_as(&mut log, command, &[]).await;
    let mut clients = Vec::with_capacity(SLOTS);
    for client in 0..SLOTS {
        let mut stream = proxy.connect().await;
        let status = status_of(&mut stream, &unrouted(None)).await;
        log.check(status == Some(404), format!("client {client}: {status:?}"));
        clients.push(stream);
    }
    let mut over = proxy.connect().await;
    let status = status_of(&mut over, &unrouted(None)).await;
    log.check(status.is_none(), format!("one over the slots: {status:?}"));
    let status = status_of(&mut clients[0], &unrouted(None)).await;
    log.check(
        status == Some(404),
        format!("those within them are served on ({status:?})"),
    );
    // Read last: it was logged before the first client was served, and once.
    let logged = proxy.logged();
    let said = logged
        .lines()
        .filter(|line| line.contains("llm_proxy_slots_lowered"))
        .collect::<Vec<_>>();
    log.check(
        matches!(said[..], [line] if line.contains("max_connections=64")
            && line.contains("max_unadmitted_connections=32")),
        format!("one line: {said:?}"),
    );
}
