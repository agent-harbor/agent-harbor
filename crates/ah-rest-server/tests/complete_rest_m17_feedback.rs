// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m17-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }

        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn raw_http_get_status(base_url: &str, path: &str) -> anyhow::Result<StatusCode> {
    let authority = base_url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow::anyhow!("test server URL is not http: {base_url}"))?;
    let mut stream = TcpStream::connect(authority).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| anyhow::anyhow!("raw response did not include a status line"))?
        .parse::<u16>()?;

    Ok(StatusCode::from_u16(status)?)
}

fn sample_task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
    }
}

async fn create_m17_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "M17 tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
}

#[tokio::test]
async fn test_feedback_content_serving_security() -> anyhow::Result<()> {
    let mut log = TestLog::new("feedback-content-security");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_m17_server(temp.path()).await?;
    let rest_client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = rest_client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M17 feedback",
        ))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    log.record(format!("task_id={} session_id={session_id}", task.task_id));

    let http = reqwest::Client::new();
    let feedback = http
        .post(format!(
            "{}/api/v1/tasks/{}/feedback",
            server.base_url, task.task_id
        ))
        .json(&json!({
            "type": "custom_form",
            "question": "Provide deployment details",
            "sessionId": session_id,
            "attachments": [
                { "type": "image", "src": "assets/preview.png", "width": 64, "height": 64 }
            ],
            "context": { "source": "m17-test" },
            "timeout": "30m",
            "expiresAt": "2026-05-14T12:30:00Z"
        }))
        .send()
        .await?;
    let feedback_status = feedback.status();
    let feedback_text = feedback.text().await?;
    assert_eq!(feedback_status, StatusCode::OK, "body={feedback_text}");
    let feedback_body: serde_json::Value = serde_json::from_str(&feedback_text)?;
    let feedback_id = feedback_body["id"].as_str().expect("feedback id").to_string();
    assert_eq!(
        feedback_body["links"]["content"],
        format!(
            "/api/v1/tasks/{}/feedback/{feedback_id}/content/",
            task.task_id
        )
    );

    let content_base = format!(
        "{}/api/v1/tasks/{}/feedback/{feedback_id}/content",
        server.base_url, task.task_id
    );
    let index_response = http
        .put(format!("{content_base}/index.html"))
        .header("content-type", "text/html")
        .body(
            r#"<!doctype html><html><body><script src="/api/v1/feedback-client.js"></script><button id="submit">Submit</button><script>document.getElementById('submit').onclick=()=>AhFeedback.submit({deploy:true});</script></body></html>"#,
        )
        .send()
        .await?;
    assert_eq!(index_response.status(), StatusCode::OK);

    let image_response = http
        .put(format!("{content_base}/assets/preview.png"))
        .header("content-type", "image/png")
        .body(vec![137, 80, 78, 71])
        .send()
        .await?;
    assert_eq!(image_response.status(), StatusCode::OK);

    let list_response = http.get(&content_base).header("accept", "application/json").send().await?;
    assert_eq!(list_response.status(), StatusCode::OK);
    assert_eq!(
        list_response.headers()["content-security-policy"],
        "sandbox allow-scripts; default-src 'self' 'unsafe-inline' data: blob: https:; connect-src 'self'; frame-src 'self' https:; form-action 'none'; base-uri 'none'"
    );
    assert_eq!(list_response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        list_response.headers()["cache-control"],
        "private, no-store"
    );
    let listing: serde_json::Value = list_response.json().await?;
    assert_eq!(listing["total"], 2);
    let listed_paths: Vec<String> = listing["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["path"].as_str().expect("path").to_string())
        .collect();
    assert!(listed_paths.contains(&"index.html".to_string()));
    assert!(listed_paths.contains(&"assets/preview.png".to_string()));

    let served_index = http.get(format!("{content_base}/")).send().await?;
    assert_eq!(served_index.status(), StatusCode::OK);
    assert_eq!(
        served_index.headers()["content-type"],
        "text/html; charset=utf-8"
    );
    assert_eq!(served_index.headers()["x-content-type-options"], "nosniff");
    assert!(served_index.text().await?.contains("AhFeedback.submit"));

    let helper = http
        .get(format!("{}/api/v1/feedback-client.js", server.base_url))
        .send()
        .await?;
    assert_eq!(helper.status(), StatusCode::OK);
    assert_eq!(helper.headers()["x-ah-feedback-protocol"], "ah.feedback.v1");
    assert_eq!(helper.headers()["x-ah-feedback-client-version"], "1.0.0");
    assert_eq!(
        helper.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert!(helper.text().await?.contains("ah.feedback.v1"));

    let traversal_status = raw_http_get_status(
        &server.base_url,
        &format!(
            "/api/v1/tasks/{}/feedback/{feedback_id}/content/%2e%2e/secret.html",
            task.task_id
        ),
    )
    .await?;
    assert_eq!(traversal_status, StatusCode::BAD_REQUEST);

    let encoded_backslash_status = raw_http_get_status(
        &server.base_url,
        &format!(
            "/api/v1/tasks/{}/feedback/{feedback_id}/content/assets%5csecret.html",
            task.task_id
        ),
    )
    .await?;
    assert_eq!(encoded_backslash_status, StatusCode::BAD_REQUEST);

    let unsupported = http.put(format!("{content_base}/malware.exe")).body("nope").send().await?;
    assert_eq!(unsupported.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let unsupported_problem: serde_json::Value = unsupported.json().await?;
    assert_eq!(unsupported_problem["title"], "Unsupported Media Type");

    let oversized = http
        .put(format!("{content_base}/too-large.bin"))
        .body(vec![0_u8; (50 * 1024 * 1024) + 1])
        .send()
        .await?;
    assert_eq!(oversized.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let oversized_html = http
        .put(format!("{content_base}/too-large.html"))
        .body(vec![b'a'; (50 * 1024 * 1024) + 1])
        .send()
        .await?;
    assert_eq!(oversized_html.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let oversized_problem: serde_json::Value = oversized_html.json().await?;
    assert_eq!(oversized_problem["title"], "Payload Too Large");

    let content_root =
        workspace.join(".ah").join("feedback").join(&task.task_id).join(&feedback_id);
    let aggregate_path = content_root.join("assets").join("aggregate.mp4");
    File::create(&aggregate_path)?.set_len((500 * 1024 * 1024) + 1)?;
    let aggregate_rejected =
        http.put(format!("{content_base}/notes.txt")).body("small").send().await?;
    assert_eq!(aggregate_rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let deleted = http.delete(format!("{content_base}/assets/preview.png")).send().await?;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let missing = http.get(format!("{content_base}/assets/preview.png")).send().await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}
