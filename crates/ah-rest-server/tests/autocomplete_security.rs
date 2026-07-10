// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! Regression tests for repository autocomplete REST support.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_core::DatabaseManager;
use ah_rest_api_contract::AutocompleteResponse;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;
use serial_test::serial;
use tempfile::TempDir;

struct TestRepo {
    _tempdir: TempDir,
    root: PathBuf,
}

struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

async fn spawn_server_with_repo(repo_root: &Path) -> (String, tokio::task::JoinHandle<()>, i64) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let repo = ah_repo::VcsRepo::new(repo_root).expect("test repo opens");
    let db_manager = DatabaseManager::with_database((*state.db).clone());
    let repo_id = db_manager.get_or_create_repo(&repo).await.expect("register repo");
    let server = Server::with_state(config, state).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle, repo_id)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn create_test_repo() -> TestRepo {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let root = tempdir.path().join("repo");
    std::fs::create_dir(&root).expect("repo dir");
    std::fs::create_dir(root.join("src")).expect("src dir");
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("main file");
    std::fs::write(root.join("visible.txt"), "visible\n").expect("visible file");
    std::fs::write(root.join(".hidden.txt"), "hidden\n").expect("hidden file");

    let status = Command::new("git")
        .arg("init")
        .arg("--quiet")
        .current_dir(&root)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed with {status}");

    TestRepo {
        _tempdir: tempdir,
        root,
    }
}

#[tokio::test]
async fn autocomplete_paths_lists_immediate_children() {
    let repo = create_test_repo();
    let (base_url, handle, repo_id) = spawn_server_with_repo(&repo.root).await;
    let client = Client::new();

    let mut url = reqwest::Url::parse(&format!(
        "{}/api/v1/repositories/{repo_id}/autocomplete",
        base_url
    ))
    .expect("url");
    let path_query = repo.root.join("s").to_string_lossy().to_string();
    url.query_pairs_mut()
        .append_pair("q", &path_query)
        .append_pair("types", "paths")
        .append_pair("limit", "10");

    let resp = client.get(url).send().await.expect("request");
    assert!(
        resp.status().is_success(),
        "unexpected status: {}",
        resp.status()
    );
    let body: AutocompleteResponse = resp.json().await.expect("json");
    let paths = body.paths.expect("paths field");

    assert!(
        paths.iter().any(|path| {
            path.basename == "src" && path.entry_type == "directory" && path.path.ends_with("/src/")
        }),
        "expected path completion to include src directory: {paths:?}"
    );
    assert!(
        !paths.iter().any(|path| path.basename == ".hidden.txt"),
        "hidden entries must stay hidden unless include_hidden=true: {paths:?}"
    );

    let mut current_path_url = reqwest::Url::parse(&format!(
        "{}/api/v1/repositories/{repo_id}/autocomplete",
        base_url
    ))
    .expect("url");
    current_path_url
        .query_pairs_mut()
        .append_pair("q", "")
        .append_pair("types", "paths")
        .append_pair("current_path", &repo.root.to_string_lossy())
        .append_pair("limit", "10");

    let resp = client.get(current_path_url).send().await.expect("request");
    assert!(
        resp.status().is_success(),
        "unexpected status: {}",
        resp.status()
    );
    let body: AutocompleteResponse = resp.json().await.expect("json");
    let paths = body.paths.expect("paths field");
    assert!(
        paths.iter().any(|path| path.basename == "visible.txt")
            && paths.iter().any(|path| path.basename == "src"),
        "empty q with current_path must list current directory children: {paths:?}"
    );

    handle.abort();
}

#[tokio::test]
#[serial]
async fn autocomplete_commands_lists_path_executables_and_known_subcommands() {
    let repo = create_test_repo();
    let bin_dir = tempfile::tempdir().expect("bin tempdir");
    let command_name = if cfg!(windows) {
        "ah-rest-autocomplete-demo.cmd"
    } else {
        "ah-rest-autocomplete-demo"
    };
    let command_path = bin_dir.path().join(command_name);
    std::fs::write(&command_path, "#!/bin/sh\nexit 0\n").expect("write executable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&command_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod executable");
    }

    let _path_guard = EnvGuard::set("PATH", bin_dir.path());
    let (base_url, handle, repo_id) = spawn_server_with_repo(&repo.root).await;
    let client = Client::new();

    let mut url = reqwest::Url::parse(&format!(
        "{}/api/v1/repositories/{repo_id}/autocomplete",
        base_url
    ))
    .expect("url");
    url.query_pairs_mut()
        .append_pair("q", "ah-rest")
        .append_pair("types", "commands")
        .append_pair("limit", "10");

    let resp = client.get(url).send().await.expect("request");
    assert!(
        resp.status().is_success(),
        "unexpected status: {}",
        resp.status()
    );
    let body_value: serde_json::Value = resp.json().await.expect("json");
    let command_values = body_value["commands"].as_array().expect("commands array");
    let command_value = command_values
        .iter()
        .find(|command| command["command"] == command_name)
        .expect("expected PATH executable completion in JSON response");
    assert!(
        command_value
            .get("description")
            .is_some_and(|description| description.is_null()),
        "commands without provider descriptions must expose description: null: {command_value:?}"
    );
    let body: AutocompleteResponse =
        serde_json::from_value(body_value).expect("autocomplete response");
    let commands = body.commands.expect("commands field");
    assert!(
        commands.iter().any(|command| command.command == command_name),
        "expected PATH executable completion: {commands:?}"
    );

    let mut subcommand_url = reqwest::Url::parse(&format!(
        "{}/api/v1/repositories/{repo_id}/autocomplete",
        base_url
    ))
    .expect("url");
    subcommand_url
        .query_pairs_mut()
        .append_pair("q", "git ch")
        .append_pair("types", "commands")
        .append_pair("limit", "10");

    let resp = client.get(subcommand_url).send().await.expect("request");
    assert!(
        resp.status().is_success(),
        "unexpected status: {}",
        resp.status()
    );
    let body: AutocompleteResponse = resp.json().await.expect("json");
    let commands = body.commands.expect("commands field");
    assert!(
        commands.iter().any(|command| command.command == "checkout"),
        "expected known git subcommand completion: {commands:?}"
    );

    handle.abort();
}
