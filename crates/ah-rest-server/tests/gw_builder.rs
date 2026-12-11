// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed graph builders and structured control — `specs/Graph-Workflows.md`
//! §"Graph definition and builder" and §"Graph validation", milestone GW3 of
//! `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`.
//!
//! [`e2e_gw_builder_validation_and_roundtrip`] is the milestone's
//! verification. It boots a real server over real task storage, creates a
//! task, and runs two real BUILDER PROGRAMS as separate processes — one
//! written against `@agent-harbor/workflow-sdk` (TypeScript, run by `tsx`
//! against the package sources) and one against `agent_harbor.graph`
//! (Python) — that build the same set of graphs. Each program:
//!
//! 1. negotiates the workflow-graph contract with the server
//!    (`GET /sdk` → `contracts.workflowGraph`, `limits.graphNodes`/`graphDepth`);
//! 2. builds graphs with the typed constructors: the spec's promotion loop
//!    (repeat-until over a workflow invocation and a typed observation, with
//!    carried state), the same loop laid out differently, a graph of nested
//!    scopes (a script asset pinned from disk, an all-join whose branches'
//!    results are visible after it, a concurrent wait whose result is the
//!    waited node's typed result, a condition, a for-each whose loop variable
//!    is typed by the input schema, deadline/event/human waits, an extension
//!    node), a graph of scope, cycle, typed-port, unknown-observation, constant
//!    and type errors, a graph holding closures, a graph of an unsupported
//!    schema version, and the nested-scopes graph against a contract that does
//!    not offer `forEach`;
//! 3. validates each with its SDK's port of the validator and, when valid,
//!    writes `workflow.graph.json` and `workflow.layout.json`, then re-reads
//!    the canonical file and re-serializes it.
//!
//! The test then holds every result to the SERVER's validator
//! (`ah_rest_server::workflow_graph`, the contract crate's rules with the
//! server's JSON Schema compiler and advertised limits): the canonical bytes
//! the SDKs wrote are what the server's typed contract re-serializes them to,
//! with the same digest, and the same in both languages; layout files parse
//! into the contract's `WorkflowLayout` and re-serialize identically, and
//! moving nodes leaves the digest alone; each invalid graph gets exactly the
//! diagnostics the SDK reported (code, field, node); closures never reach a
//! document; and the asset bundle is checked byte for byte.
//!
//! ## Test doubles, and why each is unavoidable
//!
//! - **No executor runs anything.** The server is built with
//!   `DefaultServerDependencies::new_read_only`: GW3 constructs and validates
//!   graphs, and constructing a graph executes nothing — which this test
//!   relies on rather than mocks. (Graph lowering and execution are GW4.)

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    future::Future,
    io::Write as _,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::workflow::{WorkflowDefinition, WorkflowLayout};
use ah_rest_api_contract::workflow_graph::{
    GraphDiagnostic, GraphValidationContext, validate_workflow_definition,
};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::workflow_graph::{
    compile_definition, server_context, validate_definition, validate_layout,
};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, sdk_auth::SdkTokenIssuer,
};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::{process::Command, task::JoinHandle};

// ---------------------------------------------------------------------------
// Logging (one file per test; printed only on failure)
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: File,
    /// Set once the scenario has passed; until then a drop — a panic or an
    /// early `Err` return alike — prints where the log is.
    passed: bool,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-gw3-{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create test log");
        Self {
            path,
            file,
            passed: false,
        }
    }

    fn pass(&mut self) {
        self.passed = true;
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if !self.passed {
            let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

type HeapFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Builds the future `make` returns on the heap, so the large server startup
/// futures do not inflate the awaiting frames (see `gw_operations.rs`).
fn on_heap<'a, Fut>(make: impl FnOnce() -> Fut) -> HeapFuture<'a, Fut::Output>
where
    Fut: Future + Send + 'a,
{
    Box::pin(make())
}

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    handle: JoinHandle<()>,
}

async fn start_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: None,
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = on_heap(|| DefaultServerDependencies::new_read_only(config.clone())).await?;
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let server = on_heap(move || Server::with_state(config, state)).await?;
    let bound = on_heap(move || server.bind()).await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(on_heap(move || async move {
        bound.serve().await.expect("server should run");
    }));
    let http = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(RunningServer {
        base_url,
        sdk_issuer,
        handle,
    })
}

async fn create_task(server: &RunningServer, workspace: &Path) -> anyhow::Result<String> {
    fs::create_dir_all(workspace)?;
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "author a workflow graph".to_string(),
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
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        requires: Vec::new(),
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    Ok(created.task_id)
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate lives under crates/")
        .to_path_buf()
}

// ---------------------------------------------------------------------------
// The builder programs
// ---------------------------------------------------------------------------

/// The script asset the nested-scopes graph pins from disk.
const PREPARE_SCRIPT: &str = "// Collect the files a review needs.\nconsole.log('prepare');\n";

/// The TypeScript builder program: real constructors, real negotiation.
const TS_PROGRAM: &str = r#"
import fs from 'node:fs';
import path from 'node:path';
import { TaskOrchestrationSDK, canonicalWorkflowDefinition, type GraphValidationContext } from '@agent-harbor/sdk';
import {
  GraphBuildError, action, and, condition, defineGraph, eq, exists, extension, forEach, inputRef, length, literal,
  observe, parallel, ref, repeatUntil, script, sequence, session, stateRef, validateGraph, waitForDeadline,
  waitForEvent, waitForHuman, waitForNode, workflow, writeGraph, type WorkflowGraph,
} from '@agent-harbor/workflow-sdk';

const out = process.env.GW3_OUT!;
const assetRoot = process.env.GW3_ASSETS!;

const Divergence = {
  type: 'object', required: ['commitsAhead'],
  properties: { commitsAhead: { type: 'integer' }, commitsBehind: { type: 'integer' } },
} as const;
const Verdict = { type: 'object', required: ['verdict'], properties: { verdict: { enum: ['clean', 'dirty'] } } } as const;

function promotion(x: number): Promise<WorkflowGraph> {
  const divergence = observe('divergence', 'repository.branch-divergence', {
    input: { repository: inputRef('repository') }, outputSchema: Divergence, position: { x, y: 40 },
  });
  return defineGraph({
    id: 'agents-promotion',
    inputSchema: { type: 'object', required: ['repository'], properties: { repository: { type: 'string' } } },
    body: repeatUntil('promote', {
      maxIterations: 5,
      carried: [{ name: 'rounds', initial: 0, next: stateRef('rounds') }],
      body: sequence('round', [
        workflow('campaign', 'agents-to-dev@rev-1', { input: { repository: inputRef('repository'), round: stateRef('rounds') } }),
        divergence,
      ], { collapsed: true }),
      until: eq(divergence.out('commitsAhead'), 0),
      position: { x: 0, y: 0 },
    }),
    output: divergence.out('commitsBehind'),
  });
}

function nested(): Promise<WorkflowGraph> {
  const prepare = script('prepare', 'scripts/prepare.mjs', {
    input: { ticket: inputRef('ticket') },
    outputSchema: { type: 'object', properties: { files: { type: 'array', items: { type: 'string' } } } },
    position: { x: 10, y: 10 },
  });
  const reviewA = session('review-a', { role: 'reviewer', prompt: 'Review A.', input: { files: prepare.out('files') }, outputSchema: Verdict });
  const reviewB = session('review-b', { role: 'reviewer', prompt: 'Review B.', outputSchema: Verdict });
  const afterA = waitForNode('after-a', reviewA);
  return defineGraph({
    id: 'nested-scopes',
    assetRoot,
    inputSchema: {
      type: 'object',
      properties: {
        ticket: { type: 'string' }, deadline: { type: 'string' },
        items: { type: 'array', items: { type: 'object', properties: { path: { type: 'string' } } } },
      },
    },
    body: sequence('main', [
      prepare,
      parallel('reviews', [reviewA, sequence('branch-b', [reviewB, afterA])]),
      condition('clean', and(eq(reviewA.out('verdict'), 'clean'), eq(afterA.out('verdict'), 'clean')), {
        whenTrue: action('notify', 'slack.post', { input: { text: 'merged' } }),
        whenFalse: waitForHuman('ask', 'Merge anyway?', { timeoutSeconds: 3600 }),
      }),
      forEach<{ path: string }>('per-item', {
        items: inputRef('items'), as: 'item', itemKey: 'path', maxConcurrency: 2,
        body: item => session('fix', { role: 'implementation', prompt: 'Fix one item.', input: { path: item.ref('path') } }),
      }),
      waitForDeadline('until-deadline', inputRef('deadline')),
      waitForEvent('closed', 'ticket.closed', { correlation: inputRef('ticket'), timeoutSeconds: 86400 }),
      extension('audit', 'acme.audit', '2', { payload: { level: 'full', sample: 0.25, ratio: 12.0, tiny: 1e-7, micro: 0.000001 } }),
    ], { collapsed: false }),
    output: reviewB.out('verdict'),
    policies: { completion: { kind: 'outputPredicate', predicate: exists('review-b.verdict') }, resources: { maxConcurrency: 4 } },
  });
}

function invalid(): Promise<WorkflowGraph> {
  const ci = observe('ci', 'ci.status', { outputSchema: { type: 'object', properties: { green: { type: 'boolean' } } } });
  return defineGraph({
    id: 'invalid-scopes',
    body: sequence('main', [
      session('early', { role: 'reviewer', prompt: 'p', input: { later: ref('late') } }),
      parallel('fan', [
        sequence('a', [waitForNode('a-waits', 'b-work'), session('a-work', { role: 'reviewer', prompt: 'p' })]),
        sequence('b', [waitForNode('b-waits', 'a-work'), session('b-work', { role: 'reviewer', prompt: 'p', input: { peer: ref('a-work') } })]),
      ]),
      ci,
      condition('gate', exists('ci.green'), { whenTrue: action('merge', 'forge.merge') }),
      condition('typo', eq(ref('ci.gren'), true), { whenTrue: extension('t1', 'acme.x', '1') }),
      repeatUntil('loop', { maxIterations: 3, until: literal(false), body: extension('l1', 'acme.x', '1') }),
      condition('typed', length(ref('ci')), { whenTrue: extension('t2', 'acme.x', '1') }),
      session('late', { role: 'reviewer', prompt: 'p' }),
    ]),
  });
}

function closures(): Promise<WorkflowGraph> {
  return defineGraph({
    id: 'closures',
    body: sequence('main', [
      condition('gate', (() => true) as never, { whenTrue: extension('x', 'acme.x', '1') }),
      session('s', { role: 'reviewer', prompt: 'p', input: { cb: ((v: unknown) => v) as never } }),
    ]),
  });
}

async function main(): Promise<void> {
  const sdk = new TaskOrchestrationSDK();
  const context = await sdk.negotiateWorkflowGraph();
  const narrowed: GraphValidationContext = {
    ...context,
    contract: { ...context.contract!, nodeKinds: context.contract!.nodeKinds.filter(kind => kind !== 'forEach') },
  };
  const report: Record<string, unknown> = { context };
  const attempt = async (name: string, build: () => Promise<WorkflowGraph>, ctx: GraphValidationContext = context) => {
    let graph: WorkflowGraph;
    try {
      graph = await build();
    } catch (error) {
      if (!(error instanceof GraphBuildError)) throw error;
      report[name] = { buildError: error.diagnostics };
      return;
    }
    const diagnostics = validateGraph(graph, ctx);
    const entry: Record<string, unknown> = { definition: graph.definition, layout: graph.layout, diagnostics };
    if (diagnostics.length === 0) {
      const dir = path.join(out, name);
      const compiled = await writeGraph(graph, dir, ctx);
      const reread = JSON.parse(fs.readFileSync(path.join(dir, 'workflow.graph.json'), 'utf8'));
      entry['compiled'] = compiled;
      entry['fixpoint'] = canonicalWorkflowDefinition(reread).canonical === compiled.definition;
    }
    report[name] = entry;
  };
  await attempt('promotion', () => promotion(120.5));
  await attempt('promotion-moved', () => promotion(-300));
  await attempt('nested', nested);
  await attempt('invalid', invalid);
  await attempt('closures', closures);
  await attempt('version', () => defineGraph({ id: 'v2', schemaVersion: 2, body: extension('x', 'acme.x', '1') }));
  await attempt('narrowed', nested, narrowed);
  fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify(report));
}

main().catch(error => {
  console.error(error);
  process.exit(1);
});
"#;

/// The Python builder program: the same graphs, built with `agent_harbor.graph`.
const PY_PROGRAM: &str = r#"
import json
import os

from agent_harbor import TaskOrchestrationSDK
from agent_harbor.graph import (
    GraphBuildError, action, and_, carried, condition, define_graph, eq, exists, extension, for_each, input_ref,
    length, literal, observe, parallel, ref, repeat_until, script, sequence, session, state_ref, wait_for_deadline,
    wait_for_event, wait_for_human, wait_for_node, workflow,
)
from agent_harbor.workflow_graph import canonical_workflow_definition

OUT = os.environ["GW3_OUT"]
ASSETS = os.environ["GW3_ASSETS"]
DIVERGENCE = {
    "type": "object", "required": ["commitsAhead"],
    "properties": {"commitsAhead": {"type": "integer"}, "commitsBehind": {"type": "integer"}},
}
VERDICT = {"type": "object", "required": ["verdict"], "properties": {"verdict": {"enum": ["clean", "dirty"]}}}


def promotion(x):
    divergence = observe("divergence", "repository.branch-divergence",
                         input={"repository": input_ref("repository")}, output_schema=DIVERGENCE, position=(x, 40))
    return define_graph(
        "agents-promotion",
        repeat_until(
            "promote",
            max_iterations=5,
            carried=[carried("rounds", 0, state_ref("rounds"))],
            body=sequence("round", [
                workflow("campaign", "agents-to-dev@rev-1",
                         input={"repository": input_ref("repository"), "round": state_ref("rounds")}),
                divergence,
            ], collapsed=True),
            until=eq(divergence.out("commitsAhead"), 0),
            position=(0, 0),
        ),
        input_schema={"type": "object", "required": ["repository"], "properties": {"repository": {"type": "string"}}},
        output=divergence.out("commitsBehind"),
    )


def nested():
    prepare = script("prepare", "scripts/prepare.mjs", input={"ticket": input_ref("ticket")},
                     output_schema={"type": "object", "properties": {"files": {"type": "array", "items": {"type": "string"}}}},
                     position=(10, 10))
    review_a = session("review-a", role="reviewer", prompt="Review A.", input={"files": prepare.out("files")}, output_schema=VERDICT)
    review_b = session("review-b", role="reviewer", prompt="Review B.", output_schema=VERDICT)
    after_a = wait_for_node("after-a", review_a)
    return define_graph(
        "nested-scopes",
        sequence("main", [
            prepare,
            parallel("reviews", [review_a, sequence("branch-b", [review_b, after_a])]),
            condition("clean", and_(eq(review_a.out("verdict"), "clean"), eq(after_a.out("verdict"), "clean")),
                      when_true=action("notify", "slack.post", input={"text": "merged"}),
                      when_false=wait_for_human("ask", "Merge anyway?", timeout_seconds=3600)),
            for_each("per-item", items=input_ref("items"), binding="item", item_key="path", max_concurrency=2,
                     body=lambda item: session("fix", role="implementation", prompt="Fix one item.",
                                               input={"path": item.ref("path")})),
            wait_for_deadline("until-deadline", input_ref("deadline")),
            wait_for_event("closed", "ticket.closed", correlation=input_ref("ticket"), timeout_seconds=86400),
            extension("audit", "acme.audit", "2", payload={"level": "full", "sample": 0.25, "ratio": 12.0, "tiny": 1e-7, "micro": 0.000001}),
        ]),
        asset_root=ASSETS,
        input_schema={
            "type": "object",
            "properties": {
                "ticket": {"type": "string"}, "deadline": {"type": "string"},
                "items": {"type": "array", "items": {"type": "object", "properties": {"path": {"type": "string"}}}},
            },
        },
        output=review_b.out("verdict"),
        policies={"completion": {"kind": "outputPredicate", "predicate": exists("review-b.verdict")},
                  "resources": {"maxConcurrency": 4}},
    )


def invalid():
    ci = observe("ci", "ci.status", output_schema={"type": "object", "properties": {"green": {"type": "boolean"}}})
    return define_graph("invalid-scopes", sequence("main", [
        session("early", role="reviewer", prompt="p", input={"later": ref("late")}),
        parallel("fan", [
            sequence("a", [wait_for_node("a-waits", "b-work"), session("a-work", role="reviewer", prompt="p")]),
            sequence("b", [wait_for_node("b-waits", "a-work"),
                           session("b-work", role="reviewer", prompt="p", input={"peer": ref("a-work")})]),
        ]),
        ci,
        condition("gate", exists("ci.green"), when_true=action("merge", "forge.merge")),
        condition("typo", eq(ref("ci.gren"), True), when_true=extension("t1", "acme.x", "1")),
        repeat_until("loop", max_iterations=3, until=literal(False), body=extension("l1", "acme.x", "1")),
        condition("typed", length(ref("ci")), when_true=extension("t2", "acme.x", "1")),
        session("late", role="reviewer", prompt="p"),
    ]))


def closures():
    return define_graph("closures", sequence("main", [
        condition("gate", lambda: True, when_true=extension("x", "acme.x", "1")),
        session("s", role="reviewer", prompt="p", input={"cb": lambda v: v}),
    ]))


sdk = TaskOrchestrationSDK(timeout=30)
context = sdk.negotiate_workflow_graph()
narrowed = {**context, "contract": {**context["contract"],
                                     "nodeKinds": [k for k in context["contract"]["nodeKinds"] if k != "forEach"]}}
report = {"context": context}


def attempt(name, build, ctx=context):
    try:
        graph = build()
    except GraphBuildError as error:
        report[name] = {"buildError": error.diagnostics}
        return
    diagnostics = graph.validate(ctx)
    entry = {"definition": graph.definition, "layout": graph.layout, "diagnostics": diagnostics}
    if not diagnostics:
        directory = os.path.join(OUT, name)
        compiled = graph.write(directory, ctx)
        with open(os.path.join(directory, "workflow.graph.json"), encoding="utf-8") as handle:
            reread = json.load(handle)
        entry["compiled"] = {"definition": compiled.definition, "digest": compiled.digest, "layout": compiled.layout}
        entry["fixpoint"] = canonical_workflow_definition(reread)["canonical"] == compiled.definition
    report[name] = entry


attempt("promotion", lambda: promotion(120.5))
attempt("promotion-moved", lambda: promotion(-300))
attempt("nested", nested)
attempt("invalid", invalid)
attempt("closures", closures)
attempt("version", lambda: define_graph("v2", extension("x", "acme.x", "1"), schema_version=2))
attempt("narrowed", nested, narrowed)
with open(os.path.join(OUT, "report.json"), "w", encoding="utf-8") as handle:
    json.dump(report, handle)
"#;

/// Run one builder program to completion and return its report.
async fn run_program(
    mut command: Command,
    out: &Path,
    assets: &Path,
    base_url: &str,
    token: &str,
    name: &str,
    log: &mut TestLog,
) -> anyhow::Result<Value> {
    fs::create_dir_all(out)?;
    let output = command
        .env("AH_SDK_BASE_URL", format!("{base_url}/api/v1"))
        .env("AH_SDK_TOKEN", token)
        .env("GW3_OUT", out)
        .env("GW3_ASSETS", assets)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(300), output).await??;
    log.record(format!("{name} status={}", output.status));
    log.record(format!(
        "{name} stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    ));
    log.record(format!(
        "{name} stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    ));
    anyhow::ensure!(output.status.success(), "the {name} builder program failed");
    let report: Value = serde_json::from_slice(&fs::read(out.join("report.json"))?)?;
    log.record(format!("{name} report: {report:#}"));
    Ok(report)
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

type Triple = (String, String, Option<String>);

fn triples_of(value: &Value) -> BTreeSet<Triple> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("a diagnostic list, not {value}"))
        .iter()
        .map(|d| {
            (
                d["code"].as_str().expect("code").to_string(),
                d["field"].as_str().expect("field").to_string(),
                d.get("node").and_then(Value::as_str).map(str::to_string),
            )
        })
        .collect()
}

fn triples(diagnostics: &[GraphDiagnostic]) -> BTreeSet<Triple> {
    diagnostics
        .iter()
        .map(|d| (d.code.as_str().to_string(), d.field.clone(), d.node.clone()))
        .collect()
}

fn expect(list: &[(&str, &str, Option<&str>)]) -> BTreeSet<Triple> {
    list.iter()
        .map(|(code, field, node)| {
            (
                code.to_string(),
                field.to_string(),
                node.map(str::to_string),
            )
        })
        .collect()
}

/// A valid graph the program wrote: the server's typed contract re-serializes
/// the SDK's canonical bytes to themselves (one digest), the SDK re-reads them
/// to themselves, and the layout round-trips through `WorkflowLayout`.
/// Returns `(canonical, digest, layout)`.
fn check_compiled(
    lang: &str,
    name: &str,
    entry: &Value,
    out: &Path,
    bundle: &BTreeMap<String, Vec<u8>>,
    log: &mut TestLog,
) -> anyhow::Result<(String, String, String)> {
    assert_eq!(
        entry["diagnostics"],
        json!([]),
        "{lang}/{name}: the SDK found it valid"
    );
    assert_eq!(
        entry["fixpoint"],
        json!(true),
        "{lang}/{name}: the SDK re-reads its canonical bytes to themselves"
    );
    let compiled = &entry["compiled"];
    let canonical = compiled["definition"].as_str().expect("definition").to_string();
    let digest = compiled["digest"].as_str().expect("digest").to_string();
    let layout_text = compiled["layout"].as_str().expect("layout").to_string();

    let written = fs::read_to_string(out.join(name).join("workflow.graph.json"))?;
    assert_eq!(
        written,
        format!("{canonical}\n"),
        "{lang}/{name}: workflow.graph.json holds the canonical bytes"
    );
    let written_layout = fs::read_to_string(out.join(name).join("workflow.layout.json"))?;
    assert_eq!(
        written_layout,
        format!("{layout_text}\n"),
        "{lang}/{name}: workflow.layout.json holds the layout"
    );

    // The server's validator over the bytes the program wrote.
    let raw: Value = serde_json::from_str(&canonical)?;
    let server = compile_definition(&raw, Some(bundle)).map_err(|error| {
        anyhow::anyhow!("{lang}/{name}: the server refused a valid graph: {error:?}")
    })?;
    log.record(format!("{lang}/{name}: server digest {}", server.digest));
    assert_eq!(
        server.canonical_json, canonical,
        "{lang}/{name}: one canonical form"
    );
    assert_eq!(server.digest, digest, "{lang}/{name}: one digest");
    // And the typed contract, directly: deserialize, re-serialize.
    let typed: WorkflowDefinition = serde_json::from_str(&canonical)?;
    assert_eq!(
        typed.canonical_json()?,
        canonical,
        "{lang}/{name}: typed round trip"
    );
    assert_eq!(typed.digest()?, digest, "{lang}/{name}: typed digest");
    // The SDK's raw definition is the same graph as its canonical bytes.
    assert_eq!(
        compile_definition(&entry["definition"], Some(bundle)).map(|c| c.digest).ok(),
        Some(digest.clone()),
        "{lang}/{name}: the builder's own document has the canonical identity"
    );

    // The layout is a separate document of the contract's own type.
    let layout: WorkflowLayout = serde_json::from_str(&layout_text)?;
    assert_eq!(
        layout.canonical_json()?,
        layout_text,
        "{lang}/{name}: layout round trip"
    );
    assert!(
        validate_layout(&raw, &serde_json::from_str(&layout_text)?).is_empty(),
        "{lang}/{name}: layout valid"
    );
    assert!(
        !canonical.contains("\"x\":"),
        "{lang}/{name}: no coordinates in the definition"
    );
    Ok((canonical, digest, layout_text))
}

/// An invalid graph: the server's validator gives exactly the SDK's
/// diagnostics, and they are the expected ones.
fn check_refused(
    lang: &str,
    name: &str,
    entry: &Value,
    ctx: &GraphValidationContext<'_>,
    expected: &BTreeSet<Triple>,
) {
    assert!(
        entry.get("compiled").is_none(),
        "{lang}/{name}: nothing was written for an invalid graph"
    );
    let sdk = triples_of(&entry["diagnostics"]);
    let server = triples(&validate_workflow_definition(&entry["definition"], ctx));
    assert_eq!(&sdk, expected, "{lang}/{name}: the SDK's diagnostics");
    assert_eq!(
        server, sdk,
        "{lang}/{name}: the server's validator agrees with the SDK"
    );
}

// ---------------------------------------------------------------------------
// The milestone verification
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn e2e_gw_builder_validation_and_roundtrip() -> anyhow::Result<()> {
    on_heap(builder_validation_and_roundtrip).await
}

async fn builder_validation_and_roundtrip() -> anyhow::Result<()> {
    let mut log = TestLog::new("builder-validation-and-roundtrip");
    let temp = tempfile::tempdir()?;
    let server = on_heap(|| start_server(temp.path())).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.sdk_issuer.mint_manager_token(&task_id)?;
    log.record(format!("task={task_id}"));

    // What the server advertises is what the programs must negotiate.
    let discovered: Value = Client::new()
        .get(format!("{}/api/v1/sdk", server.base_url))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?
        .json()
        .await?;
    let advertised = json!({
        "contract": discovered["contracts"]["workflowGraph"],
        "limits": {"nodes": discovered["limits"]["graphNodes"], "depth": discovered["limits"]["graphDepth"]},
    });
    assert_eq!(advertised["limits"], json!({"nodes": 512, "depth": 32}));

    // The programs and their asset.
    let programs = temp.path().join("programs");
    let assets = programs.join("assets");
    fs::create_dir_all(assets.join("scripts"))?;
    fs::write(assets.join("scripts/prepare.mjs"), PREPARE_SCRIPT)?;
    let bundle: BTreeMap<String, Vec<u8>> = BTreeMap::from([(
        "scripts/prepare.mjs".to_string(),
        PREPARE_SCRIPT.as_bytes().to_vec(),
    )]);
    let root = repo_root();
    // `tsx` resolves the two workspace packages to their SOURCES through
    // `paths`, so the program runs what is in the tree, not a stale `dist/`.
    fs::write(
        programs.join("tsconfig.json"),
        serde_json::to_string_pretty(&json!({
            "compilerOptions": {
                "module": "NodeNext", "moduleResolution": "NodeNext", "target": "ES2022", "strict": true,
                // `paths` holds absolute targets, which tsx's resolver
                // accepts only with a `baseUrl`.
                "baseUrl": ".",
                "paths": {
                    "@agent-harbor/sdk": [root.join("js-libs/sdk/src/index.ts")],
                    "@agent-harbor/workflow-sdk": [root.join("packages/workflow-sdk/src/index.ts")],
                }
            }
        }))?,
    )?;
    fs::write(programs.join("builder.ts"), TS_PROGRAM)?;
    fs::write(programs.join("builder.py"), PY_PROGRAM)?;

    let mut ts = Command::new(if cfg!(windows) { "yarn.cmd" } else { "yarn" });
    ts.arg("tsx")
        .arg("--tsconfig")
        .arg(programs.join("tsconfig.json"))
        .arg(programs.join("builder.ts"))
        .current_dir(&root);
    let ts_out = temp.path().join("out-ts");
    let ts_report = run_program(
        ts,
        &ts_out,
        &assets,
        &server.base_url,
        &token,
        "typescript",
        &mut log,
    )
    .await?;

    let mut py = Command::new(if cfg!(windows) { "python" } else { "python3" });
    py.arg(programs.join("builder.py"))
        .env("PYTHONPATH", root.join("python-libs/agent-harbor-sdk"));
    let py_out = temp.path().join("out-py");
    let py_report = run_program(
        py,
        &py_out,
        &assets,
        &server.base_url,
        &token,
        "python",
        &mut log,
    )
    .await?;

    let server_ctx = server_context(None);
    let mut narrowed_ctx = server_context(None);
    narrowed_ctx.contract.node_kinds.retain(|kind| kind != "forEach");
    let version_expected = expect(&[("unsupported_schema_version", "schemaVersion", None)]);
    let invalid_expected = expect(&[
        (
            "dependency_cycle",
            "body.steps[0].input.later.path",
            Some("early"),
        ),
        (
            "dependency_cycle",
            "body.steps[1].branches[0].steps[0].until.node",
            Some("a-waits"),
        ),
        (
            "dependency_cycle",
            "body.steps[1].branches[1].steps[0].until.node",
            Some("b-waits"),
        ),
        (
            "reference_out_of_scope",
            "body.steps[1].branches[1].steps[1].input.peer.path",
            Some("b-work"),
        ),
        ("unknown_coerced", "body.steps[3].test.path", Some("gate")),
        ("unknown_port", "body.steps[4].test.left.path", Some("typo")),
        ("constant_test", "body.steps[5].until", Some("loop")),
        ("type_mismatch", "body.steps[6].test", Some("typed")),
    ]);
    let closures_expected = expect(&[
        ("unserializable", "body.steps[0].test", Some("gate")),
        ("unserializable", "body.steps[1].input.cb", Some("s")),
    ]);
    let narrowed_expected = expect(&[(
        "unsupported_node_kind",
        "body.steps[3].kind",
        Some("per-item"),
    )]);

    let mut identities = Vec::new();
    for (lang, report, out) in [
        ("typescript", &ts_report, &ts_out),
        ("python", &py_report, &py_out),
    ] {
        // 1. Negotiation against the real server.
        assert_eq!(
            report["context"], advertised,
            "{lang}: negotiated the server's contract and limits"
        );

        // 2. Canonical round trips of valid graphs; layout kept apart.
        let promotion = check_compiled(
            lang,
            "promotion",
            &report["promotion"],
            out,
            &bundle,
            &mut log,
        )?;
        let moved = check_compiled(
            lang,
            "promotion-moved",
            &report["promotion-moved"],
            out,
            &bundle,
            &mut log,
        )?;
        assert_eq!(
            moved.1, promotion.1,
            "{lang}: moving nodes does not change the execution identity"
        );
        assert_eq!(moved.0, promotion.0, "{lang}: nor the canonical definition");
        assert_ne!(moved.2, promotion.2, "{lang}: only the layout differs");
        assert!(
            promotion.2.contains("\"collapsed\":[\"round\"]"),
            "{lang}: {}",
            promotion.2
        );
        let nested = check_compiled(lang, "nested", &report["nested"], out, &bundle, &mut log)?;
        assert!(
            nested.0.contains("\"kind\":\"forEach\""),
            "{lang}: nested scopes present"
        );
        // Numbers are written as the doubles they are, whichever language
        // held them (Python keeps `12.0` a float, JavaScript has one number).
        assert!(
            nested
                .0
                .contains("\"micro\":0.000001,\"ratio\":12,\"sample\":0.25,\"tiny\":1e-7"),
            "{lang}: canonical numbers: {}",
            nested.0
        );

        // The nested graph pinned its asset by the digest of its bytes; the
        // server checks that digest against the bundle byte for byte.
        let nested_raw: Value = serde_json::from_str(&nested.0)?;
        let changed = BTreeMap::from([(
            "scripts/prepare.mjs".to_string(),
            b"console.log('changed');\n".to_vec(),
        )]);
        assert_eq!(
            triples(&validate_definition(&nested_raw, Some(&changed))),
            expect(&[("asset_unavailable", "assets[0].digest", None)]),
            "{lang}: changed asset bytes are refused"
        );
        assert_eq!(
            triples(&validate_definition(&nested_raw, Some(&BTreeMap::new()))),
            expect(&[("asset_unavailable", "assets[0].path", None)]),
            "{lang}: a missing asset is refused"
        );

        // 3. Invalid graphs: scopes, cycles, typed ports, unknown observations.
        check_refused(
            lang,
            "invalid",
            &report["invalid"],
            &server_ctx,
            &invalid_expected,
        );
        // An unsupported schema version, and a contract without `forEach`.
        check_refused(
            lang,
            "version",
            &report["version"],
            &server_ctx,
            &version_expected,
        );
        check_refused(
            lang,
            "narrowed",
            &report["narrowed"],
            &narrowed_ctx,
            &narrowed_expected,
        );
        assert!(
            validate_definition(&report["narrowed"]["definition"], Some(&bundle)).is_empty(),
            "{lang}: the narrowed graph is valid where forEach is offered"
        );

        // 4. Closures never reach a document.
        let closure = &report["closures"];
        assert!(
            closure.get("definition").is_none(),
            "{lang}: no document was built around a closure"
        );
        assert_eq!(
            triples_of(&closure["buildError"]),
            closures_expected,
            "{lang}: closures named by node and field"
        );

        identities.push((lang, promotion, nested));
    }

    // 5. One graph, one identity, whichever SDK built it.
    let (_, ts_promotion, ts_nested) = &identities[0];
    let (_, py_promotion, py_nested) = &identities[1];
    assert_eq!(
        ts_promotion, py_promotion,
        "both SDKs build the promotion loop to the same bytes"
    );
    assert_eq!(
        ts_nested, py_nested,
        "both SDKs build the nested graph to the same bytes"
    );

    server.handle.abort();
    let _ = server.handle.await;
    log.pass();
    Ok(())
}
