// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the credential shim's writer and channel against fake OpenCode
//! and Goose login stores in temporary homes. No real login is read or
//! written: every token below is a fake, and every home a temporary
//! directory.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::sync::Mutex;

use sha2::Digest as _;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

use super::*;

const SESSION: &str = "cs-test-session";
/// A fake token: no test may find it in a log line, a `Debug` or an answer.
const FAKE_SECRET: &str = "fake-secret-access-token-for-the-shim-test";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-27T09:00:00Z")
        .expect("time")
        .with_timezone(&Utc)
}

fn key() -> ShimKey {
    ShimKey::from_text("fake-shim-key-0123456789abcdef")
}

fn chatgpt(account_id: &str) -> PlaceholderDescriptor {
    PlaceholderDescriptor::CodexChatgpt {
        account_id: Some(account_id.to_string()),
        plan_type: Some("plus".to_string()),
    }
}

fn order(generation: u64, files: Vec<OrderFile>) -> SwitchOrder {
    SwitchOrder {
        session: SESSION.to_string(),
        key: key(),
        generation,
        account: "account-b".to_string(),
        method: NATIVE_FILE_METHOD.to_string(),
        files,
        deadline_ms: 2000,
    }
}

fn write_file(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, text).expect("write");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o7777
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read")).expect("json")
}

fn temp_files(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .expect("dir")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".ah-switch."))
        .collect()
}

/// A fake OpenCode store: account A's ChatGPT login and another provider's
/// key in `auth.json`, mode `0640`.
fn opencode_home() -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().expect("home");
    let auth = home.path().join(".local/share/opencode/auth.json");
    write_file(
        &auth,
        &json!({
            "openai": {"type": "oauth", "refresh": "fake-refresh-a", "access": "fake-access-a",
                       "expires": 1, "accountId": "acct-a"},
            "anthropic": {"type": "api", "key": "fake-anthropic-key"},
        })
        .to_string(),
        0o640,
    );
    (home, auth)
}

#[test]
fn opencode_m1_rewrite_replaces_only_its_entry_atomically_and_keeps_the_mode() {
    let (home, auth) = opencode_home();
    let inode_before = fs::metadata(&auth).expect("metadata").ino();
    let files = placeholder_switch_files(
        AgentSoftware::Opencode,
        ConfigRoot::Home,
        &chatgpt("acct-b"),
        now(),
    )
    .expect("OpenCode's ChatGPT login has a native-file switch");
    let mut writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");

    let answer = writer.apply(&order(1, files));
    let ShimMessage::Switched {
        generation,
        written,
        ..
    } = answer
    else {
        panic!("not switched: {answer:?}");
    };
    assert_eq!(generation, 1);
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].path, ".local/share/opencode/auth.json");
    let bytes = fs::read(&auth).expect("read");
    assert_eq!(written[0].sha256, hex::encode(Sha256::digest(&bytes)));

    let stored = read_json(&auth);
    assert_eq!(
        stored["openai"]["accountId"], "acct-b",
        "the new account's login"
    );
    assert_eq!(stored["openai"]["type"], "oauth");
    assert_eq!(
        stored["openai"]["refresh"],
        crate::held_placeholder::PLACEHOLDER_REFRESH_TOKEN,
        "a placeholder, never a real refresh token"
    );
    assert_eq!(
        stored["anthropic"],
        json!({"type": "api", "key": "fake-anthropic-key"}),
        "the entries the shim does not own are kept"
    );
    assert_eq!(mode_of(&auth), 0o640, "the target's mode is kept");
    assert_ne!(
        fs::metadata(&auth).expect("metadata").ino(),
        inode_before,
        "replaced by a rename, never rewritten in place"
    );
    assert!(
        temp_files(auth.parent().expect("dir")).is_empty(),
        "no temporary file is left"
    );
}

#[test]
fn goose_m1_rewrite_replaces_tokens_json_whole_under_either_root() {
    for (root, relative) in [
        (ConfigRoot::Home, ".config/goose/chatgpt_codex/tokens.json"),
        (
            ConfigRoot::GoosePathRoot,
            "config/chatgpt_codex/tokens.json",
        ),
    ] {
        let home = tempfile::tempdir().expect("home");
        let tokens = home.path().join(relative);
        write_file(
            &tokens,
            &json!({"access_token": "fake-access-a", "refresh_token": "fake-refresh-a",
                    "id_token": "fake-id-a", "expires_at": "2026-10-27T10:00:00Z",
                    "account_id": "acct-a", "stale_field": true})
            .to_string(),
            0o600,
        );
        let files = placeholder_switch_files(AgentSoftware::Goose, root, &chatgpt("acct-b"), now())
            .expect("Goose's ChatGPT login has a native-file switch");
        assert_eq!(files[0].path, relative);
        let mut writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");
        let answer = writer.apply(&order(7, files));
        assert!(
            matches!(answer, ShimMessage::Switched { generation: 7, .. }),
            "{answer:?}"
        );
        let stored = read_json(&tokens);
        assert_eq!(stored["account_id"], "acct-b");
        assert_eq!(
            stored["refresh_token"],
            crate::held_placeholder::PLACEHOLDER_REFRESH_TOKEN
        );
        assert!(
            stored.get("stale_field").is_none(),
            "Goose's file is replaced whole"
        );
        assert_eq!(mode_of(&tokens), 0o600);
        assert!(temp_files(tokens.parent().expect("dir")).is_empty());
    }
}

#[test]
fn a_missing_login_file_is_created_with_the_ordered_mode_and_private_directories() {
    let home = tempfile::tempdir().expect("home");
    let files = placeholder_switch_files(
        AgentSoftware::Goose,
        ConfigRoot::Home,
        &chatgpt("acct-b"),
        now(),
    )
    .expect("files");
    let mut writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");
    let answer = writer.apply(&order(1, files));
    assert!(matches!(answer, ShimMessage::Switched { .. }), "{answer:?}");
    let tokens = home.path().join(".config/goose/chatgpt_codex/tokens.json");
    assert_eq!(mode_of(&tokens), 0o600);
    assert_eq!(
        mode_of(&home.path().join(".config/goose/chatgpt_codex")),
        0o700
    );
}

/// Every refusal answers `failed` and changes no file.
#[test]
fn refused_orders_change_no_file() {
    let (home, auth) = opencode_home();
    let outside = tempfile::tempdir().expect("outside");
    std::os::unix::fs::symlink(outside.path(), home.path().join("escape")).expect("symlink");
    std::os::unix::fs::symlink(
        outside.path().join("target.json"),
        home.path().join("linked.json"),
    )
    .expect("symlink");
    fs::write(outside.path().join("target.json"), "{}").expect("outside file");
    let before = fs::read(&auth).expect("read");
    let opencode_file = |path: &str| OrderFile {
        path: path.to_string(),
        mode: "0600".to_string(),
        merge: FileMerge::Entries,
        lock: None,
        document: json!({"openai": {"type": "oauth", "access": FAKE_SECRET}}),
    };
    let mut writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");
    // An accepted order first, so a stale generation can be refused.
    let accepted = writer.apply(&order(5, vec![opencode_file("accepted.json")]));
    assert!(
        matches!(accepted, ShimMessage::Switched { .. }),
        "{accepted:?}"
    );
    let accepted_bytes = fs::read(home.path().join("accepted.json")).expect("accepted");

    let path = ".local/share/opencode/auth.json";
    let mut wrong_session = order(6, vec![opencode_file(path)]);
    wrong_session.session = "cs-another-session".to_string();
    let mut wrong_key = order(6, vec![opencode_file(path)]);
    wrong_key.key = ShimKey::from_text("fake-shim-key-0123456789abcdeX");
    let mut other_method = order(6, vec![opencode_file(path)]);
    other_method.method = "programmatic".to_string();
    let mut bad_mode = opencode_file("new.json");
    bad_mode.mode = "0999".to_string();
    let mut not_object = opencode_file(path);
    not_object.document = json!(["not", "an", "object"]);
    let cases: Vec<(&str, SwitchOrder)> = vec![
        ("wrong_session", wrong_session),
        ("bad_key", wrong_key),
        ("stale_generation", order(4, vec![opencode_file(path)])),
        (
            "stale_generation",
            order(5, vec![opencode_file("accepted.json")]),
        ),
        ("unsupported_method", other_method),
        ("no_files", order(6, Vec::new())),
        ("invalid_path", order(6, vec![opencode_file("/etc/passwd")])),
        (
            "invalid_path",
            order(6, vec![opencode_file("../outside.json")]),
        ),
        (
            "invalid_path",
            order(6, vec![opencode_file(".local/../../outside.json")]),
        ),
        ("invalid_path", order(6, vec![opencode_file("")])),
        (
            "path_escapes_root",
            order(6, vec![opencode_file("escape/auth.json")]),
        ),
        (
            "path_escapes_root",
            order(6, vec![opencode_file("escape/new/dir/auth.json")]),
        ),
        (
            "not_a_regular_file",
            order(6, vec![opencode_file("linked.json")]),
        ),
        (
            "not_a_regular_file",
            order(6, vec![opencode_file(".local")]),
        ),
        ("invalid_mode", order(6, vec![bad_mode])),
        ("not_an_object", order(6, vec![not_object])),
        // One bad file refuses the whole order: the good one is not written.
        (
            "invalid_path",
            order(
                6,
                vec![opencode_file(path), opencode_file("../outside.json")],
            ),
        ),
    ];
    for (code, refused) in cases {
        let answer = writer.apply(&refused);
        let ShimMessage::Failed { reason, .. } = &answer else {
            panic!("{code}: not refused: {answer:?}");
        };
        assert!(reason.starts_with(code), "{code}: {reason}");
        assert!(!reason.contains(FAKE_SECRET), "{code}: {reason}");
        assert_eq!(
            fs::read(&auth).expect("read"),
            before,
            "{code}: auth.json changed"
        );
    }
    assert_eq!(
        fs::read(outside.path().join("target.json")).expect("outside"),
        b"{}"
    );
    assert!(!outside.path().join("auth.json").exists());
    assert!(
        !outside.path().join("new").exists(),
        "no directory created outside"
    );
    assert_eq!(
        fs::read(home.path().join("accepted.json")).expect("accepted"),
        accepted_bytes
    );
    assert_eq!(writer.newest_generation(), Some(5));

    // A corrupt shared file is not clobbered by an entries merge.
    fs::write(&auth, "not json").expect("corrupt");
    let answer = writer.apply(&order(6, vec![opencode_file(path)]));
    assert!(
        matches!(&answer, ShimMessage::Failed { reason, .. } if reason.starts_with("not_an_object")),
        "{answer:?}"
    );
    assert_eq!(fs::read(&auth).expect("read"), b"not json");
}

/// A `Write` the test subscriber logs into.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn no_secret_reaches_a_log_line_a_debug_or_an_answer() {
    let logs = LogBuffer::default();
    let make_writer = {
        let logs = logs.clone();
        move || logs.clone()
    };
    let subscriber = tracing_subscriber::fmt()
        .with_writer(make_writer)
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let (home, _auth) = opencode_home();
    let secret_file = OrderFile {
        path: ".local/share/opencode/auth.json".to_string(),
        mode: "0600".to_string(),
        merge: FileMerge::Entries,
        lock: None,
        document: json!({"openai": {"type": "oauth", "access": FAKE_SECRET, "refresh": FAKE_SECRET}}),
    };
    let accepted = order(1, vec![secret_file.clone()]);
    let mut refused = order(2, vec![secret_file.clone()]);
    refused.key = ShimKey::from_text("fake-wrong-key");
    let answers = tracing::subscriber::with_default(subscriber, || {
        let mut writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");
        vec![writer.apply(&accepted), writer.apply(&refused)]
    });
    assert!(matches!(answers[0], ShimMessage::Switched { .. }));
    assert!(matches!(answers[1], ShimMessage::Failed { .. }));
    let logged = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("utf-8");
    assert!(
        logged.contains("credential shim wrote"),
        "the write is logged: {logged}"
    );
    assert!(
        logged.contains("bad_key"),
        "the refusal is logged: {logged}"
    );
    let key_text = "fake-shim-key-0123456789abcdef";
    for (what, text) in [
        ("log", logged),
        ("order debug", format!("{accepted:?}")),
        ("answers", serde_json::to_string(&answers).expect("json")),
        ("answers debug", format!("{answers:?}")),
        ("key debug", format!("{:?}", key())),
    ] {
        assert!(
            !text.contains(FAKE_SECRET),
            "{what} carries the token: {text}"
        );
        assert!(!text.contains(key_text), "{what} carries the key: {text}");
    }
}

#[test]
fn keys_match_only_themselves() {
    assert!(key().matches(&key()));
    assert!(!key().matches(&ShimKey::from_text("fake-shim-key-0123456789abcdeX")));
    assert!(!key().matches(&ShimKey::from_text("fake-shim-key")));
    assert!(!key().matches(&ShimKey::from_text("")));
    let generated = ShimKey::generate();
    assert!(generated.matches(&generated.clone()));
    assert!(!generated.matches(&ShimKey::generate()));
}

#[tokio::test]
async fn the_channel_round_trips_orders_over_a_socket() {
    let (home, auth) = opencode_home();
    let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
    let root = home.path().to_path_buf();
    let shim = tokio::spawn(async move {
        let mut writer = NativeLoginWriter::new(&root, SESSION, key()).expect("writer");
        let (reader, output) = shim_side.into_split();
        serve_shim_channel(reader, output, &mut writer).await
    });
    let (reader, writer) = proxy_side.into_split();
    let channel = LineShimChannel::new(
        ShimEndpoint {
            session: SESSION.to_string(),
            key: key(),
            agent: AgentSoftware::Opencode,
            version: Some("1.19.0".to_string()),
            root: ConfigRoot::Home,
        },
        reader,
        writer,
    );
    let files = |account: &str| {
        placeholder_switch_files(
            AgentSoftware::Opencode,
            ConfigRoot::Home,
            &chatgpt(account),
            now(),
        )
        .expect("files")
    };
    let answer = channel.order(order(1, files("acct-b"))).await.expect("answer");
    assert!(
        matches!(answer, ShimMessage::Switched { generation: 1, .. }),
        "{answer:?}"
    );
    assert_eq!(read_json(&auth)["openai"]["accountId"], "acct-b");

    // A delayed older order never undoes the newer switch.
    let answer = channel.order(order(3, files("acct-c"))).await.expect("answer");
    assert!(
        matches!(answer, ShimMessage::Switched { generation: 3, .. }),
        "{answer:?}"
    );
    let answer = channel.order(order(2, files("acct-b"))).await.expect("answer");
    assert!(
        matches!(&answer, ShimMessage::Failed { generation: 2, reason, .. } if reason.starts_with("stale_generation")),
        "{answer:?}"
    );
    assert_eq!(read_json(&auth)["openai"]["accountId"], "acct-c");

    drop(channel);
    shim.await.expect("shim task").expect("the shim ends with the stream");
}

#[tokio::test]
async fn the_shim_answers_a_line_that_is_no_order_without_writing() {
    let (home, auth) = opencode_home();
    let before = fs::read(&auth).expect("read");
    let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
    let root = home.path().to_path_buf();
    let shim = tokio::spawn(async move {
        let mut writer = NativeLoginWriter::new(&root, SESSION, key()).expect("writer");
        let (reader, output) = shim_side.into_split();
        serve_shim_channel(reader, output, &mut writer).await
    });
    let (reader, mut writer) = proxy_side.into_split();
    let mut lines = BufReader::new(reader);
    let oversized = format!("{}\n", "x".repeat(MAX_LINE_BYTES + 10));
    for line in [
        "not json\n",
        "{\"type\":\"switched\",\"session\":\"s\",\"generation\":1,\"written\":[]}\n",
        &oversized,
    ] {
        writer.write_all(line.as_bytes()).await.expect("send");
        let mut answer = String::new();
        lines.read_line(&mut answer).await.expect("answer");
        let answer: ShimMessage = serde_json::from_str(&answer).expect("an answer");
        assert!(
            matches!(&answer, ShimMessage::Failed { generation: 0, reason, .. } if reason.starts_with("bad_message")),
            "{answer:?}"
        );
    }
    // An order whose file has a field this shim does not know (as an older
    // shim sees grok's `lock`) is refused as a whole and writes nothing, so
    // the proxy substitutes the request instead of sending M1′'s `401`.
    let files = placeholder_switch_files(
        AgentSoftware::Opencode,
        ConfigRoot::Home,
        &chatgpt("acct-b"),
        now(),
    )
    .expect("files");
    let mut unknown = serde_json::to_value(ShimMessage::Switch(order(1, files))).expect("an order");
    unknown["files"][0]["a_field_from_a_newer_proxy"] = serde_json::json!("auth.json.lock");
    let line = format!("{unknown}\n");
    writer.write_all(line.as_bytes()).await.expect("send");
    let mut answer = String::new();
    lines.read_line(&mut answer).await.expect("answer");
    let answer: ShimMessage = serde_json::from_str(&answer).expect("an answer");
    assert!(
        matches!(&answer, ShimMessage::Failed { generation: 0, reason, .. } if reason.starts_with("bad_message")),
        "{answer:?}"
    );
    assert_eq!(fs::read(&auth).expect("read"), before);
    drop(writer);
    drop(lines);
    shim.await.expect("shim task").expect("ends");
}

#[test]
fn only_measured_native_file_logins_get_switch_files() {
    for agent in [
        AgentSoftware::Claude,
        AgentSoftware::Grok,
        AgentSoftware::Codex,
        AgentSoftware::Gemini,
        AgentSoftware::AntiGravity,
        AgentSoftware::CursorCli,
        AgentSoftware::Amp,
    ] {
        assert!(
            placeholder_switch_files(agent, ConfigRoot::Home, &chatgpt("acct-b"), now()).is_none(),
            "{agent:?}"
        );
    }
    // OpenCode's and Goose's other logins were not measured.
    let supergrok = PlaceholderDescriptor::GrokOidc {
        issuer: "https://auth.x.ai".to_string(),
        client_id: "fake-client".to_string(),
    };
    let zen = PlaceholderDescriptor::OpencodeKey {
        provider: "opencode".to_string(),
    };
    for descriptor in [&supergrok, &zen] {
        assert!(
            placeholder_switch_files(AgentSoftware::Opencode, ConfigRoot::Home, descriptor, now())
                .is_none()
        );
        assert!(
            placeholder_switch_files(AgentSoftware::Goose, ConfigRoot::Home, descriptor, now())
                .is_none()
        );
    }
    // OpenCode has no GOOSE_PATH_ROOT layout.
    assert!(
        placeholder_switch_files(
            AgentSoftware::Opencode,
            ConfigRoot::GoosePathRoot,
            &chatgpt("acct-b"),
            now()
        )
        .is_none()
    );
}

#[test]
fn a_switch_is_observable_only_by_a_distinct_account_id() {
    assert_eq!(
        switch_identity(&chatgpt("acct-b")),
        Some(("chatgpt-account-id", "acct-b".to_string()))
    );
    assert_eq!(
        switch_identity(&chatgpt(CODEX_PLACEHOLDER_ACCOUNT_ID)),
        None
    );
    assert_eq!(
        switch_identity(&PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: None
        }),
        None
    );
}

/// The answer is what the measurements faulted with: OpenCode and Goose
/// retried this `503` (and read the new login), with no `Retry-After`.
#[test]
fn the_m1_answer_has_the_measured_shape() {
    for agent in [AgentSoftware::Opencode, AgentSoftware::Goose] {
        let answer = retryable_answer(agent, 503);
        assert_eq!(answer.status, 503);
        assert_eq!(answer.content_type, "application/json");
        let body: Value = serde_json::from_slice(&answer.body).expect("json");
        assert_eq!(
            body,
            json!({"error": {"message": "The server is temporarily unavailable; retry.",
                             "type": "server_error", "code": "server_unavailable"}})
        );
    }
    let claude: Value =
        serde_json::from_slice(&retryable_answer(AgentSoftware::Claude, 529).body).expect("json");
    assert_eq!(claude["error"]["type"], "overloaded_error");
    let gemini: Value =
        serde_json::from_slice(&retryable_answer(AgentSoftware::Gemini, 503).body).expect("json");
    assert_eq!(gemini["error"]["status"], "UNAVAILABLE");
}

/// Every entry under `dir`, recursively, as relative paths: what a refused
/// order must leave exactly as it was.
fn tree(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).expect("dir").filter_map(Result::ok) {
            let path = entry.path();
            found.push(path.strip_prefix(dir).expect("inside").to_string_lossy().into_owned());
            if entry.file_type().expect("type").is_dir() {
                pending.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A refused order creates no directory either: the checks of every file
/// run before the first directory of any file is made.
#[test]
fn a_refused_order_creates_no_directory() {
    let (home, _auth) = opencode_home();
    let before = tree(home.path());
    let file = |path: &str, document: Value| OrderFile {
        path: path.to_string(),
        mode: "0600".to_string(),
        merge: FileMerge::Entries,
        lock: None,
        document,
    };
    let mut writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");
    for (code, files) in [
        (
            "invalid_path",
            vec![
                file("fresh/dir/auth.json", json!({"openai": {}})),
                file("../outside.json", json!({"openai": {}})),
            ],
        ),
        (
            "not_an_object",
            vec![file(
                "fresh/other/auth.json",
                json!(["not", "an", "object"]),
            )],
        ),
        (
            "invalid_mode",
            vec![OrderFile {
                mode: "9".to_string(),
                ..file("fresh/third/auth.json", json!({}))
            }],
        ),
    ] {
        let answer = writer.apply(&order(1, files));
        assert!(
            matches!(&answer, ShimMessage::Failed { reason, .. } if reason.starts_with(code)),
            "{code}: {answer:?}"
        );
        assert_eq!(tree(home.path()), before, "{code}: the home changed");
    }
}

/// A symbolic link anywhere in the path is refused, even one that resolves
/// inside the root: a link in a session home can be re-pointed by the agent
/// at any time, and a projected login linked into the session home is
/// exactly what the shim must not rewrite.
#[test]
fn a_link_in_the_path_is_refused_even_when_it_stays_inside_the_root() {
    let (home, auth) = opencode_home();
    std::os::unix::fs::symlink(
        home.path().join(".local/share"),
        home.path().join("share-link"),
    )
    .expect("symlink");
    let before = fs::read(&auth).expect("auth");
    let mut writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");
    let answer = writer.apply(&order(
        1,
        vec![OrderFile {
            path: "share-link/opencode/auth.json".to_string(),
            mode: "0600".to_string(),
            merge: FileMerge::Entries,
            lock: None,
            document: json!({"openai": {"type": "oauth"}}),
        }],
    ));
    assert!(
        matches!(&answer, ShimMessage::Failed { reason, .. } if reason.starts_with("path_escapes_root")),
        "{answer:?}"
    );
    assert_eq!(fs::read(&auth).expect("auth"), before);
}

/// The check and the write are not separated by a window: a directory of the
/// path replaced by a link to another directory after the order was
/// prepared (as an agent sharing the home could do) fails the write, and
/// nothing reaches the link's target.
#[test]
fn a_link_swapped_in_after_the_check_does_not_redirect_the_write() {
    let home = tempfile::tempdir().expect("home");
    let outside = tempfile::tempdir().expect("outside");
    let goose = home.path().join(".config/goose/chatgpt_codex");
    fs::create_dir_all(&goose).expect("dirs");
    let files = placeholder_switch_files(
        AgentSoftware::Goose,
        ConfigRoot::Home,
        &chatgpt("acct-b"),
        now(),
    )
    .expect("files");
    let writer = NativeLoginWriter::new(home.path(), SESSION, key()).expect("writer");
    let prepared = writer.prepare(&files[0]).expect("prepared");

    // The swap: `.config/goose` becomes a link to a directory outside.
    fs::remove_dir_all(home.path().join(".config/goose")).expect("remove");
    fs::create_dir_all(outside.path().join("chatgpt_codex")).expect("outside dirs");
    std::os::unix::fs::symlink(outside.path(), home.path().join(".config/goose")).expect("symlink");

    let refused = write_prepared(&writer.root_dir, &prepared).expect_err("refused");
    assert_eq!(refused.code(), "path_escapes_root", "{refused}");
    assert!(
        tree(outside.path()) == vec!["chatgpt_codex".to_string()],
        "nothing written outside: {:?}",
        tree(outside.path())
    );
}

/// The writer never takes the user's real home, or a directory containing
/// it, as its root: only a session's isolated home.
#[test]
fn the_real_home_or_an_ancestor_is_never_a_root() {
    let base = tempfile::tempdir().expect("base");
    let real_home = base.path().join("users/someone");
    let isolated = real_home.join(".local/share/agent-harbor/sessions/s1/home");
    fs::create_dir_all(&isolated).expect("dirs");
    // The real home's own agent login directories (a `GROK_HOME` or a
    // Claude Code secure-storage root pointed at the real login) are
    // refused too.
    let mut roots = vec![
        real_home.clone(),
        base.path().join("users"),
        base.path().to_path_buf(),
    ];
    for dir in [
        ".claude",
        ".grok",
        ".grok/sub",
        ".config/goose",
        ".local/share/opencode",
    ] {
        let login_dir = real_home.join(dir);
        fs::create_dir_all(&login_dir).expect("login dir");
        roots.push(login_dir);
    }
    for root in roots {
        let refused = NativeLoginWriter::with_host_home(&root, SESSION, key(), Some(&real_home))
            .expect_err("refused");
        assert_eq!(
            refused.kind(),
            io::ErrorKind::PermissionDenied,
            "{}",
            root.display()
        );
    }
    let writer = NativeLoginWriter::with_host_home(&isolated, SESSION, key(), Some(&real_home))
        .expect("an isolated home below the real one is a valid root");
    assert_eq!(
        writer.root(),
        fs::canonicalize(&isolated).expect("canonical")
    );
    // And the passwd entry's home of the user running the test, when it
    // exists, is refused by the public constructor.
    if let Some(home) = real_user_home().filter(|home| home.is_dir()) {
        let refused = NativeLoginWriter::new(&home, SESSION, key()).expect_err("refused");
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
    }
}

fn claude_placeholder() -> PlaceholderDescriptor {
    PlaceholderDescriptor::ClaudeAiOauth {
        scopes: vec!["user:inference".to_string(), "user:profile".to_string()],
        subscription_type: Some("max".to_string()),
        rate_limit_tier: Some("default_claude_max_20x".to_string()),
    }
}

fn grok_placeholder() -> PlaceholderDescriptor {
    PlaceholderDescriptor::GrokOidc {
        issuer: "https://auth.x.ai".to_string(),
        client_id: "fake-grok-client".to_string(),
    }
}

/// The bearer a request built from `token` carries.
fn bearer(token: &str) -> Vec<(String, String)> {
    vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("Authorization".to_string(), format!("Bearer {token}")),
    ]
}

/// M1′ for Claude Code (decision Q1): the order rewrites only the
/// `claudeAiOauth` entry of `.credentials.json` in the secure-storage
/// directory, atomically (a new inode, no temporary file left), keeping the
/// file's mode and its other entries (an MCP server's login). The written
/// access token is a fresh placeholder, which is the switch's identity: the
/// old token is not it, the new one is.
#[test]
fn claude_m1_prime_rewrites_its_oauth_entry_atomically_and_keeps_the_rest() {
    let dir = tempfile::tempdir().expect("secure storage");
    let credentials = dir.path().join(".credentials.json");
    let old_token = crate::held_placeholder::placeholder_access_token(now());
    write_file(
        &credentials,
        &json!({
            "claudeAiOauth": {"accessToken": old_token, "refreshToken": "ah-proxy-managed",
                              "expiresAt": 1, "scopes": ["user:inference"]},
            "mcpOAuth": {"server|fake": {"accessToken": "fake-mcp-token"}},
        })
        .to_string(),
        0o640,
    );
    let inode_before = fs::metadata(&credentials).expect("metadata").ino();
    let login = placeholder_switch_login(
        AgentSoftware::Claude,
        ConfigRoot::ClaudeSecureStorage,
        &claude_placeholder(),
        now(),
    )
    .expect("Claude Code's claude.ai login has an M1′ writer");
    assert_eq!(login.files.len(), 1);
    assert_eq!(login.files[0].path, ".credentials.json");
    assert_eq!(login.files[0].merge, FileMerge::Entries);
    let mut writer = NativeLoginWriter::new(dir.path(), SESSION, key()).expect("writer");
    let answer = writer.apply(&order(1, login.files.clone()));
    assert!(
        matches!(answer, ShimMessage::Switched { generation: 1, .. }),
        "{answer:?}"
    );

    let stored = read_json(&credentials);
    let oauth = &stored["claudeAiOauth"];
    let token = oauth["accessToken"].as_str().expect("accessToken");
    assert!(crate::held_placeholder::is_placeholder_token(token));
    assert_ne!(token, old_token);
    assert_eq!(oauth["refreshToken"], "ah-proxy-managed");
    assert_eq!(oauth["subscriptionType"], "max");
    assert_eq!(oauth["rateLimitTier"], "default_claude_max_20x");
    assert_eq!(oauth["scopes"], json!(["user:inference", "user:profile"]));
    assert!(
        oauth["expiresAt"].as_i64().expect("expiresAt")
            > now().timestamp_millis() + 300 * 24 * 3600 * 1000,
        "the placeholder is far from expiry, so Claude Code does not refresh it"
    );
    assert_eq!(
        stored["mcpOAuth"]["server|fake"]["accessToken"], "fake-mcp-token",
        "another entry of the file is kept"
    );
    assert_eq!(mode_of(&credentials), 0o640, "the file keeps its mode");
    assert_ne!(
        fs::metadata(&credentials).expect("metadata").ino(),
        inode_before,
        "replaced by a rename, never rewritten in place"
    );
    assert!(temp_files(dir.path()).is_empty());

    assert_eq!(login.identity.carried_by(&bearer(token)), Some(true));
    assert_eq!(login.identity.carried_by(&bearer(&old_token)), Some(false));
    assert_eq!(
        login.identity.carried_by(&[("accept".to_string(), "*/*".to_string())]),
        None
    );
    assert!(!format!("{:?}", login.identity).contains(token));
    // A login of a home places the file in `.claude`.
    let home = placeholder_switch_login(
        AgentSoftware::Claude,
        ConfigRoot::Home,
        &claude_placeholder(),
        now(),
    )
    .expect("home layout");
    assert_eq!(home.files[0].path, ".claude/.credentials.json");
    // A missing file is created with the order's mode.
    let fresh = tempfile::tempdir().expect("fresh");
    let mut writer = NativeLoginWriter::new(fresh.path(), SESSION, key()).expect("writer");
    assert!(matches!(
        writer.apply(&order(1, login.files)),
        ShimMessage::Switched { .. }
    ));
    assert_eq!(mode_of(&fresh.path().join(".credentials.json")), 0o600);
}

/// M1′ for grok (decision Q1): the order rewrites only its client's entry of
/// `auth.json` in `GROK_HOME` (another client's entry is kept), with the
/// file's mode, atomically, holding grok's own `flock` on `auth.json.lock`.
/// The written `key` is a fresh placeholder (the switch's identity) and the
/// entry keeps the placeholder refresh token and `user_id`.
#[test]
fn grok_m1_prime_rewrites_its_entry_under_groks_lock() {
    let dir = tempfile::tempdir().expect("grok home");
    let auth = dir.path().join("auth.json");
    let old_token = crate::held_placeholder::placeholder_access_token(now());
    write_file(
        &auth,
        &json!({
            "https://auth.x.ai::fake-grok-client": {"auth_mode": "oidc", "key": old_token,
                "refresh_token": "ah-proxy-managed", "user_id": "ah-proxy-managed"},
            "https://auth.x.ai::another-client": {"auth_mode": "oidc", "key": "fake-other-key",
                "refresh_token": "fake-other-refresh", "user_id": "fake-other-user"},
        })
        .to_string(),
        0o600,
    );
    let login = placeholder_switch_login(
        AgentSoftware::Grok,
        ConfigRoot::GrokHome,
        &grok_placeholder(),
        now(),
    )
    .expect("grok's OIDC login has an M1′ writer");
    assert_eq!(login.files[0].path, "auth.json");
    assert_eq!(login.files[0].lock.as_deref(), Some(GROK_AUTH_LOCK));
    let mut writer = NativeLoginWriter::new(dir.path(), SESSION, key()).expect("writer");
    let answer = writer.apply(&order(1, login.files.clone()));
    assert!(matches!(answer, ShimMessage::Switched { .. }), "{answer:?}");
    let stored = read_json(&auth);
    let entry = &stored["https://auth.x.ai::fake-grok-client"];
    let token = entry["key"].as_str().expect("key");
    assert!(crate::held_placeholder::is_placeholder_token(token));
    assert_ne!(token, old_token);
    assert_eq!(entry["refresh_token"], "ah-proxy-managed");
    assert_eq!(
        entry["user_id"],
        crate::held_placeholder::GROK_PLACEHOLDER_USER_ID
    );
    assert_eq!(entry["oidc_client_id"], "fake-grok-client");
    assert_eq!(
        stored["https://auth.x.ai::another-client"]["key"], "fake-other-key",
        "another client's entry is kept"
    );
    assert_eq!(mode_of(&auth), 0o600);
    assert!(
        dir.path().join(GROK_AUTH_LOCK).is_file(),
        "grok's lock file exists"
    );
    assert!(temp_files(dir.path()).is_empty());
    assert_eq!(login.identity.carried_by(&bearer(token)), Some(true));
    assert_eq!(login.identity.carried_by(&bearer(&old_token)), Some(false));
    assert_eq!(
        placeholder_switch_login(
            AgentSoftware::Grok,
            ConfigRoot::Home,
            &grok_placeholder(),
            now()
        )
        .expect("home layout")
        .files[0]
            .path,
        ".grok/auth.json"
    );
}

/// While grok holds its lock (here a separate open file description holding
/// `flock`, as grok's own process would), the shim waits for it and writes
/// once it is released, merging the file as it is then: an entry grok wrote
/// under its lock is kept. A lock held past the wait fails the order
/// (`io`) and changes nothing.
#[test]
fn the_shim_waits_for_groks_lock_and_merges_what_grok_wrote_under_it() {
    use fs2::FileExt as _;
    let dir = tempfile::tempdir().expect("grok home");
    let auth = dir.path().join("auth.json");
    write_file(&auth, "{}", 0o600);
    let files = placeholder_switch_files(
        AgentSoftware::Grok,
        ConfigRoot::GrokHome,
        &grok_placeholder(),
        now(),
    )
    .expect("files");
    let lock_path = dir.path().join(GROK_AUTH_LOCK);
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .expect("lock");
    held.lock_exclusive().expect("grok holds its lock");

    // Held past the wait: refused, nothing written.
    let mut writer = NativeLoginWriter::new(dir.path(), SESSION, key()).expect("writer");
    let answer = writer.apply(&order(1, files.clone()));
    assert!(
        matches!(&answer, ShimMessage::Failed { reason, .. } if reason.starts_with("io:")),
        "{answer:?}"
    );
    assert_eq!(fs::read_to_string(&auth).expect("auth"), "{}");
    assert!(temp_files(dir.path()).is_empty());

    // Released after grok wrote another entry under the lock.
    let auth_for_grok = auth.clone();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        fs::write(
            &auth_for_grok,
            json!({"https://auth.x.ai::another-client": {"key": "fake-other-key"}}).to_string(),
        )
        .expect("grok's write");
        let released = std::time::Instant::now();
        fs2::FileExt::unlock(&held).expect("unlock");
        released
    });
    let answer = writer.apply(&order(2, files));
    let written_at = std::time::Instant::now();
    let released = releaser.join().expect("releaser");
    assert!(
        matches!(answer, ShimMessage::Switched { generation: 2, .. }),
        "{answer:?}"
    );
    assert!(
        written_at >= released,
        "the shim wrote only after grok released its lock"
    );
    let stored = read_json(&auth);
    assert_eq!(
        stored["https://auth.x.ai::another-client"]["key"],
        "fake-other-key"
    );
    assert!(stored["https://auth.x.ai::fake-grok-client"]["key"].is_string());
}

/// The lock of an order is a plain name beside the file, and an existing
/// lock must be a regular file: anything else is refused before any file
/// is written.
#[test]
fn a_lock_outside_the_files_directory_or_not_a_file_is_refused() {
    let dir = tempfile::tempdir().expect("grok home");
    let auth = dir.path().join("auth.json");
    write_file(&auth, "{}", 0o600);
    let mut file = placeholder_switch_files(
        AgentSoftware::Grok,
        ConfigRoot::GrokHome,
        &grok_placeholder(),
        now(),
    )
    .expect("files")
    .remove(0);
    let mut writer = NativeLoginWriter::new(dir.path(), SESSION, key()).expect("writer");
    for (generation, lock, code) in [
        (1, "../auth.json.lock", "invalid_path"),
        (2, "sub/auth.json.lock", "invalid_path"),
        (3, "/tmp/auth.json.lock", "invalid_path"),
        (4, "auth.json", "invalid_path"),
    ] {
        file.lock = Some(lock.to_string());
        let answer = writer.apply(&order(generation, vec![file.clone()]));
        assert!(
            matches!(&answer, ShimMessage::Failed { reason, .. } if reason.starts_with(code)),
            "{lock}: {answer:?}"
        );
    }
    let outside = tempfile::tempdir().expect("outside");
    std::os::unix::fs::symlink(outside.path().join("lock"), dir.path().join(GROK_AUTH_LOCK))
        .expect("symlink");
    file.lock = Some(GROK_AUTH_LOCK.to_string());
    let answer = writer.apply(&order(5, vec![file]));
    assert!(
        matches!(&answer, ShimMessage::Failed { reason, .. } if reason.starts_with("not_a_regular_file")),
        "{answer:?}"
    );
    assert_eq!(fs::read_to_string(&auth).expect("auth"), "{}");
    assert!(
        !outside.path().join("lock").exists(),
        "nothing created through the link"
    );
}

/// Each M1′ login is written only for its own agent and layout.
#[test]
fn m1_prime_logins_are_written_only_for_their_agent_and_layout() {
    for (agent, descriptor, layouts) in [
        (
            AgentSoftware::Claude,
            claude_placeholder(),
            [ConfigRoot::GoosePathRoot, ConfigRoot::GrokHome],
        ),
        (
            AgentSoftware::Grok,
            grok_placeholder(),
            [ConfigRoot::GoosePathRoot, ConfigRoot::ClaudeSecureStorage],
        ),
    ] {
        for layout in layouts {
            assert!(
                placeholder_switch_login(agent, layout, &descriptor, now()).is_none(),
                "{agent:?} {layout:?}"
            );
        }
    }
    // Another agent's descriptor, or another agent, has no M1′ login.
    assert!(
        placeholder_switch_login(
            AgentSoftware::Claude,
            ConfigRoot::ClaudeSecureStorage,
            &grok_placeholder(),
            now()
        )
        .is_none()
    );
    assert!(
        placeholder_switch_login(
            AgentSoftware::Goose,
            ConfigRoot::Home,
            &grok_placeholder(),
            now()
        )
        .is_none()
    );
    for agent in [
        AgentSoftware::Codex,
        AgentSoftware::Gemini,
        AgentSoftware::Amp,
    ] {
        assert!(
            placeholder_switch_login(agent, ConfigRoot::Home, &claude_placeholder(), now())
                .is_none()
        );
    }
    // Two switches write two different tokens.
    let token = |login: SwitchLogin| match login.identity {
        SwitchIdentity::Bearer(token) => token,
        SwitchIdentity::Header { .. } => panic!("a bearer identity"),
    };
    let first = placeholder_switch_login(
        AgentSoftware::Grok,
        ConfigRoot::GrokHome,
        &grok_placeholder(),
        now(),
    )
    .expect("login");
    let second = placeholder_switch_login(
        AgentSoftware::Grok,
        ConfigRoot::GrokHome,
        &grok_placeholder(),
        now(),
    )
    .expect("login");
    assert_ne!(token(first), token(second));
}

/// M1′'s answer is the credential error each agent was measured re-reading
/// its login on (the probe's `fault_exchange` with `--fault-status 401`),
/// and no other agent gets one.
#[test]
fn the_m1_prime_answer_has_the_measured_shape() {
    let claude = credential_error_answer(AgentSoftware::Claude, 401).expect("Claude Code");
    assert_eq!(claude.status, 401);
    assert_eq!(claude.content_type, "application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&claude.body).expect("json"),
        json!({"type": "error", "error": {"type": "authentication_error",
                                           "message": "OAuth token has expired."}})
    );
    let grok = credential_error_answer(AgentSoftware::Grok, 401).expect("grok");
    assert_eq!(grok.status, 401);
    assert_eq!(
        serde_json::from_slice::<Value>(&grok.body).expect("json"),
        json!({"error": {"message": "Your authentication token has expired.",
                         "type": "invalid_request_error", "code": "token_expired"}})
    );
    for agent in [
        AgentSoftware::Codex,
        AgentSoftware::Gemini,
        AgentSoftware::AntiGravity,
        AgentSoftware::Opencode,
        AgentSoftware::Goose,
        AgentSoftware::CursorCli,
        AgentSoftware::Amp,
    ] {
        assert_eq!(credential_error_answer(agent, 401), None, "{agent:?}");
    }
}

/// A request and its retry share a fingerprint even when the system prompt
/// differs (Claude Code signs each request there); a side request (another
/// model or other messages) does not. Anthropic `messages`, OpenAI
/// Responses `input`, Google `contents` inside `request`, and a non-JSON
/// body (its bytes) are all recognised.
#[test]
fn retries_share_a_fingerprint_and_side_requests_do_not() {
    let anthropic = |system: &str, last: &str| {
        json!({"model": "claude-x", "system": system,
               "messages": [{"role": "user", "content": "a"}, {"role": "user", "content": last}]})
        .to_string()
    };
    assert_eq!(
        retry_fingerprint(anthropic("cch=1", "go").as_bytes()),
        retry_fingerprint(anthropic("cch=2", "go").as_bytes())
    );
    assert_ne!(
        retry_fingerprint(anthropic("cch=1", "go").as_bytes()),
        retry_fingerprint(anthropic("cch=1", "title?").as_bytes())
    );
    let responses = |model: &str| {
        json!({"model": model, "instructions": "i", "input": [{"role": "user", "content": "x"}]})
            .to_string()
    };
    assert_eq!(
        retry_fingerprint(responses("grok-build").as_bytes()),
        retry_fingerprint(responses("grok-build").as_bytes())
    );
    assert_ne!(
        retry_fingerprint(responses("grok-build").as_bytes()),
        retry_fingerprint(responses("grok-small").as_bytes())
    );
    let google = |text: &str| {
        json!({"model": "g", "request": {"contents": [{"parts": [{"text": text}]}]}}).to_string()
    };
    assert_ne!(
        retry_fingerprint(google("a").as_bytes()),
        retry_fingerprint(google("b").as_bytes())
    );
    assert_eq!(
        retry_fingerprint(b"not json"),
        retry_fingerprint(b"not json")
    );
    assert_ne!(
        retry_fingerprint(b"not json"),
        retry_fingerprint(b"not json!")
    );
    assert_eq!(retry_fingerprint(b"").len(), 64);
}
