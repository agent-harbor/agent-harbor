// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stateful mock of Cursor's Cloud Agents API, v1
//! (<https://cursor.com/docs-static/cloud-agents-openapi.yaml>, read
//! 2026-12-17), shared by `tests/cursor_service.rs` and `ah-cli`'s
//! `tests/cloud_cursor.rs` (through `#[path]`).
//!
//! # Why a mock
//!
//! The real service is `api.cursor.com`. A test cannot use it by default: no
//! API key is held on test hosts, every launch spends the account's model
//! pool, and live agents are not hermetic. So the production client runs
//! against a real HTTP server on 127.0.0.1 (reqwest, JSON and status paths
//! all real) whose answers follow the OpenAPI's shapes, status codes and
//! error bodies: `{"error": {"code", "message"}}`, the `401` form
//! `{"code", "message"}`, `409 agent_busy` for a second run, `409
//! environment_name_conflict` with `environmentId`, `204` for an
//! environment update, `nextCursor` paging. It keeps environments, agents
//! and runs in memory and logs every request, so a test asserts both what
//! the client sent and what it did not send. The `cursor_launch_follow_land_canary_live`
//! test runs the same flow against the real service when its key is given.

#![allow(dead_code)] // Each test binary uses a different part of this module.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// An invented API key, searched for in every output.
pub const KEY: &str = "key_CENVM5MARKER_hand_made_7f3a91";

/// One logged request.
#[derive(Clone, Debug)]
pub struct Logged {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub authorization: Option<String>,
    pub body: Value,
}

/// An environment the mock holds.
#[derive(Clone, Debug)]
pub struct MockEnvironment {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub repos: Vec<String>,
    pub environment_json: String,
    pub builds: usize,
}

/// A run the mock holds.
#[derive(Clone, Debug)]
pub struct MockRun {
    pub id: String,
    pub status: String,
    pub prompt: String,
    pub result: Option<String>,
}

/// An agent the mock holds.
#[derive(Clone, Debug)]
pub struct MockAgent {
    pub id: String,
    pub name: Option<String>,
    pub status: String,
    pub env_name: Option<String>,
    pub repos: Vec<Value>,
    pub model: Option<String>,
    pub auto_create_pr: bool,
    /// Newest last.
    pub runs: Vec<MockRun>,
    /// `(repoUrl, branch, prUrl)`.
    pub branches: Vec<(String, String, Option<String>)>,
    pub steers: Vec<String>,
}

/// A failure answered once, to the next request matching method and path.
#[derive(Clone, Debug)]
pub struct Injected {
    pub method: Method,
    pub path: String,
    pub status: u16,
    pub body: Value,
}

/// What the mock holds.
#[derive(Debug, Default)]
pub struct MockState {
    pub requests: Vec<Logged>,
    pub environments: BTreeMap<String, MockEnvironment>,
    pub agents: BTreeMap<String, MockAgent>,
    pub injected: Vec<Injected>,
    /// Environments per list page (paging is exercised with 1).
    pub env_page_size: usize,
    /// Each read of a run moves it one step (`CREATING` → `RUNNING` →
    /// `FINISHED`), so a follow loop reaches the end without a test
    /// stepping in.
    pub advance_on_read: bool,
    counter: u64,
}

impl MockState {
    fn next_uuid(&mut self) -> String {
        self.counter += 1;
        format!("{:08x}-0000-4000-8000-{:012x}", self.counter, self.counter)
    }
}

/// The running mock.
pub struct CursorMock {
    pub base: String,
    pub state: Arc<Mutex<MockState>>,
    _server: tokio::task::JoinHandle<()>,
}

impl CursorMock {
    /// Starts the mock on an ephemeral 127.0.0.1 port.
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(MockState {
            env_page_size: 100,
            ..MockState::default()
        }));
        let app = Router::new().fallback(handle).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind the mock");
        let addr = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve the mock");
        });
        Self {
            base: format!("http://{addr}"),
            state,
            _server: server,
        }
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().expect("mock state")
    }

    /// The requests matching `method` and a path starting with `prefix`.
    pub fn requests(&self, method: &Method, prefix: &str) -> Vec<Logged> {
        self.lock()
            .requests
            .iter()
            .filter(|r| r.method == *method && r.path.starts_with(prefix))
            .cloned()
            .collect()
    }

    /// Every request that wrote (anything but GET).
    pub fn writes(&self) -> Vec<Logged> {
        self.lock()
            .requests
            .iter()
            .filter(|r| r.method != Method::GET)
            .cloned()
            .collect()
    }

    /// Answers `status` with `body` to the next `method` `path`.
    pub fn inject(&self, method: Method, path: &str, status: u16, body: Value) {
        self.lock().injected.push(Injected {
            method,
            path: path.to_owned(),
            status,
            body,
        });
    }

    /// Adds an environment as the dashboard would.
    pub fn add_environment(&self, name: &str, environment_json: &str) -> String {
        let mut state = self.lock();
        let id = state.next_uuid();
        state.environments.insert(
            id.clone(),
            MockEnvironment {
                id: id.clone(),
                name: name.to_owned(),
                owner: "personal".to_owned(),
                repos: Vec::new(),
                environment_json: environment_json.to_owned(),
                builds: 0,
            },
        );
        id
    }

    /// Sets the newest run's status of `agent`.
    pub fn set_run_status(&self, agent: &str, status: &str, result: Option<&str>) {
        let mut state = self.lock();
        let run = state
            .agents
            .get_mut(agent)
            .and_then(|a| a.runs.last_mut())
            .expect("an agent with a run");
        run.status = status.to_owned();
        run.result = result.map(str::to_owned);
    }

    /// Records that `agent` pushed `branch` to `repo` (and opened `pr`).
    pub fn push_branch(&self, agent: &str, repo: &str, branch: &str, pr: Option<&str>) {
        let mut state = self.lock();
        let agent = state.agents.get_mut(agent).expect("the agent");
        agent.branches.push((repo.to_owned(), branch.to_owned(), pr.map(str::to_owned)));
    }

    /// Archives `agent`.
    pub fn archive(&self, agent: &str) {
        self.lock().agents.get_mut(agent).expect("the agent").status = "ARCHIVED".to_owned();
    }

    /// The one agent the mock holds.
    pub fn only_agent(&self) -> MockAgent {
        let state = self.lock();
        assert_eq!(
            state.agents.len(),
            1,
            "agents: {:?}",
            state.agents.keys().collect::<Vec<_>>()
        );
        state.agents.values().next().cloned().expect("an agent")
    }
}

fn answer(status: u16, body: &Value) -> Response {
    let status = StatusCode::from_u16(status).expect("a status");
    if status == StatusCode::NO_CONTENT {
        return status.into_response();
    }
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn error(status: u16, code: &str, message: &str) -> Response {
    answer(
        status,
        &json!({"error": {"code": code, "message": message}}),
    )
}

const ACTIVE: [&str; 3] = ["CREATING", "RUNNING", "WAITING_FOR_BACKGROUND_WORK"];

fn run_json(agent: &MockAgent, run: &MockRun) -> Value {
    let mut value = json!({
        "id": run.id,
        "agentId": agent.id,
        "status": run.status,
        "createdAt": "2026-12-17T10:00:00Z",
        "updatedAt": "2026-12-17T10:05:00Z",
    });
    if let Some(result) = &run.result {
        value["result"] = json!(result);
    }
    if !agent.branches.is_empty() {
        let branches: Vec<Value> = agent
            .branches
            .iter()
            .map(|(repo, branch, pr)| {
                let mut b = json!({"repoUrl": repo, "branch": branch});
                if let Some(pr) = pr {
                    b["prUrl"] = json!(pr);
                }
                b
            })
            .collect();
        value["git"] = json!({ "branches": branches });
    }
    value
}

fn agent_json(agent: &MockAgent) -> Value {
    let mut value = json!({
        "id": agent.id,
        "status": agent.status,
        "env": {"type": "cloud"},
        "url": format!("https://cursor.com/agents/{}", agent.id),
        "createdAt": "2026-12-17T10:00:00Z",
        "updatedAt": "2026-12-17T10:05:00Z",
        "repos": agent.repos,
        "autoCreatePR": agent.auto_create_pr,
    });
    if let Some(name) = &agent.name {
        value["name"] = json!(name);
    }
    if let Some(env) = &agent.env_name {
        value["env"]["name"] = json!(env);
    }
    if let Some(run) = agent.runs.last() {
        value["latestRunId"] = json!(run.id);
    }
    value
}

fn env_json(env: &MockEnvironment, full: bool) -> Value {
    let mut value = json!({
        "id": env.id,
        "name": env.name,
        "owner": env.owner,
        "repos": env.repos.iter().map(|r| json!({"url": r})).collect::<Vec<_>>(),
        "createdAt": "2026-12-17T09:00:00Z",
        "updatedAt": "2026-12-17T09:00:00Z",
    });
    if full {
        value["environmentJson"] = json!(env.environment_json);
        value["buildSettings"] = json!({"pullLatestCode": "when_stale", "stalenessThresholdHours": null, "installTimeoutMinutes": null});
    }
    value
}

fn query_value(query: &str, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

async fn handle(
    State(state): State<Arc<Mutex<MockState>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let authorization =
        headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut state = state.lock().expect("mock state");
    state.requests.push(Logged {
        method: method.clone(),
        path: path.clone(),
        query: query.clone(),
        authorization: authorization.clone(),
        body: body.clone(),
    });
    if authorization.as_deref() != Some(&format!("Bearer {KEY}")) {
        return answer(
            401,
            &json!({"code": "error", "message": "Invalid User API Key"}),
        );
    }
    if let Some(at) = state.injected.iter().position(|i| i.method == method && i.path == path) {
        let injected = state.injected.remove(at);
        return answer(injected.status, &injected.body);
    }
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (&method, segments.as_slice()) {
        (&Method::GET, ["v1", "me"]) => answer(
            200,
            &json!({"apiKeyName": "mock", "userEmail": "user@example.invalid"}),
        ),

        (&Method::GET, ["v1", "environments"]) => {
            let filter = query_value(&query, "query").map(|q| q.to_lowercase());
            let start: usize =
                query_value(&query, "cursor").and_then(|c| c.parse().ok()).unwrap_or(0);
            let all: Vec<&MockEnvironment> = state
                .environments
                .values()
                .filter(|e| filter.as_ref().is_none_or(|q| e.name.to_lowercase().contains(q)))
                .collect();
            let end = (start + state.env_page_size).min(all.len());
            let items: Vec<Value> =
                all[start.min(end)..end].iter().map(|e| env_json(e, false)).collect();
            let mut page = json!({ "items": items });
            if end < all.len() {
                page["nextCursor"] = json!(end.to_string());
            }
            answer(200, &page)
        }
        (&Method::POST, ["v1", "environments"]) => {
            let name = body["name"].as_str().unwrap_or_default().to_owned();
            let environment_json = body["environmentJson"].as_str().unwrap_or_default().to_owned();
            if name.is_empty() || environment_json.is_empty() || body["owner"].as_str().is_none() {
                return error(
                    400,
                    "validation_error",
                    "owner, name and environmentJson are required",
                );
            }
            if serde_json::from_str::<Value>(&environment_json).is_err() {
                return error(400, "validation_error", "environmentJson is not valid JSON");
            }
            if let Some(existing) = state.environments.values().find(|e| e.name == name) {
                return answer(
                    409,
                    &json!({"error": {"code": "environment_name_conflict", "message": "name taken", "environmentId": existing.id}}),
                );
            }
            let id = state.next_uuid();
            let env = MockEnvironment {
                id: id.clone(),
                name,
                owner: body["owner"].as_str().unwrap_or_default().to_owned(),
                repos: body["repos"]
                    .as_array()
                    .map(|r| {
                        r.iter().filter_map(|x| x["url"].as_str().map(str::to_owned)).collect()
                    })
                    .unwrap_or_default(),
                environment_json,
                builds: 0,
            };
            let created = env_json(&env, false);
            state.environments.insert(id, env);
            answer(201, &created)
        }
        (&Method::GET, ["v1", "environments", id]) => match state.environments.get(*id) {
            Some(env) => answer(200, &env_json(env, true)),
            None => error(404, "environment_not_found", "no such environment"),
        },
        (&Method::PATCH, ["v1", "environments", id]) => {
            let Some(env) = state.environments.get_mut(*id) else {
                return error(404, "environment_not_found", "no such environment");
            };
            match body["environmentJson"].as_str() {
                Some(text) if serde_json::from_str::<Value>(text).is_ok() => {
                    env.environment_json = text.to_owned();
                    answer(204, &Value::Null)
                }
                _ => error(400, "validation_error", "environmentJson is not valid JSON"),
            }
        }
        (&Method::POST, ["v1", "environments", id, "builds"]) => {
            let id = (*id).to_owned();
            let build = format!("bld-20261217-{}", state.next_uuid());
            match state.environments.get_mut(&id) {
                Some(env) => {
                    env.builds += 1;
                    answer(201, &json!({"id": build, "environmentId": id}))
                }
                None => error(404, "environment_not_found", "no such environment"),
            }
        }

        (&Method::POST, ["v1", "agents"]) => {
            let text = body["prompt"]["text"].as_str().unwrap_or_default().to_owned();
            if text.is_empty() {
                return error(400, "validation_error", "prompt.text is required");
            }
            let env_name = body["env"]["name"].as_str().map(str::to_owned);
            let repos = body["repos"].as_array().cloned().unwrap_or_default();
            if env_name.is_some() && !repos.is_empty() {
                return error(
                    400,
                    "validation_error",
                    "repos and a named environment are mutually exclusive",
                );
            }
            if let Some(name) = &env_name {
                if !state.environments.values().any(|e| &e.name == name) {
                    return error(400, "validation_error", "unknown environment");
                }
            }
            let agent_id = format!("bc-{}", state.next_uuid());
            let run_id = format!("run-{}", state.next_uuid());
            let agent = MockAgent {
                id: agent_id.clone(),
                name: body["name"].as_str().map(str::to_owned),
                status: "ACTIVE".to_owned(),
                env_name,
                repos,
                model: body["model"]["id"].as_str().map(str::to_owned),
                auto_create_pr: body["autoCreatePR"].as_bool().unwrap_or(false),
                runs: vec![MockRun {
                    id: run_id,
                    status: "CREATING".to_owned(),
                    prompt: text,
                    result: None,
                }],
                branches: Vec::new(),
                steers: Vec::new(),
            };
            let answer_body =
                json!({"agent": agent_json(&agent), "run": run_json(&agent, &agent.runs[0])});
            state.agents.insert(agent_id, agent);
            answer(201, &answer_body)
        }
        (&Method::GET, ["v1", "agents"]) => {
            let items: Vec<Value> = state.agents.values().rev().map(agent_json).collect();
            answer(200, &json!({ "items": items }))
        }
        (&Method::GET, ["v1", "agents", id]) => match state.agents.get(*id) {
            Some(agent) => answer(200, &agent_json(agent)),
            None => error(404, "agent_not_found", "no such agent"),
        },
        (&Method::GET, ["v1", "agents", id, "runs"]) => match state.agents.get(*id) {
            Some(agent) => {
                let items: Vec<Value> =
                    agent.runs.iter().rev().map(|r| run_json(agent, r)).collect();
                answer(200, &json!({ "items": items }))
            }
            None => error(404, "agent_not_found", "no such agent"),
        },
        (&Method::GET, ["v1", "agents", id, "runs", run_id]) => {
            let advance = state.advance_on_read;
            let Some(agent) = state.agents.get_mut(*id) else {
                return error(404, "agent_not_found", "no such agent");
            };
            let Some(at) = agent.runs.iter().position(|r| r.id == *run_id) else {
                return error(404, "run_not_found", "no such run");
            };
            let body = run_json(agent, &agent.runs[at]);
            if advance {
                let run = &mut agent.runs[at];
                run.status = match run.status.as_str() {
                    "CREATING" => "RUNNING".to_owned(),
                    "RUNNING" => {
                        run.result = Some("Done.".to_owned());
                        "FINISHED".to_owned()
                    }
                    other => other.to_owned(),
                };
            }
            answer(200, &body)
        }
        (&Method::POST, ["v1", "agents", id, "runs"]) => {
            let id = (*id).to_owned();
            let run_id = format!("run-{}", state.next_uuid());
            let Some(agent) = state.agents.get_mut(&id) else {
                return error(404, "agent_not_found", "no such agent");
            };
            if agent.status == "ARCHIVED" {
                return error(409, "agent_archived", "the agent is archived");
            }
            let text = body["prompt"]["text"].as_str().unwrap_or_default().to_owned();
            if text.is_empty() {
                return error(400, "validation_error", "prompt.text is required");
            }
            let active = agent
                .runs
                .last()
                .filter(|r| ACTIVE.contains(&r.status.as_str()))
                .map(|r| r.id.clone());
            if body["delivery"] == "steer" {
                agent.steers.push(text);
                return match active {
                    Some(run) => answer(202, &json!({"delivery": "steered", "runId": run})),
                    None => answer(202, &json!({"delivery": "queued"})),
                };
            }
            if active.is_some() {
                return error(409, "agent_busy", "the agent has an active run");
            }
            let run = MockRun {
                id: run_id,
                status: "CREATING".to_owned(),
                prompt: text,
                result: None,
            };
            let body = json!({"run": run_json(agent, &run)});
            agent.runs.push(run);
            answer(201, &body)
        }
        _ => error(
            404,
            "not_found",
            &format!("the mock has no route {method} {path}"),
        ),
    }
}
