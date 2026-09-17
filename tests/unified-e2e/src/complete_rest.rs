// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Focused Complete REST API E2E harness.
//!
//! Complete REST scenarios are small YAML files layered on top of the existing
//! unified-e2e process orchestrator. The only mocked production boundary is the
//! LLM API Proxy scenario; REST handlers, contract types, storage, SSE streams,
//! and workspace files are exercised through the real in-process server.

use crate::process_orchestrator::UltimateTestOrchestrator;
use ah_scenario_format::Scenario;
use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;

const DEFAULT_LLM_SCENARIO: &str = r#"name: complete-rest-noop-llm
timeline: []
"#;

/// Result of a successful focused Complete REST run.
#[derive(Debug, Clone)]
pub struct CompleteRestRun {
    pub scenario_name: String,
    pub evidence_dir: PathBuf,
}

/// Execution failure with a pointer to the evidence bundle.
#[derive(Debug)]
pub struct CompleteRestRunError {
    message: String,
    evidence_dir: Option<PathBuf>,
}

impl CompleteRestRunError {
    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn evidence_dir(&self) -> Option<&Path> {
        self.evidence_dir.as_deref()
    }
}

impl fmt::Display for CompleteRestRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.evidence_dir {
            Some(dir) => write!(f, "{}; evidence bundle: {}", self.message, dir.display()),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for CompleteRestRunError {}

impl From<anyhow::Error> for CompleteRestRunError {
    fn from(value: anyhow::Error) -> Self {
        Self {
            message: value.to_string(),
            evidence_dir: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompleteRestScenario {
    name: String,
    #[serde(default)]
    seed_files: Vec<SeedFile>,
    #[serde(default)]
    llm_scenario: Option<serde_yaml::Value>,
    #[serde(default)]
    rest_actions: Vec<RestAction>,
    #[serde(default)]
    sse_assertions: Vec<SseAssertion>,
    #[serde(default)]
    filesystem_assertions: Vec<FilesystemAssertion>,
    #[serde(default)]
    webui_assertions: Vec<WebUiAssertion>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedFile {
    path: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestAction {
    name: String,
    method: String,
    path: String,
    #[serde(default)]
    body: Option<serde_json::Value>,
    expect_status: u16,
    #[serde(default)]
    expect_body_contains: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SseAssertion {
    name: String,
    path: String,
    #[serde(default = "default_sse_timeout_ms")]
    timeout_ms: u64,
    contains: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilesystemAssertion {
    name: String,
    path: String,
    #[serde(default)]
    exists: Option<bool>,
    #[serde(default)]
    contains: Option<String>,
    #[serde(default)]
    equals: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebUiAssertion {
    name: String,
    #[serde(default)]
    enabled: bool,
}

fn default_sse_timeout_ms() -> u64 {
    1_000
}

/// Focused scenario harness for Complete REST API milestones.
pub struct CompleteRestHarness {
    base_workspace_fixture: PathBuf,
}

impl CompleteRestHarness {
    pub fn new(base_workspace_fixture: impl Into<PathBuf>) -> Self {
        Self {
            base_workspace_fixture: base_workspace_fixture.into(),
        }
    }

    pub async fn run_file(
        &self,
        scenario_path: &Path,
    ) -> std::result::Result<CompleteRestRun, CompleteRestRunError> {
        let raw = std::fs::read_to_string(scenario_path)
            .with_context(|| format!("failed to read scenario {}", scenario_path.display()))?;
        self.run_yaml(&raw).await
    }

    pub async fn run_yaml(
        &self,
        raw: &str,
    ) -> std::result::Result<CompleteRestRun, CompleteRestRunError> {
        let scenario: CompleteRestScenario =
            serde_yaml::from_str(raw).context("complete-rest scenario did not match contract")?;

        let generated = TempDir::new().context("failed to create complete-rest tempdir")?;
        let fixture_dir = generated.path().join("workspace-fixture");
        copy_dir_recursive(&self.base_workspace_fixture, &fixture_dir).with_context(|| {
            format!(
                "failed to copy base fixture {}",
                self.base_workspace_fixture.display()
            )
        })?;
        apply_seed_files(&fixture_dir, &scenario.seed_files)?;

        let proxy_scenario_path = generated.path().join("llm-scenario.yaml");
        let proxy_yaml = render_llm_scenario(&scenario)?;
        serde_yaml::from_str::<Scenario>(&proxy_yaml)
            .context("llmScenario is not a valid scenario-format document")?;
        std::fs::write(&proxy_scenario_path, proxy_yaml)
            .context("failed to write generated LLM scenario")?;

        let mut orch = UltimateTestOrchestrator::start(&proxy_scenario_path, &fixture_dir)
            .await
            .map_err(CompleteRestRunError::from)?;

        let result = run_with_orchestrator(&mut orch, &scenario, raw).await;
        let evidence_dir = orch.dump_dir.clone();
        orch.cleanup().await;

        match result {
            Ok(()) => Ok(CompleteRestRun {
                scenario_name: scenario.name,
                evidence_dir,
            }),
            Err(err) => Err(CompleteRestRunError {
                message: err.to_string(),
                evidence_dir: Some(evidence_dir),
            }),
        }
    }
}

async fn run_with_orchestrator(
    orch: &mut UltimateTestOrchestrator,
    scenario: &CompleteRestScenario,
    raw_scenario: &str,
) -> Result<()> {
    std::fs::write(
        orch.dump_dir.join("complete-rest-scenario.yaml"),
        raw_scenario,
    )
    .context("failed to write complete REST scenario evidence")?;
    std::fs::write(orch.dump_dir.join("sse-excerpts.jsonl"), "")
        .context("failed to initialize SSE evidence")?;

    orch.snapshot_workspace("workspace-before");

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .context("failed to build HTTP client")?;

    let run_result = async {
        for action in &scenario.rest_actions {
            run_rest_action(orch, &http, action).await?;
        }
        for assertion in &scenario.sse_assertions {
            run_sse_assertion(orch, &http, assertion).await?;
        }
        for assertion in &scenario.filesystem_assertions {
            run_filesystem_assertion(&orch.workspace_dir, assertion)?;
        }
        for assertion in &scenario.webui_assertions {
            if assertion.enabled {
                bail!(
                    "WebUI assertion '{}' is enabled, but the Complete REST M0 harness only records the optional contract field",
                    assertion.name
                );
            }
        }
        Ok(())
    }
    .await;

    orch.snapshot_workspace("workspace-after");
    orch.dump_workspace_listing();

    let summary = match &run_result {
        Ok(()) => format!(
            "# Complete REST E2E Evidence\n\nScenario: {}\nStatus: passed\n",
            scenario.name
        ),
        Err(err) => format!(
            "# Complete REST E2E Evidence\n\nScenario: {}\nStatus: failed\nFailure: {}\n",
            scenario.name, err
        ),
    };
    orch.write_summary(&summary);

    run_result
}

async fn run_rest_action(
    orch: &UltimateTestOrchestrator,
    http: &reqwest::Client,
    action: &RestAction,
) -> Result<()> {
    let method: Method = action
        .method
        .parse()
        .with_context(|| format!("invalid REST method for action '{}'", action.name))?;
    let request_id = format!("complete-rest-{}", uuid::Uuid::new_v4().as_simple());
    let url = format!(
        "{}{}",
        orch.server_url(),
        substitute_vars(&action.path, orch)
    );

    let mut request = http.request(method.clone(), &url).header("x-ah-e2e-request-id", &request_id);
    if let Some(body) = &action.body {
        request = request.json(&substitute_json_vars(body, orch));
    }

    let response = request
        .send()
        .await
        .with_context(|| format!("REST action '{}' request failed", action.name))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();

    append_jsonl(
        &orch.dump_dir.join("requests.jsonl"),
        &json!({
            "action": action.name,
            "requestId": request_id,
            "method": method.as_str(),
            "path": action.path,
            "status": status.as_u16(),
            "bodyExcerpt": excerpt(&body),
        }),
    )?;

    if status.as_u16() != action.expect_status {
        bail!(
            "REST action '{}' expected status {}, got {}",
            action.name,
            action.expect_status,
            status.as_u16()
        );
    }

    if let Some(expected) = &action.expect_body_contains {
        if !body.contains(expected) {
            bail!(
                "REST action '{}' response body did not contain {:?}",
                action.name,
                expected
            );
        }
    }

    Ok(())
}

async fn run_sse_assertion(
    orch: &UltimateTestOrchestrator,
    http: &reqwest::Client,
    assertion: &SseAssertion,
) -> Result<()> {
    let url = format!(
        "{}{}",
        orch.server_url(),
        substitute_vars(&assertion.path, orch)
    );
    let mut response = http
        .get(&url)
        .send()
        .await
        .with_context(|| format!("SSE assertion '{}' request failed", assertion.name))?;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(assertion.timeout_ms);
    let mut body = String::new();

    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), response.chunk()).await {
            Ok(Ok(Some(chunk))) => body.push_str(&String::from_utf8_lossy(&chunk)),
            Ok(Ok(None)) => break,
            _ => {}
        }
        if body.contains(&assertion.contains) {
            break;
        }
    }

    append_jsonl(
        &orch.dump_dir.join("sse-excerpts.jsonl"),
        &json!({
            "assertion": assertion.name,
            "path": assertion.path,
            "bodyExcerpt": excerpt(&body),
        }),
    )?;

    if !body.contains(&assertion.contains) {
        bail!(
            "SSE assertion '{}' did not observe {:?}",
            assertion.name,
            assertion.contains
        );
    }

    Ok(())
}

fn run_filesystem_assertion(workspace_dir: &Path, assertion: &FilesystemAssertion) -> Result<()> {
    let full_path = safe_workspace_path(workspace_dir, &assertion.path)?;
    if let Some(expected_exists) = assertion.exists {
        if full_path.exists() != expected_exists {
            bail!(
                "filesystem assertion '{}' expected exists={} for {}",
                assertion.name,
                expected_exists,
                assertion.path
            );
        }
    }

    if assertion.contains.is_some() || assertion.equals.is_some() {
        let content = std::fs::read_to_string(&full_path)
            .with_context(|| format!("failed to read asserted file {}", assertion.path))?;
        if let Some(expected) = &assertion.contains {
            if !content.contains(expected) {
                bail!(
                    "filesystem assertion '{}' expected {} to contain {:?}",
                    assertion.name,
                    assertion.path,
                    expected
                );
            }
        }
        if let Some(expected) = &assertion.equals {
            if content != *expected {
                bail!(
                    "filesystem assertion '{}' expected exact content for {}",
                    assertion.name,
                    assertion.path
                );
            }
        }
    }

    Ok(())
}

fn render_llm_scenario(scenario: &CompleteRestScenario) -> Result<String> {
    match &scenario.llm_scenario {
        Some(value) => serde_yaml::to_string(value).context("failed to serialize llmScenario"),
        None => Ok(DEFAULT_LLM_SCENARIO.to_string()),
    }
}

fn apply_seed_files(root: &Path, files: &[SeedFile]) -> Result<()> {
    for file in files {
        let path = safe_workspace_path(root, &file.path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create seed parent for {}", file.path))?;
        }
        std::fs::write(&path, &file.content)
            .with_context(|| format!("failed to write seed file {}", file.path))?;
    }
    Ok(())
}

fn safe_workspace_path(root: &Path, rel_path: &str) -> Result<PathBuf> {
    let path = Path::new(rel_path);
    anyhow::ensure!(
        !path.is_absolute(),
        "workspace-relative path must not be absolute: {}",
        rel_path
    );
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            _ => bail!("unsafe workspace-relative path: {}", rel_path),
        }
    }
    Ok(root.join(path))
}

fn substitute_vars(input: &str, orch: &UltimateTestOrchestrator) -> String {
    input
        .replace("{{serverUrl}}", &orch.server_url())
        .replace("{{workspacePath}}", &orch.workspace_dir.to_string_lossy())
}

fn substitute_json_vars(
    value: &serde_json::Value,
    orch: &UltimateTestOrchestrator,
) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(substitute_vars(s, orch)),
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(|v| substitute_json_vars(v, orch)).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), substitute_json_vars(value, orch)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn excerpt(body: &str) -> String {
    const LIMIT: usize = 4096;
    body.chars().take(LIMIT).collect()
}

fn append_jsonl(path: &Path, value: &serde_json::Value) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    use std::io::Write;
    writeln!(file, "{}", serde_json::to_string(value)?)
        .with_context(|| format!("failed to append {}", path.display()))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)
        .with_context(|| format!("failed to create directory {}", dst.display()))?;
    for entry in std::fs::read_dir(src)
        .with_context(|| format!("failed to read directory {}", src.display()))?
    {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoverageMatrix {
    version: u32,
    endpoints: Vec<CoverageEndpoint>,
    #[serde(default)]
    task_details_features: Vec<CoverageTaskDetailsFeature>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoverageEndpoint {
    endpoint: String,
    scenarios: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoverageTaskDetailsFeature {
    feature: String,
    scenarios: Vec<String>,
}

const REQUIRED_TASK_DETAILS_FEATURES: &[&str] = &[
    "task-details-session-dag-and-selected-leaf",
    "task-details-session-prompt-and-stop",
    "task-details-conversation-export",
    "task-details-snapshot-backed-diff",
    "task-details-session-file-browsing",
    "task-details-agentharborfs-branch-selection",
    "task-details-session-forking",
    "task-details-timeline-seek-and-branch",
    "task-details-open-ide-local-and-remote",
    "task-details-rich-feedback-completion",
    "task-details-context-files-and-planning-loop",
    "task-details-milestone-progress",
    "task-details-semantic-search",
    "task-details-token-metrics",
    "task-details-research-threads-and-feature-map",
    "task-details-manager-sdk-sub-session-surface",
];

#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Endpoint {
    method: String,
    path: String,
}

impl Endpoint {
    fn parse(input: &str) -> Result<Self> {
        let mut parts = input.split_whitespace();
        let method = parts.next().context("endpoint is missing method")?;
        let path = parts.next().context("endpoint is missing path")?;
        if parts.next().is_some() {
            bail!("endpoint has extra fields: {}", input);
        }
        Ok(Self {
            method: method.to_ascii_uppercase(),
            path: normalize_path(path),
        })
    }

    fn display(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// Verify the Complete REST coverage matrix against the implemented router.
pub fn verify_coverage_matrix(matrix_path: &Path, server_rs_path: &Path) -> Result<()> {
    let (matrix, implemented) = read_coverage_inputs(matrix_path, server_rs_path)?;
    verify_endpoint_coverage(&matrix, &implemented)
}

/// Verify the final Complete REST coverage gate for M16.
///
/// This gate is stricter than [`verify_coverage_matrix`]: it requires complete
/// implemented endpoint coverage and complete Task Details feature-surface
/// coverage, with failure messages that name the missing endpoints or features.
pub fn verify_coverage_matrix_green(matrix_path: &Path, server_rs_path: &Path) -> Result<()> {
    let (matrix, implemented) = read_coverage_inputs(matrix_path, server_rs_path)?;
    verify_endpoint_coverage(&matrix, &implemented)?;
    verify_task_details_feature_coverage(&matrix)
}

fn read_coverage_inputs(
    matrix_path: &Path,
    server_rs_path: &Path,
) -> Result<(CoverageMatrix, BTreeSet<Endpoint>)> {
    let matrix_yaml = std::fs::read_to_string(matrix_path)
        .with_context(|| format!("failed to read matrix {}", matrix_path.display()))?;
    let matrix: CoverageMatrix =
        serde_yaml::from_str(&matrix_yaml).context("coverage matrix YAML is invalid")?;
    anyhow::ensure!(
        matrix.version == 1,
        "unsupported coverage matrix version {}",
        matrix.version
    );

    let implemented = implemented_endpoints_from_server_rs(server_rs_path)?;
    Ok((matrix, implemented))
}

fn verify_endpoint_coverage(
    matrix: &CoverageMatrix,
    implemented: &BTreeSet<Endpoint>,
) -> Result<()> {
    let mut mapped = BTreeMap::new();
    let mut errors = Vec::new();

    for entry in &matrix.endpoints {
        if entry.scenarios.is_empty() {
            errors.push(format!("{} has no scenarios", entry.endpoint));
        }
        let endpoint = Endpoint::parse(&entry.endpoint)
            .with_context(|| format!("invalid matrix endpoint {}", entry.endpoint))?;
        if mapped.insert(endpoint.clone(), &entry.scenarios).is_some() {
            errors.push(format!("duplicate matrix endpoint {}", entry.endpoint));
        }
        if !implemented.contains(&endpoint) {
            errors.push(format!(
                "matrix references endpoint not registered by REST server: {} {}",
                endpoint.method, endpoint.path
            ));
        }
    }

    for endpoint in implemented {
        if !mapped.contains_key(endpoint) {
            errors.push(format!(
                "implemented REST endpoint missing from Complete REST coverage matrix: {}",
                endpoint.display()
            ));
        }
    }

    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }

    Ok(())
}

fn verify_task_details_feature_coverage(matrix: &CoverageMatrix) -> Result<()> {
    let mut covered = BTreeSet::new();
    let mut duplicate = BTreeSet::new();
    let mut empty_scenarios = Vec::new();

    for entry in &matrix.task_details_features {
        if !covered.insert(entry.feature.clone()) {
            duplicate.insert(entry.feature.clone());
        }
        if entry.scenarios.is_empty() {
            empty_scenarios.push(entry.feature.clone());
        }
    }

    let mut errors = Vec::new();
    if !duplicate.is_empty() {
        errors.push(format!(
            "Task Details feature coverage has duplicate features: {duplicate:#?}"
        ));
    }
    if !empty_scenarios.is_empty() {
        errors.push(format!(
            "Task Details feature coverage has features without scenarios: {empty_scenarios:#?}"
        ));
    }

    let required: BTreeSet<_> = REQUIRED_TASK_DETAILS_FEATURES
        .iter()
        .map(|feature| feature.to_string())
        .collect();
    let missing: Vec<_> = required.difference(&covered).cloned().collect();
    if !missing.is_empty() {
        errors.push(format!(
            "coverage matrix is missing Task Details features: {missing:#?}"
        ));
    }

    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }

    Ok(())
}

/// Verify that planned-status notes in the REST API spec are still accurate.
pub fn verify_rest_api_planned_status_annotations(
    api_path: &Path,
    server_rs_path: &Path,
    milestone_path: &Path,
) -> Result<()> {
    let content = std::fs::read_to_string(api_path)
        .with_context(|| format!("failed to read {}", api_path.display()))?;
    let implemented = implemented_endpoints_from_server_rs(server_rs_path)?;
    let milestone_statuses = complete_rest_milestone_statuses(milestone_path)?;
    let lines: Vec<&str> = content.lines().collect();
    let mut errors = Vec::new();

    match markdown_section_by_heading(&lines, "Tool Execution Pipelines") {
        Some(section) => {
            let section_body = lines[section.start..section.end].join("\n");
            if !section_body.contains("Status: Planned") {
                errors.push(format!(
                    "{}:{} section `Tool Execution Pipelines` must stay marked `Status: Planned` until REST routes are registered",
                    api_path.display(),
                    section.start + 1
                ));
            }
            if !has_unimplemented_rationale(&section_body) {
                errors.push(format!(
                    "{}:{} section `Tool Execution Pipelines` is planned but lacks an explicit unimplemented rationale",
                    api_path.display(),
                    section.start + 1
                ));
            }
        }
        None => errors.push(format!(
            "{}: missing `Tool Execution Pipelines` section",
            api_path.display()
        )),
    }

    for snippet in FORBIDDEN_API_DOC_SNIPPETS {
        if content.contains(snippet) {
            errors.push(format!(
                "{} contains stale REST API documentation snippet: {}",
                api_path.display(),
                snippet
            ));
        }
    }

    for snippet in REQUIRED_API_DOC_SNIPPETS {
        if !content.contains(snippet) {
            errors.push(format!(
                "{} is missing required implemented REST API documentation snippet: {}",
                api_path.display(),
                snippet
            ));
        }
    }

    for (idx, line) in lines.iter().enumerate() {
        if line.contains("Status: Planned") {
            let section = markdown_section_for_line(&lines, idx);
            let section_body = lines[section.start..section.end].join("\n");
            let endpoints = endpoint_mentions(&section_body);
            let implemented_mentions: Vec<_> = endpoints
                .iter()
                .filter(|endpoint| implemented.contains(*endpoint))
                .map(endpoint_label)
                .collect();
            if !implemented_mentions.is_empty() {
                errors.push(format!(
                    "{}:{} section `{}` is still marked `Status: Planned`, but these endpoints are registered in ah-rest-server: {}",
                    api_path.display(),
                    idx + 1,
                    section.heading,
                    implemented_mentions.join(", ")
                ));
            }

            let refs = milestone_refs(line);
            if !refs.is_empty()
                && refs.iter().all(|id| is_completed_milestone(&milestone_statuses, id))
            {
                errors.push(format!(
                    "{}:{} `Status: Planned` cites only completed milestones: {}",
                    api_path.display(),
                    idx + 1,
                    refs.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }

            let explicit_unimplemented = has_unimplemented_rationale(&section_body);
            let has_active_milestone = milestone_refs(&section_body)
                .iter()
                .any(|id| is_active_or_planned_milestone(&milestone_statuses, id));
            if !explicit_unimplemented && !has_active_milestone {
                errors.push(format!(
                    "{}:{} section `{}` has `Status: Planned` without an active/planned milestone reference or explicit unimplemented rationale",
                    api_path.display(),
                    idx + 1,
                    section.heading
                ));
            }
        }

        if has_stale_planned_milestone_phrase(line) {
            let refs = milestone_refs(line);
            if !refs.is_empty()
                && refs.iter().all(|id| is_completed_milestone(&milestone_statuses, id))
            {
                errors.push(format!(
                    "{}:{} planned text cites only completed milestones: {}",
                    api_path.display(),
                    idx + 1,
                    refs.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        }
    }

    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }

    Ok(())
}

const FORBIDDEN_API_DOC_SNIPPETS: &[&str] = &[
    "Planned Editor-Support BranchFS mutation endpoints",
    "/api/v1/sessions/{id}/workspace/files",
    "/api/v1/sessions/{id}/workspace/info",
    "/api/v1/sessions/{id}/workspace/download",
    "/api/v1/sessions/{id}/workspace/snapshot",
    "/api/v1/sessions/{id}/files/{filePath}/content",
    "/api/v1/sessions/{taskId}/sandbox-retarget",
    "/api/v1/sessions/{taskId}/sandbox-diff",
    "/api/v1/sessions/{taskId}/stash",
    "/api/v1/git/refs",
    "`paths` and `commands` are disabled in REST server mode",
];

const REQUIRED_API_DOC_SNIPPETS: &[&str] = &[
    "Implemented Editor-Support BranchFS mutation endpoints",
    "GET /api/v1/openapi.json",
    "GET /api/v1/manager/context-snapshot",
    "POST /api/v1/voice/transcriptions",
    "GET /api/v1/voice/tts/backends",
    "POST /api/v1/agentharborfs/share",
    "GET /api/v1/editor/windows",
    "POST /api/v1/sessions/{id}/checkpoint",
    "POST /api/v1/workspaces/prepare",
    "POST /api/v1/delta/apply",
    "GET /api/v1/metrics/tokens",
];

/// Verify that API.md does not contain unresolved uppercase TODO markers.
pub fn verify_rest_api_no_todo_markers(api_path: &Path) -> Result<()> {
    let content = std::fs::read_to_string(api_path)
        .with_context(|| format!("failed to read {}", api_path.display()))?;
    let mut errors = Vec::new();

    for (idx, line) in content.lines().enumerate() {
        if has_unresolved_todo_marker(line) && !is_allowed_todo_literal(line) {
            errors.push(format!(
                "{}:{} contains unresolved TODO marker: {}",
                api_path.display(),
                idx + 1,
                line.trim()
            ));
        }
    }

    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }

    Ok(())
}

fn has_unresolved_todo_marker(line: &str) -> bool {
    line.match_indices("TODO").any(|(idx, _)| {
        let before = line[..idx].chars().next_back();
        let after = line[idx + "TODO".len()..].chars().next();
        before.is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
            && after.is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
    })
}

fn is_allowed_todo_literal(line: &str) -> bool {
    // No intentional `TODO` literals are currently allowed in API.md. If the
    // REST contract ever needs one as literal example data, add the exact line
    // here with a narrow rationale instead of weakening the marker check.
    const ALLOWED_TODO_LITERALS: &[&str] = &[];
    ALLOWED_TODO_LITERALS.contains(&line.trim())
}

fn implemented_endpoints_from_server_rs(path: &Path) -> Result<BTreeSet<Endpoint>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let lines: Vec<&str> = content.lines().collect();
    let mut prefix: Option<&str> = None;
    let mut endpoints = BTreeSet::new();

    for (idx, line) in lines.iter().enumerate() {
        if line.contains("let api_routes") {
            prefix = Some("/api/v1");
        } else if line.contains("let onboard_routes") {
            prefix = Some("/api");
        } else if line.contains("let openapi_routes") {
            prefix = None;
        }

        if !line.contains(".route(") {
            continue;
        }
        let Some(prefix) = prefix else {
            continue;
        };

        let Some(snippet) = extract_route_call(&lines[idx..]) else {
            continue;
        };
        let Some(route_path) = extract_route_path(&snippet) else {
            continue;
        };
        let methods = extract_route_methods(&snippet);
        if methods.is_empty() {
            continue;
        }
        let normalized_path = normalize_path(&format!("{prefix}{route_path}"));
        for method in methods {
            endpoints.insert(Endpoint {
                method: method.to_string(),
                path: normalized_path.clone(),
            });
        }
    }

    anyhow::ensure!(
        !endpoints.is_empty(),
        "no REST endpoints parsed from {}",
        path.display()
    );
    Ok(endpoints)
}

fn endpoint_label(endpoint: &Endpoint) -> String {
    format!("{} {}", endpoint.method, endpoint.path)
}

#[derive(Debug)]
struct MarkdownSection {
    heading: String,
    start: usize,
    end: usize,
}

fn markdown_section_for_line(lines: &[&str], line_index: usize) -> MarkdownSection {
    let (start, level, heading) = lines[..=line_index]
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, line)| {
            markdown_heading(line).map(|(level, heading)| (idx, level, heading))
        })
        .unwrap_or((0, 0, "(document)".to_string()));

    let end = if level == 0 {
        lines.len()
    } else {
        lines
            .iter()
            .enumerate()
            .skip(line_index + 1)
            .find_map(|(idx, line)| {
                markdown_heading(line)
                    .and_then(|(next_level, _)| (next_level <= level).then_some(idx))
            })
            .unwrap_or(lines.len())
    };

    MarkdownSection {
        heading,
        start,
        end,
    }
}

fn markdown_section_by_heading(lines: &[&str], heading: &str) -> Option<MarkdownSection> {
    lines.iter().enumerate().find_map(|(idx, line)| {
        markdown_heading(line)
            .filter(|(_, found_heading)| found_heading == heading)
            .map(|_| markdown_section_for_line(lines, idx))
    })
}

fn markdown_heading(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let level = trimmed.chars().take_while(|ch| *ch == '#').count();
    if level == 0 || !trimmed[level..].starts_with(' ') {
        return None;
    }
    Some((level, trimmed[level..].trim().to_string()))
}

fn has_unimplemented_rationale(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("unimplemented")
        || lower.contains("not yet handled")
        || lower.contains("not yet exposed")
        || lower.contains("not implemented")
}

fn endpoint_mentions(section_body: &str) -> Vec<Endpoint> {
    const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];
    let mut endpoints = Vec::new();

    for line in section_body.lines() {
        for method in METHODS {
            let needle = format!("{method} /api");
            let mut offset = 0;
            while let Some(relative) = line[offset..].find(&needle) {
                let start = offset + relative;
                let rest = &line[start..];
                let mut parts = rest.split_whitespace();
                let Some(parsed_method) = parts.next() else {
                    break;
                };
                let Some(raw_path) = parts.next() else {
                    break;
                };
                let path = raw_path.trim_matches(|ch: char| {
                    matches!(ch, '`' | '\'' | '"' | ',' | '.' | ')' | '(')
                });
                if let Ok(endpoint) = Endpoint::parse(&format!("{parsed_method} {path}")) {
                    endpoints.push(endpoint);
                }
                offset = start + needle.len();
            }
        }
    }

    endpoints.sort();
    endpoints.dedup();
    endpoints
}

fn complete_rest_milestone_statuses(path: &Path) -> Result<BTreeMap<String, String>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let mut statuses = BTreeMap::new();
    let mut current_milestone: Option<String> = None;

    for line in content.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("** M") {
            let id_digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            current_milestone = (!id_digits.is_empty()).then(|| format!("M{id_digits}"));
            continue;
        }
        if let (Some(id), Some(status)) =
            (current_milestone.as_ref(), trimmed.strip_prefix(":status:"))
        {
            statuses.insert(id.clone(), status.trim().to_ascii_lowercase());
        }
    }

    anyhow::ensure!(
        !statuses.is_empty(),
        "no Complete REST milestone statuses parsed from {}",
        path.display()
    );
    Ok(statuses)
}

fn milestone_refs(text: &str) -> BTreeSet<String> {
    let mut refs = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'M'
            && index + 1 < bytes.len()
            && bytes[index + 1].is_ascii_digit()
            && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())
        {
            let mut end = index + 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end == bytes.len() || !bytes[end].is_ascii_alphanumeric() {
                refs.insert(text[index..end].to_string());
            }
            index = end;
        } else {
            index += 1;
        }
    }

    refs
}

fn has_stale_planned_milestone_phrase(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("planned, m")
        || lower.contains("planned in m")
        || lower.contains("planned (m")
        || lower.contains("planned by m")
}

fn is_completed_milestone(statuses: &BTreeMap<String, String>, id: &str) -> bool {
    matches!(
        statuses.get(id).map(String::as_str),
        Some("completed" | "done")
    )
}

fn is_active_or_planned_milestone(statuses: &BTreeMap<String, String>, id: &str) -> bool {
    matches!(
        statuses.get(id).map(String::as_str),
        Some("planned" | "active" | "in_progress" | "in-progress" | "implemented")
    )
}

fn extract_route_path(snippet: &str) -> Option<String> {
    let marker = ".route(";
    let start = snippet.find(marker)? + marker.len();
    let rest = &snippet[start..];
    let first_quote = rest.find('"')? + 1;
    let rest = &rest[first_quote..];
    let second_quote = rest.find('"')?;
    Some(rest[..second_quote].to_string())
}

/// Return exactly one balanced `.route(...)` expression.
///
/// Router registrations are commonly formatted across several lines, and a
/// single path can chain multiple methods (for example `get(...).post(...)`).
/// A fixed line window either truncates long registrations or leaks methods
/// from the following route, so track parentheses while respecting strings.
fn extract_route_call(lines: &[&str]) -> Option<String> {
    let source = lines.join("\n");
    let marker = ".route(";
    let start = source.find(marker)?;
    let mut depth = 0_u32;
    let mut in_string = false;
    let mut escaped = false;

    for (offset, ch) in source[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(source[start..start + offset + ch.len_utf8()].to_string());
                }
            }
            _ => {}
        }
    }

    None
}

fn extract_route_methods(snippet: &str) -> Vec<&'static str> {
    [
        ("get(", "GET"),
        ("post(", "POST"),
        ("put(", "PUT"),
        ("patch(", "PATCH"),
        ("delete(", "DELETE"),
    ]
    .into_iter()
    .filter(|(needle, _)| snippet.contains(needle))
    .map(|(_, method)| method)
    .collect()
}

fn normalize_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let mut normalized = String::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        normalized.push('/');
        if segment.starts_with(':')
            || segment.starts_with('*')
            || (segment.starts_with('{') && segment.ends_with('}'))
        {
            normalized.push_str("{param}");
        } else {
            normalized.push_str(segment);
        }
    }
    if normalized.is_empty() {
        "/".to_string()
    } else {
        normalized
    }
}
