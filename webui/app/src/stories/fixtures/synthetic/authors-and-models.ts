/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `AUTHORS_AND_MODELS`: a synthetic session for the activity feed's stories
 * with what the recordings lack (activity-feed-gui.md §1.1–1.2): the viewer and
 * two other operators, the agent on a Claude model, a model switch to an
 * OpenAI model, a sub-agent on Haiku with its own tool calls, a failed
 * command with error output, edits with diffs, an answered and an open
 * question, a hidden technical run, shell pipelines and a chain that
 * report their stages (`pipeline_stages`: a four-stage pipeline with the
 * bytes on each pipe, a failing middle stage, a chain with a skipped stage)
 * and a completion. Timestamps increase strictly, ending on a realistic
 * wall-clock time (the newest entry's time is always shown, FST-21).
 *
 * The events are in the recordings' shapes (target/webui-recordings/*:
 * events.wire.json, plus the normalized feed's `file_edit` and
 * `turn_complete`), so `presentActivity` reads them as it reads a real
 * session. Additions a recording does not show: `user_id` / `user_name` of
 * other operators (SessionUserInputEvent), `agent_question`
 * (SessionAgentQuestionEvent), `session_resumed.participant_id`, and the
 * sub-agent's `parent_tool_use_id` (Claude Code's field for a sub-agent's
 * messages).
 */

type Event = Record<string, unknown>;

const SESSION = 'fixture-authors-and-models';
const ROOT = '/workspace/harbor-api';
/** 2026-11-20 14:12:05 UTC: a working-day afternoon (the newest entry's time is shown, FST-21). */
const T0 = 1795183925000;
const at = (seconds: number) => T0 + Math.round(seconds * 1000);
const iso = (seconds: number) => new Date(at(seconds)).toISOString();

/** The viewer of this session (pass as `toFeedItems(…, { self })`). */
export const AUTHORS_AND_MODELS_SELF = { id: 'acct-viewer-01', name: 'Sam Rivera' };

const ALICE = { user_id: 'acct-alice-7f3a', user_name: 'Alice Moreau' };
const BOGDAN = { user_id: 'acct-bogdan-21c9', user_name: 'Bogdan Petrov' };
const SONNET = 'claude-sonnet-4-5-20250929';
const HAIKU = 'claude-haiku-4-5-20251001';
const CODEX = 'gpt-5.1-codex';
const SUB = 'fx-task-explore';

function userInput(seconds: number, content: string, who: Event = {}): Event {
  return { type: 'user_input', content, input_type: 'text', ...who, timestamp: at(seconds) };
}

function thought(seconds: number, text: string, extra: Event = {}): Event {
  return { type: 'thought', thought: text, ...extra, timestamp: at(seconds) };
}

function call(
  seconds: number,
  id: string,
  tool: string,
  args: Event,
  output: string,
  options: { status?: string; duration?: number; extra?: Event } = {},
): Event[] {
  return [
    {
      type: 'tool_use',
      tool_name: tool,
      tool_args: args,
      tool_execution_id: id,
      status: 'started',
      ...options.extra,
      timestamp: at(seconds),
    },
    {
      type: 'tool_result',
      tool_name: tool,
      tool_output: output,
      tool_execution_id: id,
      status: options.status ?? 'completed',
      exit_code: 4294967295,
      ...options.extra,
      timestamp: at(seconds + (options.duration ?? 0.2)),
    },
  ];
}

function llm(seconds: number, model: string, extra: Event = {}): Event[] {
  return [
    {
      type: 'llm_request',
      model,
      messageCount: 4,
      responseSummary: '',
      hasToolCalls: true,
      isSessionTied: true,
      ...extra,
      timestamp: at(seconds),
    },
    {
      type: 'llm_usage',
      role: 'primary',
      model,
      estimated: false,
      source: 'local-proxy',
      ...extra,
      timestamp: at(seconds + 0.02),
    },
  ];
}

function observation(seconds: number): Event {
  return {
    type: 'session_activity_observation',
    name: 'session.activity.checkpoint',
    payload: '{"safe":false,"blockers":["unobservable:turn"],"holds_since":null}',
    timestamp: at(seconds),
  };
}

function fileEdit(seconds: number, path: string, added: number, removed: number, diff: string) {
  return {
    type: 'file_edit',
    sessionId: SESSION,
    file_path: path,
    lines_added: added,
    lines_removed: removed,
    diff_preview: diff,
    ts: iso(seconds),
  };
}

function modelSelected(seconds: number, model: string, description: string): Event {
  return {
    type: 'orchestration',
    kind: 'model_selected',
    targetSessionId: SESSION,
    description,
    payload: { model },
    timestamp: at(seconds),
  };
}

const CLIENT_RS = [
  'use std::time::Duration;',
  '',
  'use crate::error::ApiError;',
  '',
  '/// The HTTP client of the Harbor API.',
  'pub struct Client {',
  '    base_url: String,',
  '    http: reqwest::Client,',
  '    timeout: Duration,',
  '}',
  '',
  'impl Client {',
  '    pub fn new(base_url: impl Into<String>) -> Self {',
  '        Self {',
  '            base_url: base_url.into(),',
  '            http: reqwest::Client::new(),',
  '            timeout: Duration::from_secs(30),',
  '        }',
  '    }',
  '',
  '    pub async fn send_request(&self, path: &str) -> Result<String, ApiError> {',
  '        let url = format!("{}/{}", self.base_url, path);',
  '        let response = self.http.get(url).timeout(self.timeout).send().await?;',
  '        Ok(response.text().await?)',
  '    }',
  '}',
]
  .map((line, i) => `${i + 1}\t${line}`)
  .join('\n');

const EDIT_DIFF = `diff --git a/src/client.rs b/src/client.rs
index 3b1f0c2..9d4e7a1 100644
--- a/src/client.rs
+++ b/src/client.rs
@@ -5,8 +5,15 @@ use crate::error::ApiError;
 /// The HTTP client of the Harbor API.
 pub struct Client {
     base_url: String,
     http: reqwest::Client,
     timeout: Duration,
+    budget: RetryBudget,
+}
+
+/// How many times a request is retried, per tenant.
+#[derive(Clone, Copy, Debug)]
+pub struct RetryBudget {
+    pub attempts: u32,
+    pub backoff: Duration,
 }
-
-impl Client {
+impl Client {
`;

const FIX_DIFF = `diff --git a/src/client.rs b/src/client.rs
index 9d4e7a1..c2a5b38 100644
--- a/src/client.rs
+++ b/src/client.rs
@@ -85,7 +85,7 @@ impl Client {
             base_url: base_url.into(),
             http: reqwest::Client::new(),
             timeout: Duration::from_secs(30),
-            budget: 3,
+            budget: RetryBudget { attempts: 3, backoff: Duration::from_millis(200) },
         }
     }
`;

const README_DIFF = `diff --git a/README.md b/README.md
index 51c2e0a..7b9d114 100644
--- a/README.md
+++ b/README.md
@@ -18,6 +18,13 @@ let client = Client::new("https://api.harbor.example");
 let body = client.send_request("v1/status").await?;
 \`\`\`

+## Retries
+
+Each request is retried up to \`RetryBudget::attempts\` times with
+\`RetryBudget::backoff\` between attempts. Tune the budget per tenant with
+\`Client::with_budget\`.
+
 ## License
`;

const CHANGELOG_DIFF = `diff --git a/CHANGELOG.md b/CHANGELOG.md
index 0d4c1aa..e83f2b0 100644
--- a/CHANGELOG.md
+++ b/CHANGELOG.md
@@ -1,5 +1,9 @@
 # Changelog

+## Unreleased
+
+- A per-tenant retry budget for the API client (\`RetryBudget\`).
+
 ## 0.3.0
`;

const SUB_PROMPT =
  'Find every call site of Client::send_request in the crate and report whether any of them retries on its own.';
const SUB_REPORT = `Found 4 call sites of send_request, none retries on its own:
- src/sync.rs:31 (sync_status)
- src/sync.rs:58 (sync_tenants)
- src/batch.rs:12 (run_batch)
- examples/status.rs:9 (main)`;

/**
 * The agent explains the change (the operator, 2026-11-23: "The agent
 * messages in the scenarios should feature more markdown features to
 * demonstrate our markdown rendering"): a heading, inline code and quoted
 * symbols, bold and italic, a Rust block, a table with aligned columns.
 */
const EXPLAIN = `### What changed in \`src/client.rs\`

The retry count was a bare integer; it is now a **\`RetryBudget\`** with an attempt cap _and_ an exponential backoff, so each tenant can tune both. \`Client::send_request\` asks the budget before every retry and gives up once \`RetryBudget::attempts\` is spent:

\`\`\`rust
#[derive(Clone, Debug)]
pub struct RetryBudget {
    pub attempts: u32,
    pub backoff: Duration,
}

impl RetryBudget {
    /// The delay before retry \`n\` (0-based): \`backoff * 2^n\`.
    pub fn delay(&self, n: u32) -> Duration {
        self.backoff * 2u32.pow(n)
    }
}
\`\`\`

With the default budget (3 attempts from 200 ms), a request that keeps failing with a 5xx waits:

| Retry | Delay  | Total waited |
| :---- | -----: | -----------: |
| 1     | 200 ms |       200 ms |
| 2     | 400 ms |       600 ms |
| 3     | 800 ms |        1.4 s |

A 4xx is never retried; \`client::tests::no_retry_on_404\` covers it.`;

/**
 * The turn's closing summary (markdown coverage, as EXPLAIN): a blockquote,
 * a numbered list with nested bullets, a diff, a TypeScript and a shell
 * block, a task list, a link.
 */
const SUMMARY = `### Done

> Keep the retry budget configurable — we tune it per tenant, so don't hard-code the attempts.

1. **Client**: \`RetryBudget\` replaces the integer.
   - \`Client::with_budget\` sets it per tenant; the default is 3 attempts from 200 ms.
   - \`src/sync.rs\` now passes the tenant's budget (the diff below).
2. **Docs**: the README's new _Retries_ section, and a changelog entry under "Unreleased".
3. **Checks**: the sub-agent found 4 call sites of \`send_request\`; none retries on its own, so nothing else changes.

\`\`\`diff
-        let client = Client::new(base);
+        let client = Client::new(base).with_budget(tenant.retry_budget());
\`\`\`

The TypeScript SDK takes the same setting, so its callers change nothing:

\`\`\`ts
const client = new HarborClient({ baseUrl, retry: { attempts: 3, backoffMs: 200 } });
\`\`\`

#### To verify

\`\`\`shell
cargo test -p harbor-api
cargo clippy -p harbor-api -- -D warnings
\`\`\`

- [x] \`cargo test\` passes (13 tests)
- [x] Clippy is clean
- [ ] Tag v0.4.0 (your call, below)

Why only 5xx: [RFC 9110 § 15.6](https://www.rfc-editor.org/rfc/rfc9110#section-15.6) leaves a server error open to a retry; a client error is not.`;

/** A wire pipeline stage (SessionToolExecutionEvent `pipeline_stages`, rest-client `PipelineStage`). */
interface Stage {
  command: string;
  exit_code: number | null;
  output_bytes: number;
  skipped: boolean;
  /**
   * Round 4 (FST-B-21/22): the captured streams, as `harbor/pipeline_step_updated`
   * reports them per step (stdout and stderr; binary stdout as base64) and
   * how long the stage ran.
   */
  stdout?: string;
  stdout_base64?: string;
  stderr?: string;
  duration_ms?: number;
}

const bytes = (text: string) => new TextEncoder().encode(text).length;

/**
 * A shell call whose result reports its stages (`pipeline_stages`) and its
 * real exit code: what production's RanCard draws per stage (FST-27).
 */
function pipelineCall(
  seconds: number,
  id: string,
  command: string,
  output: string,
  stages: Stage[],
  exitCode: number,
  duration: number,
): Event[] {
  const [use, result] = call(seconds, id, 'Bash', { command }, output, { duration });
  return [use!, { ...result!, exit_code: exitCode, pipeline_stages: stages }];
}

const TODO_RG = [
  'src/batch.rs:7:    // TODO: run jobs concurrently once the budget is shared',
  'src/client.rs:24:    // TODO: honour Retry-After on 503',
  'src/client.rs:41:    // TODO: jitter the backoff',
  'src/error.rs:12:    // TODO: map 429 to ApiError::RateLimited',
  'src/sync.rs:58:        // TODO: page through tenants',
  'src/sync.rs:71:    // TODO: drop the legacy v0 path',
].join('\n');
const TODO_SORTED = TODO_RG; // already in path order
const TODO_COUNTED = TODO_RG.split('\n')
  .map(line => `      1 ${line}`)
  .join('\n');
const TODO_HEAD = TODO_COUNTED.split('\n').slice(0, 5).join('\n');

/** The crate's sources after the retry change (what `cat src/*.rs` and `tar` read). */
const SOURCES: [string, string][] = [
  [
    'src/batch.rs',
    `use crate::client::Client;

pub struct Job {
    pub path: String,
}

pub async fn run_batch(client: &Client, jobs: &[Job]) {
    // TODO: run jobs concurrently once the budget is shared
    for job in jobs {
        let _ = client.send_request(&job.path).await;
    }
}
`,
  ],
  [
    'src/client.rs',
    `use std::time::Duration;

use tokio::time::sleep;

use crate::error::ApiError;

/// The HTTP client of the Harbor API.
pub struct Client {
    base_url: String,
    http: reqwest::Client,
    timeout: Duration,
    budget: RetryBudget,
}

/// How many times a request is retried, per tenant.
#[derive(Clone, Copy, Debug)]
pub struct RetryBudget {
    pub attempts: u32,
    pub backoff: Duration,
}

impl Client {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            http: reqwest::Client::new(),
            timeout: Duration::from_secs(30),
            budget: RetryBudget { attempts: 3, backoff: Duration::from_millis(200) },
        }
    }

    pub async fn send_request(&self, path: &str) -> Result<String, ApiError> {
        // TODO: honour Retry-After on 503
        let url = format!("{}/{}", self.base_url, path);
        let budget = self.budget;
        let mut retry = 0;
        loop {
            match self.send_once(&url).await {
                Ok(body) => return Ok(body),
                Err(err) if err.is_transient() => {
                    if retry >= budget.attempts {
                        return Err(err);
                    }
                    retry += 1;
                    // Each retry waits twice as long as the one before.
                    sleep(budget.backoff * 2u32.pow(retry)).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn send_once(&self, url: &str) -> Result<String, ApiError> {
        let response = self.http.get(url).timeout(self.timeout).send().await?;
        if response.status().is_server_error() {
            return Err(ApiError::Server(response.status().as_u16()));
        }
        Ok(response.text().await?)
    }
}
`,
  ],
  [
    'src/error.rs',
    `#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("server error {0}")]
    Server(u16),
    // TODO: map 429 to ApiError::RateLimited
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

impl ApiError {
    pub fn is_transient(&self) -> bool {
        matches!(self, ApiError::Server(_))
    }
}
`,
  ],
  [
    'src/lib.rs',
    `pub mod batch;
pub mod client;
pub mod error;
pub mod sync;

pub use client::{Client, RetryBudget};

/// What a retried request reports: the attempt it succeeded on.
pub struct Attempt {
    pub path: String,
    pub retry: u32,
}
`,
  ],
  [
    'src/sync.rs',
    `use crate::client::Client;

pub async fn sync_status(client: &Client) -> anyhow::Result<()> {
    let body = client.send_request("v1/sync").await?;
    tracing::debug!(%body, "synced");
    Ok(())
}

pub async fn sync_tenants(client: &Client, ids: &[u64]) -> anyhow::Result<()> {
    for id in ids {
        // TODO: page through tenants
        client.send_request(&format!("v1/tenants/{id}")).await?;
    }
    Ok(())
}
`,
  ],
];
const SOURCES_CAT = SOURCES.map(([, text]) => text).join('');
/** grep reads the sources from stdin (`-`) and a file that does not exist: exit 2, its matches still flow on. */
const GREP_ERROR = 'grep: NOTES.md: No such file or directory';
const GREP_HITS = SOURCES_CAT.split('\n')
  .map((line, i) => (line.includes('retry') ? `(standard input):${i + 1}:${line}` : ''))
  .filter(Boolean)
  .join('\n');
const GREP_SORTED = [...new Set(GREP_HITS.split('\n'))].sort().join('\n');
const WC_OUT = String(GREP_SORTED.split('\n').length);

/**
 * A ustar archive of `files` as `tar -cf - src/*.rs` writes it: per file a
 * 512-byte header (name, mode, uid/gid, size, mtime, checksum, type,
 * `ustar` magic, owner names, device numbers) and its text padded to 512;
 * two zero blocks; the whole padded to tar's 10240-byte record. Real binary
 * bytes for a pipe (FST-B-22): NULs, octal fields, then readable source.
 */
function tarOf(files: [string, string][], mtime: number): Uint8Array {
  const enc = new TextEncoder();
  const parts: Uint8Array[] = [];
  const oct = (n: number, width: number) => `${n.toString(8).padStart(width - 1, '0')}\0`;
  const header = (name: string, size: number, type: '0') => {
    const h = new Uint8Array(512);
    const put = (at: number, text: string) => h.set(enc.encode(text), at);
    put(0, name);
    put(100, oct(0o644, 8));
    put(108, oct(1000, 8));
    put(116, oct(1000, 8));
    put(124, oct(size, 12));
    put(136, oct(mtime, 12));
    put(148, '        ');
    put(156, type);
    put(257, 'ustar\x0000');
    put(265, 'agent');
    put(297, 'agent');
    put(329, oct(0, 8));
    put(337, oct(0, 8));
    const sum = h.reduce((a, b) => a + b, 0);
    put(148, `${sum.toString(8).padStart(6, '0')}\0 `);
    return h;
  };
  for (const [name, text] of files) {
    const data = enc.encode(text);
    parts.push(header(name, data.length, '0'));
    const padded = new Uint8Array(Math.ceil(data.length / 512) * 512);
    padded.set(data);
    parts.push(padded);
  }
  const used = parts.reduce((n, part) => n + part.length, 0) + 1024;
  const out = new Uint8Array(Math.ceil(used / 10240) * 10240);
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}

const base64Of = (data: Uint8Array) => btoa(String.fromCharCode(...data));

/** `tar -cf - src/*.rs`: the archive on the pipe into `wc -c`. */
const SOURCES_TAR = tarOf(SOURCES, Math.floor(T0 / 1000) - 600);

/**
 * `gzip -c CHANGELOG.md` (before the docs pass), real gzip bytes (name and
 * mtime in the header; 161 bytes of text barely compress), and `base64`'s
 * 76-column lines of them.
 */
const CHANGELOG_GZ_BASE64 =
  'H4sICBxVAGsC/0NIQU5HRUxPRy5tZAA1jUEKgzAURPc5xYAbXTSEegIpvUEPYNSJBlJjfxLB29eC3Q3MvHkVHotdZ4Y4K1VVMLrVRqkbXsfGCRSJklD33eafv9w3cFHAnXJA+ClMWZ/zDmNcnZ+L2CHw3yD7N2PJqFuDhOHARGdLyI2+bPfLthDOy0lsZQh+PA8CbaJWX/JPSuqhAAAA';
const CHANGELOG_GZ_LINES = `${CHANGELOG_GZ_BASE64.match(/.{1,76}/g)!.join('\n')}\n`;

/** The release build, still running at the end of the session (FST-B-23). */
const RELEASE_BUILD_SO_FAR = [
  '   Compiling proc-macro2 v1.0.92',
  '   Compiling unicode-ident v1.0.14',
  '   Compiling libc v0.2.169',
  '   Compiling serde v1.0.217',
  '   Compiling tokio v1.43.0',
  '   Compiling reqwest v0.12.12',
  '   Compiling thiserror v2.0.11',
].join('\n');

const FEATURE_ERROR =
  'error: Package `harbor-api v0.3.0` does not have the feature `metrics`\n\nhelp: available features: default, rustls, native-tls';

const SYNC_RS = [
  'use std::time::Duration;',
  '',
  'use crate::client::{Client, RetryBudget};',
  '',
  'pub async fn sync_status(client: &Client) -> anyhow::Result<()> {',
  '    let body = client.send_request("v1/sync").await?;',
  '    tracing::debug!(%body, "synced");',
  '    Ok(())',
  '}',
  '',
  'pub fn tenant_client(base: &str, attempts: u32) -> Client {',
  '    Client::new(base)',
  '}',
]
  .map((line, i) => `${i + 1}\t${line}`)
  .join('\n');

const SYNC_DIFF = `diff --git a/src/sync.rs b/src/sync.rs
index 4c2d9e1..a81f3b0 100644
--- a/src/sync.rs
+++ b/src/sync.rs
@@ -11,3 +11,6 @@ pub async fn sync_status(client: &Client) -> anyhow::Result<()> {
 pub fn tenant_client(base: &str, attempts: u32) -> Client {
-    Client::new(base)
+    Client::new(base).with_budget(RetryBudget {
+        attempts,
+        backoff: Duration::from_millis(200),
+    })
 }
`;

const WITH_BUDGET_DIFF = `diff --git a/src/client.rs b/src/client.rs
index c2a5b38..e4f81d2 100644
--- a/src/client.rs
+++ b/src/client.rs
@@ -27,6 +27,12 @@ impl Client {
         }
     }

+    /// The client with a tenant's retry budget.
+    pub fn with_budget(mut self, budget: RetryBudget) -> Self {
+        self.budget = budget;
+        self
+    }
+
     pub async fn send_request(&self, path: &str) -> Result<String, ApiError> {
`;

const CLIPPY_ERROR = `Exit code 101
    Checking harbor-api v0.3.0 (/workspace/harbor-api)
error[E0599]: no method named \`with_budget\` found for struct \`Client\` in the current scope
  --> src/sync.rs:12:23
   |
12 |     Client::new(base).with_budget(RetryBudget {
   |                       ^^^^^^^^^^^ method not found in \`Client\`
   |
  ::: src/client.rs:6:1
   |
6  | pub struct Client {
   | ----------------- method \`with_budget\` not found for this struct
error: could not compile \`harbor-api\` (lib) due to 1 previous error`;

const TEST_TAIL =
  'test client::tests::no_retry_on_404 ... ok\n\ntest result: ok. 13 passed; 0 failed; 0 ignored';

/**
 * FST-B-18: one run of work of several kinds between two prose entries — a
 * read, a search, two edits, a failing command (clippy) and a pipeline
 * (`cargo test | tail`) — what the Compact style coalesces into one row.
 */
const CROSS_TYPE_RUN: Event[] = [
  thought(
    28.5,
    "sync.rs builds tenant clients of its own; I'll give them the tenant's budget too.\n",
  ),
  ...call(28.6, 'fx-x-read-sync', 'Read', { file_path: `${ROOT}/src/sync.rs` }, SYNC_RS),
  ...call(
    28.75,
    'fx-x-grep-new',
    'Grep',
    { pattern: 'Client::new', path: 'src/', output_mode: 'content' },
    'src/sync.rs:12:    Client::new(base)\nsrc/client.rs:13:    pub fn new(base_url: impl Into<String>) -> Self {',
  ),
  ...call(
    28.9,
    'fx-x-edit-sync',
    'Edit',
    {
      replace_all: false,
      file_path: `${ROOT}/src/sync.rs`,
      old_string: '    Client::new(base)',
      new_string:
        '    Client::new(base).with_budget(RetryBudget {\n        attempts,\n        backoff: Duration::from_millis(200),\n    })',
    },
    `The file ${ROOT}/src/sync.rs has been updated successfully.`,
  ),
  fileEdit(28.95, 'src/sync.rs', 4, 1, SYNC_DIFF),
  ...call(
    29.0,
    'fx-x-clippy',
    'Bash',
    { command: 'cargo clippy -p harbor-api -- -D warnings', description: 'Lint the crate' },
    CLIPPY_ERROR,
    { status: 'failed', duration: 0.42 },
  ),
  ...call(
    29.5,
    'fx-x-edit-with-budget',
    'Edit',
    {
      replace_all: false,
      file_path: `${ROOT}/src/client.rs`,
      old_string: '    pub async fn send_request',
      new_string:
        "    /// The client with a tenant's retry budget.\n    pub fn with_budget(mut self, budget: RetryBudget) -> Self {\n        self.budget = budget;\n        self\n    }\n\n    pub async fn send_request",
    },
    `The file ${ROOT}/src/client.rs has been updated successfully.`,
  ),
  fileEdit(29.55, 'src/client.rs', 6, 0, WITH_BUDGET_DIFF),
  ...pipelineCall(
    29.6,
    'fx-x-test-tail',
    'cargo test -p harbor-api 2>&1 | tail -3',
    `${TEST_TAIL}\n`,
    [
      {
        command: 'cargo test -p harbor-api 2>&1',
        exit_code: 0,
        output_bytes: 1184,
        skipped: false,
      },
      { command: 'tail -3', exit_code: 0, output_bytes: bytes(`${TEST_TAIL}\n`), skipped: false },
    ],
    0,
    0.2,
  ),
  thought(
    29.9,
    'Clippy caught that `Client` had no `with_budget` yet; with the builder added, the 13 tests pass.\n',
  ),
];

/** The session's events, in time order (wire events with the feed's file edits). */
export const AUTHORS_AND_MODELS_EVENTS: Event[] = [
  {
    type: 'orchestration',
    kind: 'session_metadata',
    targetSessionId: SESSION,
    description: 'Agent Harbor foreground session metadata',
    payload: {
      agent: { agent: { software: 'Claude', version: 'latest' }, model: 'default', count: 1 },
    },
    timestamp: at(0),
  },
  observation(0.1),
  modelSelected(0.5, SONNET, 'Agent reported its model in its session transcript'),
  userInput(
    1,
    'Add retry handling to the API client: a request that fails with a 5xx should be retried with a backoff. Run the tests when done.',
    { user_id: AUTHORS_AND_MODELS_SELF.id, user_name: AUTHORS_AND_MODELS_SELF.name },
  ),
  ...llm(1.2, SONNET),
  thought(
    2,
    'The user wants retries in the client. I should read src/client.rs, find where requests are sent, add a retry loop with backoff, and run cargo test.\n',
    { reasoning: 'session-file:thinking' },
  ),
  thought(2.05, "I'll read the client first to see how requests are sent.\n"),
  ...call(2.1, 'fx-read-client', 'Read', { file_path: `${ROOT}/src/client.rs` }, CLIENT_RS),
  ...call(
    2.6,
    'fx-grep-send',
    'Grep',
    { pattern: 'send_request', path: 'src/', output_mode: 'content' },
    'src/client.rs:21:    pub async fn send_request(&self, path: &str) -> Result<String, ApiError> {\nsrc/sync.rs:31:        let body = client.send_request("v1/sync").await?;\nsrc/batch.rs:12:    client.send_request(&job.path).await',
  ),
  ...call(
    3,
    'fx-bash-ls',
    'Bash',
    { command: 'ls src', description: 'List the sources' },
    'batch.rs\nclient.rs\nerror.rs\nlib.rs\nsync.rs',
  ),
  userInput(
    4,
    "Keep the retry budget configurable — we tune it per tenant, so don't hard-code the attempts.",
    ALICE,
  ),
  thought(
    5,
    "Good point. I'll add a `RetryBudget` type (attempts and backoff) held by the client, so each tenant's client can carry its own.\n",
  ),
  ...call(
    5.4,
    'fx-edit-budget',
    'Edit',
    {
      replace_all: false,
      file_path: `${ROOT}/src/client.rs`,
      old_string: '    timeout: Duration,\n}',
      new_string:
        '    timeout: Duration,\n    budget: RetryBudget,\n}\n\n/// How many times a request is retried, per tenant.\n#[derive(Clone, Copy, Debug)]\npub struct RetryBudget {\n    pub attempts: u32,\n    pub backoff: Duration,\n}',
    },
    `The file ${ROOT}/src/client.rs has been updated successfully. (file state is current in your context — no need to Read it back)`,
  ),
  fileEdit(5.5, 'src/client.rs', 9, 2, EDIT_DIFF),
  ...call(
    6.5,
    'fx-bash-test-1',
    'Bash',
    { command: 'cargo test -p harbor-api', description: 'Run the crate tests', timeout: 120000 },
    'Exit code 101\n   Compiling harbor-api v0.3.0 (/workspace/harbor-api)\nerror[E0308]: mismatched types\n  --> src/client.rs:88:21\n   |\n88 |             budget: 3,\n   |                     ^ expected `RetryBudget`, found integer\n\nFor more information about this error, try `rustc --explain E0308`.\nerror: could not compile `harbor-api` (lib) due to 1 previous error',
    { status: 'failed', duration: 2.4 },
  ),
  thought(10, 'The constructor still sets the old integer. Fixing it to build a `RetryBudget`.\n'),
  ...call(
    10.4,
    'fx-edit-fix',
    'Edit',
    {
      replace_all: false,
      file_path: `${ROOT}/src/client.rs`,
      old_string: '            budget: 3,',
      new_string:
        '            budget: RetryBudget { attempts: 3, backoff: Duration::from_millis(200) },',
    },
    `The file ${ROOT}/src/client.rs has been updated successfully. (file state is current in your context — no need to Read it back)`,
  ),
  fileEdit(10.5, 'src/client.rs', 1, 1, FIX_DIFF),
  ...call(
    11,
    'fx-bash-test-2',
    'Bash',
    { command: 'cargo test -p harbor-api', description: 'Run the crate tests', timeout: 120000 },
    '   Compiling harbor-api v0.3.0 (/workspace/harbor-api)\n    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.84s\n     Running unittests src/lib.rs\n\nrunning 12 tests\ntest client::tests::retries_on_503 ... ok\ntest client::tests::gives_up_after_budget ... ok\ntest client::tests::no_retry_on_404 ... ok\n\ntest result: ok. 12 passed; 0 failed; 0 ignored',
    { duration: 2.1 },
  ),
  thought(12.4, `${EXPLAIN}\n`),
  // A run of technical events (hidden, `· N hidden ·` from Detailed).
  ...llm(13.5, SONNET),
  observation(13.6),
  observation(13.7),
  { type: 'session_resumed', deliverer: 'system', timestamp: at(13.8) },
  thought(15, "Tests pass. I'll have a sub-agent check every call site for retries of its own.\n"),
  ...call(
    15.1,
    SUB,
    'Task',
    {
      description: 'Find call sites of send_request',
      prompt: SUB_PROMPT,
      subagent_type: 'Explore',
      model: HAIKU,
    },
    "Async agent launched successfully. (This tool result is internal metadata — never quote or paste any part of it, including the agentId below, into a user-facing reply.)\nagentId: a7c1e9f04b2d5e61 (internal ID - do not mention to user. Use SendMessage with to: 'a7c1e9f04b2d5e61', summary: '<5-10 word recap>' to continue this agent.)\nThe agent is working in the background. You will be notified automatically when it completes.",
    { duration: 0.05 },
  ),
  // The sub-agent's own events (Haiku), marked with its spawn call.
  userInput(15.3, SUB_PROMPT, { user_name: 'native-session', parent_tool_use_id: SUB }),
  ...llm(15.4, HAIKU, { parent_tool_use_id: SUB }),
  thought(15.6, 'Searching the crate for send_request calls.\n', {
    parent_tool_use_id: SUB,
    model: HAIKU,
  }),
  ...call(
    15.7,
    'fx-sub-grep',
    'Grep',
    { pattern: 'send_request\\(', path: '.', output_mode: 'content' },
    'src/sync.rs:31:        let body = client.send_request("v1/sync").await?;\nsrc/sync.rs:58:        client.send_request(&format!("v1/tenants/{id}")).await?;\nsrc/batch.rs:12:    client.send_request(&job.path).await\nexamples/status.rs:9:    let body = client.send_request("v1/status").await?;',
    { extra: { parent_tool_use_id: SUB } },
  ),
  ...call(
    16.2,
    'fx-sub-read-sync',
    'Read',
    { file_path: `${ROOT}/src/sync.rs` },
    '1\tuse crate::client::Client;\n2\t\n3\tpub async fn sync_status(client: &Client) -> anyhow::Result<()> {\n4\t    // …\n5\t}',
    { extra: { parent_tool_use_id: SUB } },
  ),
  ...call(
    16.6,
    'fx-sub-read-batch',
    'Read',
    { file_path: `${ROOT}/src/batch.rs` },
    '1\tuse crate::client::Client;\n2\t\n3\tpub async fn run_batch(client: &Client, jobs: &[Job]) {\n4\t    // …\n5\t}',
    { extra: { parent_tool_use_id: SUB } },
  ),
  thought(19, `${SUB_REPORT}\n`, { parent_tool_use_id: SUB, model: HAIKU }),
  userInput(
    19.4,
    `<task-notification>\n<task-id>a7c1e9f04b2d5e61</task-id>\n<tool-use-id>${SUB}</tool-use-id>\n<status>completed</status>\n<summary>Agent "Find call sites of send_request" finished</summary>\n<result>${SUB_REPORT}\n</result>\n<usage><subagent_tokens>1840</subagent_tokens><tool_uses>3</tool_uses><duration_ms>4200</duration_ms></usage>\n</task-notification>`,
    { user_name: 'native-session' },
  ),
  thought(
    20,
    'All four call sites go through `send_request` and none retries on its own, so the budget covers them.\n',
  ),
  // Pipelines and a chain, with the stages the agent reports (FST-27).
  thought(21, "While I'm here, I'll list the open TODOs in the sources.\n"),
  ...pipelineCall(
    21.4,
    'fx-bash-todo',
    'rg -n "TODO" src | sort | uniq -c | head -5',
    `${TODO_HEAD}\n`,
    [
      {
        command: 'rg -n "TODO" src',
        exit_code: 0,
        output_bytes: bytes(`${TODO_RG}\n`),
        skipped: false,
        stdout: `${TODO_RG}\n`,
        duration_ms: 31,
      },
      {
        command: 'sort',
        exit_code: 0,
        output_bytes: bytes(`${TODO_SORTED}\n`),
        skipped: false,
        stdout: `${TODO_SORTED}\n`,
        duration_ms: 33,
      },
      {
        command: 'uniq -c',
        exit_code: 0,
        output_bytes: bytes(`${TODO_COUNTED}\n`),
        skipped: false,
        stdout: `${TODO_COUNTED}\n`,
        duration_ms: 34,
      },
      {
        command: 'head -5',
        exit_code: 0,
        output_bytes: bytes(`${TODO_HEAD}\n`),
        skipped: false,
        stdout: `${TODO_HEAD}\n`,
        duration_ms: 35,
      },
    ],
    0,
    0.18,
  ),
  thought(23, 'Counting the places that look up a retry by hand.\n'),
  ...pipelineCall(
    23.3,
    'fx-bash-grep-fail',
    "cat src/*.rs | grep -n 'retry' - NOTES.md | sort -u | wc -l",
    `${GREP_ERROR}\n${WC_OUT}\n`,
    [
      {
        command: 'cat src/*.rs',
        exit_code: 0,
        output_bytes: bytes(SOURCES_CAT),
        skipped: false,
        stdout: SOURCES_CAT,
        duration_ms: 4,
      },
      {
        command: "grep -n 'retry' - NOTES.md",
        exit_code: 2,
        output_bytes: bytes(`${GREP_HITS}\n`),
        skipped: false,
        stdout: `${GREP_HITS}\n`,
        stderr: `${GREP_ERROR}\n`,
        duration_ms: 6,
      },
      {
        command: 'sort -u',
        exit_code: 0,
        output_bytes: bytes(`${GREP_SORTED}\n`),
        skipped: false,
        stdout: `${GREP_SORTED}\n`,
        duration_ms: 7,
      },
      {
        command: 'wc -l',
        exit_code: 0,
        output_bytes: bytes(`${WC_OUT}\n`),
        skipped: false,
        stdout: `${WC_OUT}\n`,
        duration_ms: 7,
      },
    ],
    0,
    0.06,
  ),
  thought(
    25,
    'Six lines mention a retry; there is no NOTES.md. Checking whether the metrics feature builds.\n',
  ),
  ...pipelineCall(
    25.4,
    'fx-bash-chain',
    'cargo build --features metrics && cargo test --features metrics || echo failed',
    `${FEATURE_ERROR}\nfailed\n`,
    [
      {
        command: 'cargo build --features metrics',
        exit_code: 101,
        output_bytes: bytes(`${FEATURE_ERROR}\n`),
        skipped: false,
        stdout: '',
        stderr: `${FEATURE_ERROR}\n`,
        duration_ms: 1290,
      },
      { command: 'cargo test --features metrics', exit_code: null, output_bytes: 0, skipped: true },
      {
        command: 'echo failed',
        exit_code: 0,
        output_bytes: bytes('failed\n'),
        skipped: false,
        stdout: 'failed\n',
        duration_ms: 1,
      },
    ],
    0,
    1.3,
  ),
  thought(27, 'There is no metrics feature yet; nothing to build there.\n'),
  // Binary pipes (FST-B-22/23): a tar archive and gzip bytes flow through them.
  thought(
    27.4,
    'Checking the size of the source archive and the encoded changelog for the release.\n',
  ),
  ...pipelineCall(
    27.6,
    'fx-bash-tar',
    'tar -cf - src/*.rs | wc -c',
    `${SOURCES_TAR.length}\n`,
    [
      {
        command: 'tar -cf - src/*.rs',
        exit_code: 0,
        output_bytes: SOURCES_TAR.length,
        skipped: false,
        stdout_base64: base64Of(SOURCES_TAR),
        duration_ms: 9,
      },
      {
        command: 'wc -c',
        exit_code: 0,
        output_bytes: bytes(`${SOURCES_TAR.length}\n`),
        skipped: false,
        stdout: `${SOURCES_TAR.length}\n`,
        duration_ms: 10,
      },
    ],
    0,
    0.02,
  ),
  ...pipelineCall(
    28.2,
    'fx-bash-gzip',
    'gzip -c CHANGELOG.md | base64',
    CHANGELOG_GZ_LINES,
    [
      {
        command: 'gzip -c CHANGELOG.md',
        exit_code: 0,
        output_bytes: atob(CHANGELOG_GZ_BASE64).length,
        skipped: false,
        stdout_base64: CHANGELOG_GZ_BASE64,
        duration_ms: 3,
      },
      {
        command: 'base64',
        exit_code: 0,
        output_bytes: bytes(CHANGELOG_GZ_LINES),
        skipped: false,
        stdout: CHANGELOG_GZ_LINES,
        duration_ms: 4,
      },
    ],
    0,
    0.01,
  ),
  // A cross-type run (FST-B-18): read, search, edits, a failing command and a pipeline.
  ...CROSS_TYPE_RUN,
  // The operator switches the model (the model mark changes with it, FST-9).
  modelSelected(30, CODEX, 'Operator switched the model'),
  userInput(
    30.5,
    'I switched you to GPT-5.1 Codex for the docs pass. Please document the retry budget in the README.',
    BOGDAN,
  ),
  ...llm(30.7, CODEX),
  thought(31.5, "I'll look at the README's structure first.\n"),
  ...call(
    31.6,
    'fx-codex-readme',
    'exec_command',
    { cmd: "sed -n '1,40p' README.md" },
    'Chunk ID: 4be1a0\nWall time: 0.0000 seconds\nProcess exited with code 0\nOriginal token count: 61\nOutput:\n# harbor-api\n\nThe Harbor API client.\n\n## Usage\n\n```rust\nlet client = Client::new("https://api.harbor.example");\nlet body = client.send_request("v1/status").await?;\n```\n\n## License\n\nAGPL-3.0-only\n',
  ),
  ...call(
    33,
    'fx-codex-patch-readme',
    'apply_patch',
    {
      input:
        '*** Begin Patch\n*** Update File: README.md\n@@\n+## Retries\n+\n+Each request is retried up to `RetryBudget::attempts` times.\n*** End Patch',
    },
    'Success. Updated the following files:\nM README.md',
  ),
  fileEdit(33.1, 'README.md', 6, 0, README_DIFF),
  {
    type: 'agent_question',
    request: 'fx-q-changelog',
    kind: 'single_choice',
    prompt: 'Where should the changelog entry go?',
    options: [
      {
        id: 'changelog',
        label: 'CHANGELOG.md',
        description: 'Under "Unreleased"',
        recommended: true,
      },
      { id: 'readme', label: 'README "Changes" section' },
    ],
    timestamp: at(36),
  },
  { type: 'session_awaiting_input', request: 'fx-q-changelog', timestamp: at(36.01) },
  {
    type: 'session_resumed',
    deliverer: 'human',
    participant_id: ALICE.user_id,
    timestamp: at(48),
  },
  userInput(48.05, 'CHANGELOG.md, under Unreleased.', ALICE),
  thought(49, 'Adding the entry under "Unreleased".\n'),
  ...call(
    49.5,
    'fx-codex-patch-changelog',
    'apply_patch',
    {
      input:
        '*** Begin Patch\n*** Update File: CHANGELOG.md\n@@\n+## Unreleased\n+\n+- A per-tenant retry budget for the API client (`RetryBudget`).\n*** End Patch',
    },
    'Success. Updated the following files:\nM CHANGELOG.md',
  ),
  fileEdit(49.6, 'CHANGELOG.md', 4, 0, CHANGELOG_DIFF),
  thought(52, `${SUMMARY}\n`),
  {
    type: 'turn_complete',
    sessionId: SESSION,
    stop_reason: 'end_turn',
    input_tokens: 48210,
    output_tokens: 3920,
    ts: iso(52.2),
  },
  // An open question: nothing answers it.
  {
    type: 'agent_question',
    request: 'fx-q-release',
    kind: 'single_choice',
    prompt: 'Tag v0.4.0 now, or wait for the next batch of changes?',
    options: [
      { id: 'tag', label: 'Tag v0.4.0 now' },
      { id: 'wait', label: 'Wait for the next batch', recommended: true },
    ],
    timestamp: at(53),
  },
  { type: 'session_awaiting_input', request: 'fx-q-release', timestamp: at(53.01) },
  // A pipeline still running when the session ends (FST-B-23): the call has
  // no result yet; its stages come from `harbor/pipeline_step_updated`.
  thought(54, "While you decide, I'm running the release build.\n"),
  {
    type: 'tool_use',
    tool_name: 'Bash',
    tool_args: { command: 'cargo fmt --check && cargo build --release 2>&1 | tail -n 3' },
    tool_execution_id: 'fx-bash-release',
    status: 'started',
    pipeline_stages: [
      {
        command: 'cargo fmt --check',
        exit_code: 0,
        output_bytes: 0,
        skipped: false,
        stdout: '',
        duration_ms: 410,
      },
      {
        command: 'cargo build --release 2>&1',
        exit_code: null,
        output_bytes: bytes(`${RELEASE_BUILD_SO_FAR}\n`),
        skipped: false,
        stdout: `${RELEASE_BUILD_SO_FAR}\n`,
      },
      { command: 'tail -n 3', exit_code: null, output_bytes: 0, skipped: false },
    ] satisfies Stage[],
    timestamp: at(54.3),
  },
];

/** The synthetic session as the stories load a recording. */
export const AUTHORS_AND_MODELS = {
  sessionId: SESSION,
  /** The model the session starts on (the task page's agent name). */
  model: SONNET,
  events: AUTHORS_AND_MODELS_EVENTS,
  self: AUTHORS_AND_MODELS_SELF,
};
