// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! A local host-home Codex launch with a stored account (`ah codex
//! --no-sandbox --working-copy in-place --fs-snapshots disable
//! --home-isolation host --account <name>`) runs the real Codex with the
//! caller's settings and trusted hooks and the account's credential
//! (decision Q109 of `specs/Credentials-Management.md` § "Stored accounts
//! with the host HOME"; `specs/3rd-Party-Agents/Codex.md` § "Hook trust
//! follows a relocated `CODEX_HOME`"; HL18 of
//! `milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org`).
//!
//! The caller's `~/.codex` (a temporary HOME, through `_AH_TEST_HOME`) holds
//! a `config.toml` that selects a model provider of its own pointing at a
//! local upstream stand-in, a model name nobody else uses and a trusted
//! project entry for the working copy, a `hooks.json` with a
//! `UserPromptSubmit` hook whose trust that `config.toml` records under the
//! caller's path, and the caller's own API-key login. The registry under a
//! temporary `AH_HOME` holds the stored API-key account the launch names.
//!
//! * `real_codex_host_home_account_keeps_the_users_settings_and_hooks`: Codex
//!   starts without "Hooks need review"; a submitted prompt reaches the
//!   stand-in through the caller's provider, for the caller's model, with
//!   the **account's** key as its bearer (not the caller's own login), and
//!   Codex shows the stand-in's answer; the caller's hook ran; the caller's
//!   `hooks.json` and `auth.json` are byte-identical afterwards, and its
//!   `config.toml` keeps every setting and trust entry and gains nothing but
//!   Codex's own `[tui]` state (which Codex 0.165 writes in any launch); the
//!   account's key is in no file under the caller's HOME, and the projection
//!   home is gone once the launch ends.
//!
//! The launch runs in a pane of a private tmux server (`tmux -L <unique> -f
//! /dev/null` under its own `TMUX_TMPDIR`, killed at the end). HOME,
//! `_AH_TEST_HOME`, `AH_HOME` and `XDG_RUNTIME_DIR` are temporary
//! directories, and the daemon the launch starts under that `AH_HOME` is
//! stopped at the end.
//!
//! # Mocks
//!
//! - **The model provider** is a local HTTP stand-in (a thread of this test
//!   answering Codex's Responses request with a one-message event stream).
//!   The test is about which configuration and which credential Codex runs
//!   with, and what a real provider would add (a model run, an account to
//!   bill) is neither needed nor available offline; the stand-in records
//!   the request line, the `Authorization` header and the body, which is
//!   exactly the evidence wanted: the caller's provider was selected (the
//!   request arrived at all), the caller's model was requested and the
//!   account's key was presented. Codex, its TUI, its configuration
//!   loading, its hooks and their trust are the real ones.
//!
//! Needs `tmux` and the real Codex (`AH_CODEX_BINARY`, else `codex` on
//! `PATH`); skips with a message naming the missing one.

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/private_tmux.rs"]
mod private_tmux;

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use private_tmux::{CodexStart, PrivateTmux, shell_quote, start_codex, tmux_available};

const SCREEN_TIMEOUT: Duration = Duration::from_secs(60);

/// The stored account the launch names, and its key.
const ACCOUNT: &str = "hl18-work";
const ACCOUNT_KEY: &str = "sk-hl18-stored-account-key";
/// The caller's own Codex login, which the launch must not use.
const CALLER_KEY: &str = "sk-hl18-callers-own-login";
/// The model the caller's `config.toml` selects.
const USER_MODEL: &str = "hl18-user-model";
/// The stand-in's answer.
const REPLY: &str = "HL18-STAND-IN-REPLY";

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_cli_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

/// The real Codex: `AH_CODEX_BINARY`, else `codex` on `PATH`.
fn real_codex() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AH_CODEX_BINARY").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path));
    }
    which::which("codex").ok()
}

/// One request the stand-in received.
#[derive(Debug, Clone)]
struct Recorded {
    request_line: String,
    authorization: Option<String>,
    body: String,
}

/// The local model-provider stand-in (see the header): answers `POST
/// …/responses` with a one-message Responses event stream and anything else
/// with an empty JSON list, recording every request.
struct StandIn {
    port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl StandIn {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the stand-in");
        let port = listener.local_addr().expect("stand-in address").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let recorded = Arc::clone(&recorded);
                std::thread::spawn(move || {
                    let _ = serve(stream, &recorded);
                });
            }
        });
        Self { port, requests }
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().map(|requests| requests.clone()).unwrap_or_default()
    }

    fn responses_requests(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|request| {
                request.request_line.starts_with("POST ")
                    && request.request_line.contains("/responses")
            })
            .collect()
    }
}

/// Read one HTTP/1.1 request from `stream`, record it, answer it, close.
fn serve(stream: TcpStream, recorded: &Mutex<Vec<Recorded>>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize =
        headers.get("content-length").and_then(|value| value.parse().ok()).unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request = Recorded {
        request_line: request_line.trim().to_string(),
        authorization: headers.get("authorization").cloned(),
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let is_responses =
        request.request_line.starts_with("POST ") && request.request_line.contains("/responses");
    if let Ok(mut all) = recorded.lock() {
        all.push(request);
    }
    let mut stream = stream;
    if is_responses {
        let events = [
            serde_json::json!({"type": "response.created", "response": {"id": "resp_hl18"}}),
            serde_json::json!({"type": "response.output_item.done", "item": {
                "type": "message", "role": "assistant", "id": "msg_hl18",
                "content": [{"type": "output_text", "text": REPLY}]
            }}),
            serde_json::json!({"type": "response.completed", "response": {
                "id": "resp_hl18",
                "usage": {"input_tokens": 1, "input_tokens_details": null,
                          "output_tokens": 1, "output_tokens_details": null,
                          "total_tokens": 2}
            }}),
        ];
        let mut sse = String::new();
        for event in events {
            sse.push_str(&format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or("")
            ));
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{sse}",
            sse.len()
        )?;
    } else {
        let body = r#"{"object":"list","data":[],"models":[]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )?;
    }
    stream.flush()
}

/// A temporary world: the caller's HOME and `~/.codex`, AH_HOME with the
/// stored account, a git working copy and a short runtime directory.
struct World {
    /// Stops the daemon the launch auto-starts under AH_HOME (its pid file
    /// is `AH_HOME/server.pid`) when the world is dropped, before the
    /// directories go; declared first so it is dropped first.
    _daemon: private_daemon::PrivateDaemon,
    root: tempfile::TempDir,
    runtime: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp root");
        for dir in ["home/.codex", "ah-home", "work"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("mkdir");
        }
        let work = root.path().join("work");
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        ] {
            let status = Command::new("git").args(args).current_dir(&work).status().expect("git");
            assert!(status.success(), "git {args:?}");
        }
        let runtime =
            tempfile::Builder::new().prefix("ahhl").tempdir_in("/tmp").expect("runtime dir");
        Self {
            _daemon: private_daemon::PrivateDaemon::new(root.path().join("ah-home")),
            root,
            runtime,
        }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn ah_home(&self) -> PathBuf {
        self.root.path().join("ah-home")
    }

    fn work(&self) -> PathBuf {
        self.root.path().join("work").canonicalize().expect("canonical work")
    }

    fn user_codex(&self) -> PathBuf {
        self.home().join(".codex").canonicalize().expect("canonical ~/.codex")
    }

    fn marker(&self) -> PathBuf {
        self.root.path().join("user-hook.log")
    }

    fn hook_command(&self) -> String {
        format!(
            "cat > /dev/null; echo ran >> {}",
            shell_quote(&self.marker().display().to_string())
        )
    }

    /// The caller's Codex directory: its own API-key login, a `hooks.json`
    /// hook, and a `config.toml` selecting the stand-in as its provider,
    /// [`USER_MODEL`], the working copy as a trusted project (so Codex asks
    /// no folder-trust question, whose answer it would write here), no
    /// analytics or update check, and the hook's trust keyed by this
    /// directory's `hooks.json`.
    fn write_user_codex(&self, stand_in_port: u16) {
        let codex = self.user_codex();
        std::fs::write(
            codex.join("auth.json"),
            serde_json::json!({"auth_mode": "apikey", "OPENAI_API_KEY": CALLER_KEY}).to_string(),
        )
        .expect("caller auth.json");
        std::fs::write(
            codex.join("hooks.json"),
            serde_json::to_vec_pretty(&serde_json::json!({"hooks": {"UserPromptSubmit": [
                {"hooks": [{"type": "command", "command": self.hook_command()}]}
            ]}}))
            .expect("hooks.json"),
        )
        .expect("caller hooks.json");
        let config = format!(
            "model = {model}\nmodel_provider = \"hl18_user\"\ncheck_for_update_on_startup = false\n\n\
             [analytics]\nenabled = false\n\n\
             [model_providers.hl18_user]\nname = \"HL18 user provider\"\n\
             base_url = {base_url}\nwire_api = \"responses\"\nrequires_openai_auth = true\n\n\
             [projects.{work}]\ntrust_level = \"trusted\"\n\n\
             [hooks.state.{key}]\ntrusted_hash = {hash}\n",
            model = toml::Value::String(USER_MODEL.into()),
            base_url = toml::Value::String(format!("http://127.0.0.1:{stand_in_port}/v1")),
            work = toml::Value::String(self.work().display().to_string()),
            key = toml::Value::String(format!(
                "{}:user_prompt_submit:0:0",
                codex.join("hooks.json").display()
            )),
            hash = toml::Value::String(ah_agents::agent_compaction::launch::codex_hook_trust_hash(
                "user_prompt_submit",
                &self.hook_command(),
            )),
        );
        std::fs::write(codex.join("config.toml"), config).expect("caller config.toml");
    }

    /// The stored API-key account [`ACCOUNT`] in the registry under AH_HOME.
    async fn store_account(&self) {
        let config = ah_credentials::CredentialsConfig {
            ah_home_override: Some(self.ah_home()),
            ..ah_credentials::CredentialsConfig::default()
        };
        let account =
            ah_credentials::Account::new(ACCOUNT.to_string(), ah_credentials::AgentSoftware::Codex);
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(account.clone());
        ah_credentials::storage::save_registry(&config, &registry)
            .await
            .expect("write the registry");
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &serde_json::json!({"auth_mode": "apikey", "OPENAI_API_KEY": ACCOUNT_KEY}),
            None,
            None,
        )
        .await
        .expect("write the account's credential");
    }

    /// A script running the HL18 launch with only the temporary environment,
    /// then keeping the pane open.
    fn launch_script(&self, codex: &Path) -> String {
        let ah = env!("CARGO_BIN_EXE_ah");
        let mut vars: Vec<(&str, String)> = vec![
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("HOME", self.home().display().to_string()),
            ("_AH_TEST_HOME", self.home().display().to_string()),
            ("AH_HOME", self.ah_home().display().to_string()),
            ("XDG_RUNTIME_DIR", self.runtime.path().display().to_string()),
            ("TERM", "xterm-256color".to_string()),
            ("AH_CODEX_BINARY", codex.display().to_string()),
        ];
        for keep in ["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"] {
            if let Ok(value) = std::env::var(keep) {
                vars.push((keep, value));
            }
        }
        if let Some(proxy) = ah_test_paths::find_executable("llm-api-proxy") {
            vars.push(("AH_LLM_API_PROXY_BIN", proxy.display().to_string()));
        }
        if let Some(shim) = ah_test_paths::find_shared_library("ah_command_trace_shim") {
            vars.push(("AH_CMDTRACE_SHIM_PATH", shim.display().to_string()));
        }
        let env: Vec<String> = vars
            .iter()
            .map(|(key, value)| format!("{key}={}", shell_quote(value)))
            .collect();
        format!(
            "cd {work} && env -i {env} {ah} codex --no-sandbox --working-copy in-place \
             --fs-snapshots disable --home-isolation host --account {ACCOUNT}; \
             echo AH-EXITED $?; sleep 600",
            work = shell_quote(&self.work().display().to_string()),
            env = env.join(" "),
            ah = shell_quote(ah),
        )
    }

    /// Every file under the caller's HOME (recursively, links not followed),
    /// with its bytes.
    fn home_files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    walk(&entry.path(), out);
                } else if kind.is_file() {
                    out.insert(
                        entry.path(),
                        std::fs::read(entry.path()).unwrap_or_default(),
                    );
                }
            }
        }
        let mut files = BTreeMap::new();
        walk(&self.home(), &mut files);
        files
    }

    /// The projection homes under AH_HOME's projection root.
    fn projection_homes(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(self.ah_home().join("host-home-credentials")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_codex_host_home_account_keeps_the_users_settings_and_hooks() {
    let name = "real_codex_host_home_account_keeps_the_users_settings_and_hooks";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(codex) = real_codex() else {
        eprintln!("SKIP {name}: Codex is not installed (AH_CODEX_BINARY or codex on PATH)");
        return;
    };
    let mut log = TestLog::new(name);
    let stand_in = StandIn::start();
    let world = World::new();
    world.write_user_codex(stand_in.port);
    world.store_account().await;
    let codex_files = ["config.toml", "hooks.json", "auth.json"];
    let read_user_files = || -> Vec<Vec<u8>> {
        codex_files
            .iter()
            .map(|file| std::fs::read(world.user_codex().join(file)).expect("caller file"))
            .collect()
    };
    let before = read_user_files();

    let tmux = PrivateTmux::start(
        &world.runtime.path().join("tmux"),
        "hl18acct",
        &world.launch_script(&codex),
        160,
        45,
    );
    let screen = match start_codex(&tmux, SCREEN_TIMEOUT) {
        Ok(CodexStart::Composer(screen)) => screen,
        Ok(CodexStart::HooksReview(screen)) => panic!(
            "Codex asked to review a hook the caller had trusted; screen:\n{screen}\nlog: {}",
            log.path.display()
        ),
        Err(failure) => panic!("{failure}\nlog: {}", log.path.display()),
    };
    log.line(format!("== started\n{screen}"));

    tmux.type_text("Say hello.");
    std::thread::sleep(Duration::from_millis(500));
    tmux.keys(&["Enter"]);
    let answered = tmux
        .wait_until(SCREEN_TIMEOUT, |_| {}, |screen| screen.contains(REPLY))
        .unwrap_or_else(|screen| {
            panic!(
                "Codex did not show the stand-in's answer; requests: {:#?}\nscreen:\n{screen}\nlog: {}",
                stand_in.requests(),
                log.path.display()
            )
        });
    log.line(format!("== answered\n{answered}"));
    log.line(format!("== requests\n{:#?}", stand_in.requests()));

    let requests = stand_in.responses_requests();
    assert!(
        !requests.is_empty(),
        "the caller's model provider received the request: {:#?}",
        stand_in.requests()
    );
    for request in &requests {
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {ACCOUNT_KEY}").as_str()),
            "the stored account's key is the bearer, not the caller's own login: {request:#?}"
        );
        let body: serde_json::Value =
            serde_json::from_str(&request.body).expect("Responses request body");
        assert_eq!(
            body["model"].as_str(),
            Some(USER_MODEL),
            "the caller's model is requested"
        );
    }
    assert!(
        std::fs::read_to_string(world.marker()).is_ok_and(|text| text.contains("ran")),
        "the caller's trusted hook ran"
    );

    // While the launch still runs, its CODEX_HOME is the projection's `.codex`:
    // the account's login of its own, the caller's files linked.
    let homes = world.projection_homes();
    assert_eq!(homes.len(), 1, "one projection home: {homes:?}");
    let projected = homes[0].join(".codex");
    assert!(
        !std::fs::symlink_metadata(projected.join("auth.json"))
            .expect("auth.json")
            .is_symlink(),
        "the projected login is the projection's own file"
    );
    for linked in ["config.toml", "hooks.json"] {
        assert_eq!(
            std::fs::read_link(projected.join(linked)).ok(),
            Some(world.user_codex().join(linked)),
            "{linked} links the caller's"
        );
    }

    // End the session and let the launcher release the projection.
    tmux.keys(&["C-c"]);
    std::thread::sleep(Duration::from_millis(500));
    tmux.keys(&["C-c"]);
    let ended = tmux
        .wait_until(
            SCREEN_TIMEOUT,
            |_| {},
            |screen| screen.contains("AH-EXITED"),
        )
        .unwrap_or_else(|screen| panic!("the launch did not end; screen:\n{screen}"));
    log.line(format!("== ended\n{ended}"));

    // The caller's login and hooks are untouched. `config.toml` keeps every
    // setting and every trust entry it had, and gains no trust entry: Codex
    // 0.165 records its own UI state there (`[tui]`: the screen-reader
    // check, the model-availability notice) through the link, exactly as a
    // host-home launch without an account does in the caller's own
    // `CODEX_HOME`; that and nothing else may be added (decision Q109).
    let after = read_user_files();
    for (index, file) in codex_files.iter().enumerate().skip(1) {
        assert!(
            after[index] == before[index],
            "the caller's {file} is byte-identical; before:\n{}\nafter:\n{}",
            String::from_utf8_lossy(&before[index]),
            String::from_utf8_lossy(&after[index])
        );
    }
    let parse = |bytes: &[u8]| -> toml::Table {
        toml::from_str(&String::from_utf8_lossy(bytes)).expect("caller config.toml parses")
    };
    let (config_before, config_after) = (parse(&before[0]), parse(&after[0]));
    for (key, value) in &config_before {
        assert_eq!(
            config_after.get(key),
            Some(value),
            "the caller's config.toml keeps `{key}` as it was; after:\n{}",
            String::from_utf8_lossy(&after[0])
        );
    }
    let added: Vec<&String> =
        config_after.keys().filter(|key| !config_before.contains_key(*key)).collect();
    assert!(
        added.iter().all(|key| key.as_str() == "tui"),
        "only Codex's own UI state is added to the caller's config.toml: {added:?}\n{}",
        String::from_utf8_lossy(&after[0])
    );
    let leaked: Vec<PathBuf> = world
        .home_files()
        .into_iter()
        .filter(|(_, bytes)| String::from_utf8_lossy(bytes).contains(ACCOUNT_KEY))
        .map(|(path, _)| path)
        .collect();
    assert!(
        leaked.is_empty(),
        "the account's key is in no file under the caller's HOME: {leaked:?}"
    );
    assert!(
        world.projection_homes().is_empty(),
        "the projection home is removed when the launch ends: {:?}",
        world.projection_homes()
    );
}
