/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Core type definitions for the Agent Harbor REST API.
 *
 * These types represent the data structures used in API requests and responses,
 * providing a type-safe interface for interacting with Agent Harbor.
 *
 * @see https://agent-harbor.com/docs/api
 */

// =============================================================================
// Task Executor Types
// =============================================================================
// These types support the --task-executor integration for selecting between
// native (direct agent execution) and agent-harbor (orchestrated) execution.
// See: specs/Task-Executor-Integration.status.org M1

/**
 * Task executor engine selection.
 *
 * Controls how agent tasks are executed:
 * - `native`: Direct agent execution (default for REST API clients)
 * - `agent-harbor`: Orchestrated execution via Start-Up Agent and loop driver (default for GUI)
 */
export type TaskExecutorEngine = 'native' | 'agent-harbor';

/**
 * Node.js interpreter selection.
 *
 * When using the `agent-harbor` task executor, a Node.js runtime is required
 * to execute the TypeScript loop driver.
 *
 * - `auto`: Automatically detect the best available interpreter (Electron > node)
 * - `electron`: Use the Electron binary bundled with the GUI application
 * - Custom path: Use a specific Node.js executable at the given path (any other string value)
 */
export type NodejsInterpreter = 'auto' | 'electron' | string;

/**
 * Task executor configuration for API requests.
 *
 * Combines the executor engine selection with Node.js interpreter settings.
 * The `nodejsInterpreter` setting is only relevant when `engine` is set to
 * `agent-harbor`.
 *
 * Default Values:
 * - For REST API requests: `engine` defaults to `native`
 * - For GUI requests: `engine` defaults to `agent-harbor`
 *
 * @example
 * ```typescript
 * // Native execution (direct agent)
 * const native: TaskExecutorRequest = { engine: 'native' };
 *
 * // Agent Harbor orchestrated execution with Electron
 * const guiDefault: TaskExecutorRequest = {
 *   engine: 'agent-harbor',
 *   nodejsInterpreter: 'electron'
 * };
 *
 * // Agent Harbor with custom Node.js path
 * const customNode: TaskExecutorRequest = {
 *   engine: 'agent-harbor',
 *   nodejsInterpreter: '/usr/local/bin/node'
 * };
 * ```
 */
export interface TaskExecutorRequest {
  /** The execution engine: "native" or "agent-harbor" */
  engine?: TaskExecutorEngine;
  /** Node.js interpreter for agent-harbor executor: "auto", "electron", or a path */
  nodejsInterpreter?: NodejsInterpreter;
}

// =============================================================================
// Configuration Types
// =============================================================================

/**
 * Repository configuration for task creation.
 *
 * Specifies where the code repository is located and how to access it.
 */
export interface Repository {
  /** How the repository should be provided */
  mode: 'git' | 'upload' | 'none';
  /** Git repository URL (required for 'git' mode) */
  url?: string;
  /** Branch name to check out */
  branch?: string;
  /** Specific commit SHA to check out */
  commit?: string;
}

/**
 * Runtime configuration for task execution.
 *
 * Specifies the execution environment for the agent.
 */
export interface Runtime {
  /** Type of runtime environment */
  type: 'devcontainer' | 'local' | 'disabled';
  /** Path to devcontainer.json (for 'devcontainer' type) */
  devcontainerPath?: string;
  /** Resource constraints for the runtime */
  resources?: {
    /** Number of CPUs to allocate */
    cpu?: number;
    /** Memory limit in MiB */
    memoryMiB?: number;
  };
}

/**
 * Workspace-level execution preferences for task creation.
 */
export interface WorkspaceConfig {
  /**
   * The enrolled workspace the task runs for: its `ws_<ULID>` catalog
   * identity, which must name a workspace of the caller's team. Its sessions
   * resolve that workspace's DB workspace configuration layer.
   */
  id?: string;
  /** Snapshot backends in preference order. */
  snapshotPreference?: string[];
}

/**
 * Agent configuration for task execution.
 *
 * Specifies which AI agent to use and how to configure it.
 */
export interface Agent {
  /** Agent type identifier (e.g., 'claude-code', 'opencode') */
  type: string;
  /** Agent version (e.g., 'latest', 'v1.2.3') */
  version: string;
  /** Number of instances to launch for this agent. Defaults to 1 server-side. */
  count?: number;
  /** Agent-specific settings */
  settings?: Record<string, unknown>;
  /**
   * The tier NAME this entry answers to (M19).
   *
   * `agents[]` IS the tier mapping: the user says here that `heavy` means this
   * agent and this model, and a Manager afterwards names only the tier. A task
   * that declares no tiers resolves every tier to its single agent, so nothing
   * written before M19 changes behaviour; a task that declares some refuses a
   * tier it does not declare rather than falling back to its most capable
   * agent.
   */
  tier?: string;
  /** Optional display name for UI surfaces and persisted session metadata. */
  display_name?: string;
  /** Optional explicit ACP stdio launch command. When set, the server uses
   * this exact command instead of auto-discovering ACP agents. */
  acpStdioLaunchCommand?: {
    binary: string;
    args: string[];
  };
}

/**
 * Delivery configuration for task output.
 *
 * Specifies how the agent's work should be delivered.
 */
export interface Delivery {
  /** How to deliver the results */
  mode: 'pr' | 'branch' | 'patch';
  /** Target branch for PR or branch delivery */
  targetBranch?: string;
}

/**
 * Output configuration for API responses.
 *
 * Controls the format and style of API responses.
 */
export interface OutputConfig {
  /** Output format */
  format: 'text' | 'basic-text' | 'json' | 'stream-json';
  /** Output flavor (native agent output vs. Agent Harbor format) */
  flavor: 'native' | 'ah';
  /** Whether to disable interactive features */
  nonInteractive?: boolean;
}

export type OperatingSystem = 'linux' | 'macos' | 'windows';

export interface OsRequirement {
  min: number;
  max?: number;
}

export interface FleetShape {
  linux?: OsRequirement;
  macos?: OsRequirement;
  windows?: OsRequirement;
}

export interface LeaderPreference {
  os?: OperatingSystem;
  host?: string;
}

export interface FleetConfig {
  mode?: 'single' | 'multiOs';
  shape?: FleetShape;
  requiredHosts?: string[];
  optionalHosts?: string[];
  leader?: LeaderPreference;
  /**
   * Capabilities every executor in this task's fleet must advertise (M19).
   *
   * `shape` says "give me a macOS host" and `requiredHosts` says "give me host
   * X"; until this field existed, not even the USER could say "this task needs
   * a CUDA executor". It is the OUTER bound: a sub-session or graph node may
   * add its own `requires`, and the conjunction can only narrow the reachable
   * set, never extend it.
   *
   * Entries take the short form (`{ feature: 'os.windows' }`) or the explicit
   * `RequiredFeature` shape.
   */
  requires?: Array<Record<string, unknown>>;
}

// =============================================================================
// Task Types
// =============================================================================

/**
 * Request body for creating a new task.
 *
 * A task represents a unit of work to be performed by an AI agent.
 */
/** What a spend ceiling is counted in. */
export type BudgetUnit = 'tokens' | 'usd';

/**
 * A task's spend ceiling, declared at task creation.
 *
 * `unit` defaults to `tokens`. `usd` is part of the wire contract but a
 * deployment without a per-model price table refuses it rather than
 * mis-enforcing it.
 */
export interface TaskBudget {
  /** The ceiling itself. Required: the ceiling is the number, not the unit. */
  total: number;
  /** What `total` counts. Defaults to `tokens`. */
  unit?: BudgetUnit;
}

/**
 * The part of a task's `sandbox` request this client sends: the profile
 * selection. The server accepts the other `sandbox` keys too
 * (`specs/REST-Service/API.md`).
 */
export interface TaskSandboxRequest {
  /** `disabled` runs the task's agents without a sandbox. */
  profile?: string;
}

export interface CreateTaskRequest {
  /** Tenant identifier for multi-tenant deployments */
  tenantId?: string;
  /** Project identifier for organizing tasks */
  projectId?: string;
  /** The prompt describing what the agent should do */
  prompt: string;
  /** Repository configuration */
  repo: Repository;
  /** Runtime configuration */
  runtime: Runtime;
  /** Workspace execution preferences */
  workspace?: WorkspaceConfig;
  /** Agent configuration(s) for task execution */
  agents: Agent[];
  /** Local filesystem path for in-place task execution */
  workspace_path?: string;
  /** Working copy mode: 'in_place', 'git_worktree', 'overlay', 'snapshot' */
  working_copy_mode?: string;
  /**
   * The sandbox the task's agents run in. Omitted, they run under the
   * launcher's default profile, `local`; `{ profile: 'disabled' }` runs them
   * without a sandbox (`specs/REST-Service/API.md`, `sandbox`).
   */
  sandbox?: TaskSandboxRequest;
  /** Delivery configuration */
  delivery?: Delivery;
  /** Output configuration */
  output: OutputConfig;
  /**
   * The task's spend ceiling. Omit for an uncapped task.
   *
   * Set here and nowhere else: spend is an infrastructure decision, and no
   * SDK route raises it. A misspelled key is a `400`, not a silently uncapped
   * task — see `Task-Orchestration-SDK.md` "Spend budget".
   */
  budget?: TaskBudget;
  /** Custom labels for categorization */
  labels?: Record<string, string>;
  /**
   * The channel this task arrived on. Its feedback requests are delivered
   * back on it (`specs/Communication-Channels.md` § "Channel Symmetry").
   * Omitted: the task arrived on the REST API channel.
   */
  origin?: ChannelOrigin;
  /** Webhook configurations for notifications */
  webhooks?: Array<{
    /** Event type to trigger the webhook */
    event: string;
    /** Webhook URL */
    url: string;
  }>;
  /** Fleet assignment requirements for executor selection. */
  fleet?: FleetConfig;
  /**
   * Capabilities the executor running this task must advertise
   * (`specs/Self-Hosted-Fleet.md` §3.4): each entry an executor-feature
   * catalog name (`os.linux`, `gpu.cuda`) with an optional semver
   * requirement. A server with enrolled executors places the task on one that
   * meets them all, or refuses it naming what is unmet.
   */
  requires?: RequiredFeatureRequest[];
  /**
   * LLM provider configuration (API URL, key, style).
   *
   * When specified, spawned agents will use this provider instead of defaults.
   * Used to route agents through the LLM API Proxy in E2E tests.
   */
  llmProvider?: {
    apiStyle: 'openai' | 'anthropic';
    baseUrl: string;
    apiKey: string;
    model?: string | undefined;
  };
  /**
   * Task executor configuration for selecting execution mode.
   *
   * Controls whether the task is executed directly (native) or via the
   * Agent Harbor long-horizon loop driver (agent-harbor).
   *
   * Defaults to `native` for REST API clients.
   */
  taskExecutor?: TaskExecutorRequest;
  /**
   * Starting point mode or ID for workspace provisioning.
   *
   * When set, the task will be launched from a specific starting point
   * instead of the default repository branch. Accepted values:
   * - `"clean"` : use a clean-build starting point
   * - `"dirty"` : use a dirty capture of the current working copy
   * - Any other string is treated as a specific starting point ID
   *
   * Omit this field to let the system choose automatically.
   */
  fromSnapshot?: string;
  /**
   * Client-selected context files (spec documents) to include in the
   * manager agent's prompt context. When provided, the server merges
   * these with its own semantic search results, giving client selections
   * priority (score 1.0).
   *
   * Each entry is a workspace-relative file path (e.g., "specs/Auth.md").
   */
  contextFiles?: string[];
  /**
   * Task-associated context files to register with the daemon for the new
   * task. Each entry advertises a file (typically inside `<workspace>/.ah/`)
   * that the user is encouraged to inspect or edit while the task runs.
   *
   * The daemon stores the list per task and exposes it via:
   *
   * - `GET    /api/v1/tasks/{taskId}/context-files`
   * - `GET    /api/v1/tasks/{taskId}/context-files/{name}`
   * - `PUT    /api/v1/tasks/{taskId}/context-files/{name}`
   * - `POST   /api/v1/tasks/{taskId}/context-files/{name}/append`
   *
   * The listing endpoint merges these registered entries with files
   * auto-discovered under `<workspace>/.ah/`; registered entries win on
   * `name` collisions. The API is intentionally agnostic about what any
   * individual file means — interpretation of edits is the manager
   * agent's responsibility.
   */
  taskContextFiles?: ContextFile[];
  /**
   * Parent session ID for event fan-out. Child session events are
   * automatically wrapped in SubAgent events and broadcast to the parent.
   */
  parentSessionId?: string;
  /**
   * The execution profile the launch runs under and its explicit overrides
   * (`specs/Execution-Profiles.md` § "Admission"). A field set both inline and
   * by the profile without an override is refused as `ambiguous-field`.
   */
  executionProfile?: LaunchExecutionProfile;
  /**
   * The per-task tool allow-list (`specs/REST-Service/API.md` § "Per-task
   * tool allow-list"): the agent CLI runs with exactly these tools, in its own
   * vocabulary, and its permission prompts are not bypassed. Omitted: the
   * agent holds every tool of its CLI. `[]`: no tool. Accepted only for an
   * agent whose launcher enforces it (today `claude`); otherwise `400`.
   */
  allowedTools?: string[];
  /**
   * Per-task Extension overrides (`--with` / `--without`, EX13). Carries the
   * structured `with` selectors (with optional per-task `options`) and the
   * `without` removals the launch dialog assembles from its per-task Extensions
   * toggles. Omitted (default) falls through to the layered `[extensions] default`
   * set, exactly like the Rust `CreateTaskRequest.extensions` field. The key was
   * `extras` before the Extensions rebrand; the server refuses it now.
   */
  extensions?: ExtensionsRequest;
  /**
   * The front-end that creates the task, which its sessions record as their
   * origin (specs/Session-Lifecycle.md FES-AREQ10). The WebUI sends `webui`.
   */
  originFrontEnd?: OriginFrontEnd | undefined;
}

/**
 * Source of a {@link ContextFile} entry — distinguishes files explicitly
 * registered by a task spawner (typically the loop driver) from files the
 * daemon discovered automatically by scanning `<workspace>/.ah/`.
 */
export type ContextFileSource = 'registered' | 'auto-discovered';

/**
 * A single task-associated context file.
 *
 * Task-associated context files are files in (or near) a task's workspace
 * that the user is encouraged to inspect or edit while the task is
 * running — for example a curated backlog, a dispatcher prompt template,
 * a learned-context cache, an audit checklist, or a user-instruction
 * inbox. The daemon exposes them via the `context-files` REST endpoints.
 *
 * Filesystem-derived metadata (`lastModified`, `size`, `etag`) is
 * populated by the listing endpoint at request time; clients submitting
 * a `CreateTaskRequest` should leave them empty/undefined.
 */
export interface ContextFile {
  /**
   * Short stable identifier for this file, unique per task. Must match
   * `^[a-z0-9][a-z0-9-]{0,62}$` (lowercase kebab-case, 1–63 chars). The
   * name is used as the `{name}` URL segment in the per-file endpoints.
   */
  name: string;
  /** Absolute path on the daemon host where the file lives. */
  path: string;
  /**
   * One-line human description of what the file is for. Used by the UI
   * to label the entry in surfaces such as a "task context" panel.
   */
  purpose?: string;
  /**
   * True if the user is encouraged to edit this file. False for files
   * the loop driver expects to own exclusively (e.g. process
   * observation logs). The daemon rejects `PUT` requests against
   * non-editable entries with HTTP 403.
   */
  editable?: boolean;
  /**
   * True if writes should be limited to appends. The daemon rejects
   * full-content `PUT` requests against append-only entries and exposes
   * a sibling `POST .../{name}/append` endpoint instead.
   */
  appendOnly?: boolean;
  /** RFC3339 last-modified timestamp populated by the listing endpoint. */
  lastModified?: string;
  /** Size in bytes populated by the listing endpoint. */
  size?: number;
  /**
   * Strong ETag derived from path+mtime+size. Clients pass this back
   * in `If-Match` headers on `PUT` to get optimistic concurrency
   * control. Populated by the listing endpoint.
   */
  etag?: string;
  /** Whether the entry was registered explicitly or auto-discovered. */
  source?: ContextFileSource;
}

/**
 * Response body for `GET /api/v1/tasks/{taskId}/context-files`.
 */
export interface ListContextFilesResponse {
  files: ContextFile[];
}

/**
 * Body for `POST /api/v1/tasks/{taskId}/context-files/{name}/append`.
 */
export interface AppendContextFileRequest {
  /**
   * Text to append. The daemon writes the bytes verbatim; callers are
   * responsible for any leading/trailing newlines they want.
   */
  text: string;
}

/**
 * Response from task creation.
 *
 * Contains information about the created session(s).
 */
export interface CreateTaskResponse {
  /** Unique task identifier */
  task_id: string;
  /** IDs of sessions created for this task */
  session_ids: string[];
  /** Current status of the task */
  status: string;
  /** HATEOAS links for related resources */
  links: {
    /** Link to this task */
    self: string;
    /** Link to event stream */
    events: string;
    /** Link to logs */
    logs: string;
  };
  /**
   * Current execution phase from the loop driver (e.g., "manager",
   * "implementation", "review", "completed").
   * Undefined for one-off tasks or when the loop driver hasn't started.
   */
  phase?: string;
  /**
   * Executive summary of the task's current progress.
   * Undefined when not available.
   */
  executive_summary?: string;
  /**
   * Elapsed time in milliseconds since task creation.
   * Undefined when the creation time is not available.
   */
  elapsed_ms?: number;
  /**
   * Where each session runs, for a task the local daemon created on one of
   * its connected servers (Self-Hosted-Fleet M14). Absent otherwise.
   */
  origins?: SessionOrigin[];
}

/**
 * One required executor feature of a task (`CreateTaskRequest.requires`).
 */
export interface RequiredFeatureRequest {
  /** The executor-feature catalog name, e.g. `os.linux`. */
  feature: string;
  /** An optional semver requirement on the advertised version. */
  versionReq?: string;
}

/**
 * The task label naming the connected server (a `[servers.<name>]` catalog
 * entry of the local daemon) to create the task on (Self-Hosted-Fleet M14).
 */
export const TASK_SERVER_LABEL = 'agentHarbor.server';

/**
 * The task label naming the enrolled executor the server places the task on
 * (Self-Hosted-Fleet M4).
 */
export const TASK_EXECUTOR_LABEL = 'agentHarbor.executorId';

/**
 * One connected server of the local daemon (`GET /api/v1/fleet/servers`).
 */
export interface FleetServer {
  /** The `[servers.<name>]` catalog name. */
  name: string;
  /** The server's base URL. */
  url: string;
  /** `connecting`, `online` or `offline`. */
  state: string;
}

/** `GET /api/v1/fleet/servers`. */
export interface FleetServersResponse {
  servers: FleetServer[];
}

/** One executor of a connected server (`GET /api/v1/fleet/servers/{name}/executors`). */
export interface FleetExecutor {
  id: string;
  os?: string;
  health?: string;
  capabilities?: { os?: string; arch?: string; entitled?: boolean };
}

/** `GET /api/v1/fleet/servers/{name}/executors`: the server's executor inventory. */
export interface FleetExecutorsResponse {
  items: FleetExecutor[];
  total: number;
}

// =============================================================================
// Session search (`GET /api/v1/search/sessions`)
// =============================================================================
//
// The wire types of `crates/ah-rest-api-contract/src/session_search.rs`: the
// hit schema of `specs/Federated-Session-Search.md` §5, served by the server's
// session index (`specs/Fleet-Session-Archive.md` §4, milestone FSA5). Field
// names are the server's (snake_case), as it serializes them.

/** The parameters of `GET /api/v1/search/sessions`. */
export interface SessionSearchParams {
  /** The query text (`specs/Hub-Synced-Session-Search.md`, HSS2 language). */
  q: string;
  /** Hits to return, 1 to 100 (the server's default is 20). */
  limit?: number;
  /** Only sessions of this agent (`claude-code`, `codex`, …). */
  agent?: string;
}

/** An `agent_harbor` hit: a session the server holds (recorded live, or imported). */
export interface AgentHarborSessionSearchHit {
  session_kind: 'agent_harbor';
  session_id: string;
  task_id?: string | null;
  title: string;
  /** `local` for a session that ran on the server itself, else the executor id. */
  origin_node: string;
  origin_server?: string | null;
  agent_type: string;
  created_at: string;
  updated_at: string;
  matched_snippet: string;
  /** In `[0, 1)`; higher ranks first. */
  score: number;
  has_filesystem_snapshots: boolean;
  /** An imported session's provenance (absent for a session recorded by Agent Harbor). */
  native_session_id?: string;
  native_file_path?: string;
  node_hostname?: string;
  working_directory?: string;
  /** Where the best match was found (`user_message`, `tool_call`, …). */
  matched_in?: string;
  pull_requests?: string[];
}

/** An `agent_native` hit: a native session an executor found in place. */
export interface AgentNativeSessionSearchHit {
  session_kind: 'agent_native';
  session_id: string;
  /** The agent that wrote the session (`claude-code`, `codex`, …). */
  source_agent: string;
  title: string;
  origin_node: string;
  origin_server?: string | null;
  node_hostname: string;
  native_file_path: string;
  working_directory?: string | null;
  created_at?: string | null;
  updated_at: string;
  matched_snippet: string;
  score: number;
  has_filesystem_snapshots: boolean;
  resumable: boolean;
  forkable: boolean;
}

/** One session that matched a search, tagged by `session_kind`. */
export type SessionSearchHit = AgentHarborSessionSearchHit | AgentNativeSessionSearchHit;

/** `GET /api/v1/search/sessions` without `stream=true`. */
export interface SessionSearchResponse {
  query: string;
  /** Ranked, best first. */
  hits: SessionSearchHit[];
  total_hits: number;
  /** More sessions were candidates than one search verifies. */
  truncated?: boolean;
  elapsed_ms: number;
  index_features?: string[];
  unserved?: { part: string; needs: string; reason: string }[];
  /** Did-you-mean suggestions for query words no session holds. */
  suggestions?: string[];
}

/**
 * Where a session created through the local daemon runs: the connected
 * server and the executor it placed the session on.
 */
export interface SessionOrigin {
  sessionId: string;
  server: string;
  executorId?: string;
}

/**
 * Where a listed session runs, when it runs on one of the local daemon's
 * connected servers (Self-Hosted-Fleet M15): the daemon lists a fleet
 * session with its origin as the {@link TASK_SERVER_LABEL} and
 * {@link TASK_EXECUTOR_LABEL} labels. `undefined` for a session of this
 * machine (no server label).
 */
export function sessionOrigin(session: Pick<Session, 'id' | 'labels'>): SessionOrigin | undefined {
  const server = session.labels?.[TASK_SERVER_LABEL]?.trim();
  if (!server) return undefined;
  const executorId = session.labels?.[TASK_EXECUTOR_LABEL]?.trim();
  return { sessionId: session.id, server, ...(executorId ? { executorId } : {}) };
}

/**
 * Task status values.
 */
export type TaskStatus = 'pending' | 'running' | 'paused' | 'completed' | 'failed' | 'cancelled';

/**
 * Response from GET /api/v1/tasks/{id}.
 *
 * Contains full task details including loop driver metadata when available.
 */
export interface TaskResponse {
  /** Unique task identifier */
  id: string;
  /** User's original task prompt/description */
  prompt: string;
  /** Execution strategy for this task */
  loop_type: string;
  /** Arbitrary state data for the loop driver */
  loop_state: unknown;
  /** Current iteration of the main loop (0-indexed) */
  iteration: number;
  /** Current status of this task */
  status: TaskStatus;
  /** Path to the workspace directory for this task */
  workspace_path?: string;
  /** Total number of sessions created for this task */
  session_count: number;
  /** ISO 8601 timestamp when this task was created */
  created_at: string;
  /** ISO 8601 timestamp when this task was last updated */
  updated_at: string;
  /** Links to related resources */
  links: {
    /** Link to this task */
    self: string;
    /** Link to task's sessions */
    sessions: string;
    /** Link to task's events */
    events: string;
  };
  /**
   * Current execution phase from the loop driver (e.g., "manager",
   * "implementation", "review", "completed").
   * Undefined for one-off tasks or when the loop driver hasn't started.
   */
  phase?: string;
  /**
   * Executive summary of the task's current progress.
   * Undefined when not available.
   */
  executive_summary?: string;
  /**
   * Elapsed time in milliseconds since task creation.
   * Undefined when the creation time is not available.
   */
  elapsed_ms?: number;
}

/**
 * Response from GET /api/v1/tasks.
 *
 * Contains task rows with loop-driver metadata when available.
 */
export interface TaskListResponse {
  /** List of tasks matching the query */
  tasks: TaskResponse[];
  /** Total number of tasks matching the filter before pagination */
  total: number;
  /** Link to the next page of results, if available */
  next_page?: string;
}

// =============================================================================
// Session Types
// =============================================================================

/**
 * All possible session status values.
 *
 * A session progresses through various states during its lifecycle.
 */
export type SessionStatus =
  | 'queued'
  | 'provisioning'
  | 'running'
  | 'pausing'
  | 'paused'
  | 'resuming'
  | 'stopping'
  | 'stopped'
  | 'completed'
  | 'failed'
  | 'cancelled'
  /**
   * The work ended and this session's resources have not been released.
   *
   * Terminal — no further events arrive — but NOT released: a session in this
   * state is still holding a workspace, so an in-use guard must still count
   * it. Distinct from the `session.finished` *event*, which is about a whole
   * run reaching its outcome.
   */
  | 'finished'
  /**
   * This session's resources have been released, with no outcome recorded for
   * it. A session that has a verdict records it as `completed` / `failed` /
   * `cancelled` instead.
   */
  | 'reclaimed'
  /**
   * The session's execution was lost (its host, recorder or agent process
   * went away) and nobody decided it stops. Dormant and resumable like
   * `stopped`, which now means only a deliberate stop; neither ends the
   * session (`specs/Session-Activity-States.md`, NI-OD5).
   */
  | 'interrupted'
  /**
   * A hard spend circuit-breaker paused the session; a budget approval resumes
   * it. Not terminal. Its pause metadata is a `BudgetPauseState`
   * (`specs/Spend-Circuit-Breakers.md` § "`SessionStatus::PausedByBudget`").
   */
  | 'paused_by_budget';

/**
 * The pause metadata of a `paused_by_budget` session. Amounts are the unit's
 * integer: microdollars for `usd`, tokens for `tokens`.
 */
export interface BudgetPauseState {
  trippedAtMs: number;
  scope: string;
  window: string;
  unit: string;
  limitValue: number;
  spentValue: number;
  suggestedTopUp: number;
}

/** The budget approval a `budget_approval_required` inbox item waits on. */
export interface InboxBudgetApproval {
  pause: BudgetPauseState;
  campaignId?: string;
  /** Every session paused on the cap, earliest first. */
  pausedSessions: string[];
  /** Seconds left at `generatedAt` before the prompt cache expires. */
  cacheExpiresInSecs?: number;
  /** What consumed the tripped window, from the spend ledger. */
  spend?: InboxBudgetSpend;
}

/**
 * The spend recorded in a tripped window: its tokens by category, and the
 * sessions and models that spent most of it (most first, at most five; by
 * cost for a `usd` cap, by tokens otherwise).
 */
export interface InboxBudgetSpend {
  tokens: BudgetTokenBreakdown;
  /** The priced turns' API-equivalent cost, microdollars. */
  costMicrodollars: number;
  /** Turns recorded with no price. */
  unpricedTurns: number;
  topSessions: BudgetSpendShare[];
  topModels: BudgetSpendShare[];
}

/** A window's tokens by category (`cacheWrite` sums every cache lifetime). */
export interface BudgetTokenBreakdown {
  uncachedInput: number;
  cacheRead: number;
  cacheWrite: number;
  output: number;
}

/** One session's or one model's part of a window's spend. */
export interface BudgetSpendShare {
  /** The session id, or the model id. */
  id: string;
  tokens: number;
  costMicrodollars: number;
}

/**
 * The body of `POST /api/v1/sessions/{id}/approve-budget` and
 * `POST /api/v1/tasks/{taskId}/approve-budget`
 * (`specs/Spend-Circuit-Breakers.md` § "Authority Check and Audit Trail").
 * `amount` is microdollars for `usd`, tokens for `tokens`; `add` raises the
 * tripped ceiling by it, `set` makes it the new ceiling.
 */
export interface ApproveBudgetRequest {
  unit: 'usd' | 'tokens';
  mode: 'add' | 'set';
  amount: number;
  reason?: string;
  /**
   * Explicit top-ups of the session's other ceilings, one per level and
   * unit (`--top-up <level>=<delta>`). Required for every level with a
   * ceiling, other than the tripped one, that would otherwise trip again on
   * the resumed session's next turn (`spend_ancestor_top_up_required`):
   * an ancestor level's, a narrower level's, or another window of the
   * tripped level. Refused for any other level
   * (`spend_top_up_not_required`). Nothing is ever topped up automatically.
   */
  topUps?: BudgetAncestorTopUp[];
}

/**
 * A level of the spend hierarchy whose ceilings an approval tops up
 * explicitly. The name is round D's, when only levels above the tripped
 * ceiling took a top-up; the branch (the session) and the tripped level
 * (for its other windows) take one too.
 */
export type BudgetAncestorLevel = 'branch' | 'campaign' | 'role' | 'department' | 'org';

/**
 * An explicit top-up of one level. One amount raises each of the level's
 * ceilings in the unit that would trip again. `mode` is `add` when absent;
 * `set` makes `amount` the new ceiling (USD only), which must be above the
 * window's spend and the ceiling in force and is recorded as the
 * difference.
 */
export interface BudgetAncestorTopUp {
  level: BudgetAncestorLevel;
  unit: 'usd' | 'tokens';
  mode?: 'add' | 'set';
  /** Microdollars for `usd`, tokens for `tokens`. */
  amount: number;
}

/** A ceiling, other than the tripped one, that an approval raised. */
export interface BudgetRaisedAncestor {
  overrideId: string;
  level: BudgetAncestorLevel;
  scope: string;
  window: string;
  unit: 'usd' | 'tokens';
  delta: number;
  newLimit: number;
  spent: number;
}

/**
 * A level with a ceiling that would trip again after an approval, with the
 * smallest top-up (microdollars or tokens) that clears it: the largest gap
 * among the level's re-tripping ceilings in the unit.
 */
export interface SpendTopUpGap {
  level: BudgetAncestorLevel;
  unit: 'usd' | 'tokens';
  minimum: number;
}

/** One session an approval resumed. */
export interface BudgetResumedSession {
  sessionId: string;
  status: SessionStatus;
  woken: boolean;
  detail?: string;
}

/** The answer of a recorded budget approval. */
export interface ApproveBudgetResponse {
  overrideId: string;
  scope: string;
  window: string;
  unit: string;
  delta: number;
  newLimit: number;
  spent: number;
  approvedBy: string;
  resumed: BudgetResumedSession[];
  /** The ancestor ceilings raised by the request's explicit top-ups. */
  ancestors?: BudgetRaisedAncestor[];
}

/** The refusal codes of a budget approval (`SpendApprovalErrorBody.error`). */
export type SpendApprovalErrorCode =
  | 'spend_approval_forbidden'
  | 'spend_envelope_exceeded'
  | 'not_paused_by_budget'
  | 'spend_approval_ambiguous'
  | 'spend_pause_already_approved'
  | 'session_paused_by_budget'
  | 'spend_top_up_invalid'
  | 'spend_ancestor_top_up_required'
  | 'spend_top_up_not_required'
  | (string & {});

/** The next role of the `spend.approve` escalation chain. */
export interface SpendNextApprover {
  role: string;
  people: string[];
}

/**
 * The body of a refused approval: `spend_approval_forbidden` or
 * `spend_envelope_exceeded` (403), `not_paused_by_budget`,
 * `spend_approval_ambiguous`, `spend_pause_already_approved`,
 * `session_paused_by_budget` or `spend_ancestor_top_up_required` (409),
 * `spend_top_up_invalid` or `spend_top_up_not_required` (422).
 */
export interface SpendApprovalErrorBody {
  error: SpendApprovalErrorCode;
  detail: string;
  nextApprover?: SpendNextApprover;
  /** For `spend_ancestor_top_up_required`: each level that would trip again. */
  topUpGaps?: SpendTopUpGap[];
}

/**
 * Starting-point selection mode exposed by REST sessions.
 */
export type StartingPointSelectionKind = 'image-backed' | 'filesystem';

/** Outcome reported by launch-time Layer-4 materialization. */
export type StartingPointBuildStatus = 'built' | 'cache-hit';

/** Build metadata retained when a session launch materializes its artifact. */
export interface StartingPointBuildMetadata {
  /** Whether a new image was built or an exact cache key was reused. */
  status: StartingPointBuildStatus;
  /** Deterministic recipe/source/parent key used for Layer-4 reuse. */
  materializationKey?: string;
}

/**
 * First-class starting-point selection metadata for a session.
 *
 * This mirrors metadata persisted on sessions while avoiding provider
 * credentials and mutable runtime launch details.
 */
export interface StartingPointSelection {
  /** Whether the selected starting point was image-backed or filesystem-backed. */
  kind: StartingPointSelectionKind;
  /** Starting-point ID selected for this session. */
  startingPointId: string;
  /** Artifact identity selected for image-backed starts, when known. */
  selectedArtifactIdentity?: string;
  /** Human-readable fallback reason, when image-backed resolution fell back. */
  fallbackReason?: string;
  /** Materializer outcome for artifacts resolved while launching the session. */
  build?: StartingPointBuildMetadata;
}

export type StartingPointArtifactKind =
  | 'filesystem-snapshot'
  | 'oci-image'
  | 'local-vm-image'
  | 'cloud-vm-image';

export type StartingPointExecutionEnvironmentKind =
  | 'local-host'
  | 'devcontainer'
  | 'local-vm'
  | 'cloud-vm'
  | 'remote-host'
  | 'custom';

export type BranchMaintenanceOutcome = 'built' | 'already-current' | 'failed' | 'backing-off';

export type BranchMaintenanceRefreshTrigger = 'scheduled' | 'manual' | 'webhook' | string;

export interface TrackedExecutionEnvironmentConfig {
  kind: string;
  name: string;
  os: string;
  arch: string;
  variant?: string | null;
  'artifact-kind': string;
}

export interface TrackedRefConfig {
  project: string;
  'repo-url': string;
  ref: string;
  'execution-environments': TrackedExecutionEnvironmentConfig[];
  'refresh-cadence'?: string | null;
  'stale-after'?: string | null;
  retention?: Record<string, unknown> | null;
}

export interface StartingPointExecutionEnvironment {
  kind: StartingPointExecutionEnvironmentKind | string;
  name: string;
}

export interface StartingPointArchitecture {
  os: string;
  arch: string;
  variant?: string | null;
}

export interface BranchMaintenanceKey {
  project: string;
  repo_url: string;
  ref_name: string;
  environment: StartingPointExecutionEnvironment;
  architecture: StartingPointArchitecture;
  artifact_kind: StartingPointArtifactKind | string;
}

export interface Layer4ArtifactSummary {
  artifact_identity: string;
  resolved_source_commit: string;
  source_ref?: string | null;
  created_at: string;
}

export interface BranchMaintenanceInFlight {
  trigger: BranchMaintenanceRefreshTrigger;
  started_at: string;
}

export interface BranchMaintenanceResult {
  outcome: BranchMaintenanceOutcome;
  trigger: BranchMaintenanceRefreshTrigger;
  resolved_source_commit?: string | null;
  artifact?: Layer4ArtifactSummary | null;
  previous_valid_artifact?: Layer4ArtifactSummary | null;
  message: string;
  completed_at: string;
}

export interface BranchMaintenanceStatus {
  key: BranchMaintenanceKey;
  in_flight?: BranchMaintenanceInFlight | null;
  last_result?: BranchMaintenanceResult | null;
  previous_valid_artifact?: Layer4ArtifactSummary | null;
  next_retry_at?: string | null;
  consecutive_failures: number;
}

export interface BranchMaintenanceStatusResponse {
  configuredTrackedRefs: TrackedRefConfig[];
  statuses: BranchMaintenanceStatus[];
  count: number;
}

export interface StartingPointImageArtifactStatus {
  startingPointId: string;
  repoUrl: string;
  recordKind: string;
  artifactKind: StartingPointArtifactKind | string;
  artifactIdentity: string | null;
  parentArtifactIdentity: string | null;
  provider: string | null;
  providerReference: string | null;
  providerMetadata: Record<string, string>;
  resolvedSourceCommit: string | null;
  sourceRef: string | null;
  recipeCacheKey: string | null;
  retentionClass: string | null;
  sizeBytes: number | null;
  actualSizeBytes: number | null;
  logicalSizeBytes: number | null;
  cloudStorageCostMicros: number | null;
  artifactCreatedAt: string | null;
  artifactLastUsedAt: string | null;
  artifactUseCount: number | null;
}

export interface StartingPointImageArtifactGroup {
  artifactKind: StartingPointArtifactKind | string;
  provider: string | null;
  count: number;
  providerNativeReferenceCount: number;
  missingProviderNativeReferenceCount: number;
  totalSizeBytes: number;
  totalActualSizeBytes: number;
  totalLogicalSizeBytes: number;
  totalCloudStorageCostMicros: number;
  artifacts: StartingPointImageArtifactStatus[];
}

export interface StartingPointGcAvailability {
  status: 'succeeded' | 'failed' | 'unavailable' | 'not-run' | string;
  message: string;
  runId?: string;
  source?: string;
  startedAt?: string;
  finishedAt?: string;
  dryRun?: boolean;
  adoptedInFlightBuilds?: number;
  deletedOrphanedCloudImages?: number;
  staleLocksRemoved?: number;
  partialFinalizationsRemoved?: number;
  staleCreateIntentsRemoved?: number;
  reclaimedCloudStorageCostMicros?: number;
  errorMessage?: string;
}

export interface StartingPointImageIntentStatusCount {
  status: string;
  count: number;
}

export interface StartingPointImageIntentProviderStatus {
  provider: string;
  count: number;
  statuses: StartingPointImageIntentStatusCount[];
}

export interface StartingPointImageIntentTrackingStatus {
  status: 'available' | 'partial' | 'unavailable' | string;
  unfinishedCount: number;
  malformedCount: number;
  unfinishedByProvider: StartingPointImageIntentProviderStatus[];
  message: string | null;
}

export interface StartingPointImageGcStatusResponse {
  activeImageArtifactCount: number;
  activeProviderNativeReferenceCount: number;
  missingProviderNativeReferenceCount: number;
  groups: StartingPointImageArtifactGroup[];
  intentTracking: StartingPointImageIntentTrackingStatus;
  lastReconciliation: StartingPointGcAvailability;
}

/**
 * Version control system configuration for a session.
 *
 * Represents the VCS state that was used when creating the session.
 */
export interface VcsConfig {
  /** Git repository URL */
  repo_url?: string;
  /** Branch name */
  branch?: string;
  /** Specific commit SHA */
  commit?: string;
}

/**
 * Session information from the API.
 *
 * Represents a single agent execution session.
 */
/**
 * The front-end a session was started from (specs/Session-Lifecycle.md
 * FES-AREQ10): a built-in value, or the id of a front-end an extension
 * contributes. `unknown` when it was not recorded; show no label for it.
 */
export type OriginFrontEnd =
  | 'cli'
  | 'ah-lite'
  | 'webui'
  | 'tui'
  | 'manager'
  | 'unknown'
  | (string & Record<never, never>);

export interface Session {
  /** Unique session identifier */
  id: string;
  /** Tenant identifier */
  tenantId?: string;
  /** Project identifier */
  projectId?: string;
  /** Current session status */
  status: SessionStatus;
  /** ISO 8601 timestamp of session creation */
  createdAt: string;
  /** ISO 8601 timestamp of the last server-side mutation of this session */
  updatedAt: string;
  /** Original prompt for this session */
  prompt: string;
  /** Version control system configuration */
  vcs: VcsConfig;
  /** Runtime configuration */
  runtime: Runtime;
  /** Workspace mounted for this session. */
  workspace?: {
    snapshotProvider: string;
    snapshotPreference?: string[];
    mountPath: string;
    host?: string;
    devcontainerDetails?: unknown;
  };
  /** Agent configuration */
  agent: Agent;
  /** Delivery configuration */
  delivery?: Delivery;
  /** Custom labels */
  labels?: Record<string, string>;
  /**
   * Parent session IDs for DAG topology.
   *
   * Sessions form a directed acyclic graph (DAG):
   * - Empty/absent for root sessions or parallel-start sessions
   * - Single entry for simple branching (e.g., manager spawns implementation)
   * - Multiple entries for merge nodes (e.g., supervisor merges impl + reviews)
   */
  parentSessionIds?: string[];
  /**
   * If this session is a compaction continuation, the session it continues from.
   *
   * Distinct from `parentSessionIds`: continuations represent the same logical
   * session split due to context window limits, not a fork in the DAG.
   */
  continuesFrom?: string;
  /** Durable fork point metadata for snapshot-backed session branches. */
  forkedFrom?: SessionForkPoint;
  /** AgentHarborFS branch backing this session's writable fork workspace. */
  agentharborfsBranchId?: string;
  /** Snapshot used as this session branch's base filesystem state. */
  baseSnapshot?: SnapshotReference;
  /** First-class starting-point selection metadata, when this session used one. */
  startingPointSelection?: StartingPointSelection;
  /** Current head snapshot for the backing AgentHarborFS branch when known. */
  headSnapshot?: SnapshotReference;
  /** Reason the starting-point launch fell back from the selected artifact, when applicable. */
  startingPointFallbackReason?: string;
  /** HATEOAS links for related resources */
  links: {
    /** Link to this session */
    self: string;
    /** Link to event stream */
    events: string;
    /** Link to logs */
    logs: string;
  };
  /** Last 3 events for SSR pre-population (active sessions only) */
  recent_events?: (SessionEvent | Record<string, unknown>)[];
  /** Explicit turn-end/question state; source identifies heuristic estimates. */
  awaiting_input?: boolean | undefined;
  awaiting_input_source?: string | undefined;
  /**
   * The compact cost of a list item (REST-Service/API.md § List Sessions); absent
   * when the caller may not read the usage records or there is no usage source.
   */
  cost?: SessionListCost | undefined;
  failure_reason?: string | undefined;
  /**
   * The `outcome:` the session's own report states once it has settled —
   * `done`, `partial`, `blocked` or `failed` (specs/Sub-Session-Reporting.md).
   * The agent's claim; `ah session report <id>` has Agent Harbor's checks.
   */
  reported_outcome?: string | undefined;
  /**
   * How the agent's conversation context was reconstructed when the session
   * was restored or branched: `replay` when the agent could not resume and was
   * launched fresh with its prior user turns replayed, which restores the
   * context only approximately (specs/Agent-Time-Travel.md). Shown as a hint.
   */
  contextReconstruction?: string | undefined;
  /** The warning raised with `contextReconstruction`. */
  contextReconstructionWarning?: string | undefined;
  /** The user-set level (specs/Inbox-Prioritization.md § Session Priority). */
  priority?: SessionPriority | undefined;
  /**
   * The front-end the session was started from (specs/Session-Lifecycle.md
   * FES-AREQ10). Absent from an older server: read it as `unknown`.
   */
  originFrontEnd?: OriginFrontEnd | undefined;
  /** The prompt-cache warmth estimate, once the server has anything to estimate from. */
  cacheWarmth?: SessionCacheWarmth | undefined;
  /**
   * The session is `running`, but the daemon restarted and its recorder has
   * not reconnected yet (specs/Live-Upgrades.md OD-5). Shown as
   * `reconnecting`, never as `stopped`. Absent otherwise.
   */
  reconnecting?: boolean | undefined;
  /**
   * The session is `running`, and its runner (the process that owns the
   * agent's terminal) is on an older Agent Harbor build than the one installed
   * on its host. Information only: the runner moves to the installed build when
   * its agent next restarts. Shown as `runner behind`. Absent otherwise.
   */
  runner_behind?: boolean | undefined;
  /**
   * The session is `running`, and a new launch of its agent would run another
   * executable than the one it runs: an agent upgrade is pending. The new
   * version is not carried; shown as `pending agent <reported version>→?`.
   * Absent otherwise.
   */
  agent_upgrade_pending?: boolean | undefined;
  /**
   * The one-line label the operator gave the launch (`ah --description`,
   * specs/CLI/session.md), the name the hub knows the session by. Absent when
   * none was given.
   */
  description?: string | undefined;
  /**
   * The session's handle, the name it is quoted by (specs/Session-Handles.md
   * SH-AREQ6): `display` is `<qualifier>:<name>`; a child session shows its
   * parent's handle followed by `.<suffix>`. Absent for a session written
   * before handles existed, and from an older server.
   */
  handle?: SessionHandle | undefined;
  /**
   * The fields this server does not know because the machine running the
   * session withholds them (`workspace`, `prompt`, `vcs`): a withheld field
   * reads back empty, never as a placeholder. Absent when nothing is withheld.
   */
  withheld?: string[] | undefined;
}

/**
 * A session's handle (specs/Session-Handles.md SH-AREQ6). Show `display`
 * in full when sessions of more than one scope can appear, else `@<name>`.
 */
export interface SessionHandle {
  /** The kind of scope the name is unique in. */
  scope: 'host' | 'workspace' | 'project' | 'org';
  /** Which instance of the scope: the device name for `host`. */
  qualifier: string;
  /** The name (for a child session, the parent's name and `.<suffix>`). */
  name: string;
  /** The full form, `<qualifier>:<name>`. */
  display: string;
  /**
   * The session no longer holds this handle: it moved to another session or
   * was claimed after the session ended (SH-AREQ5). Absent while it holds it.
   */
  superseded?: boolean;
}

/**
 * `GET /api/v1/sessions/resolve?ref=` (SH-AREQ7): the session, as
 * `GET /api/v1/sessions/{id}` shows it, and whether the reference was a
 * handle the session no longer holds.
 */
export type ResolvedSession = Session & { superseded?: boolean };

/** The `409` answer to a session reference that names more than one session. */
export interface AmbiguousSessionReference {
  code: 'ambiguous_session_reference';
  message: string;
  candidates: { id: string; handle?: SessionHandle }[];
}

/** A session's user-set priority, most urgent first. */
export type SessionPriority = 'urgent' | 'high' | 'normal' | 'low';

/** Every priority level, most urgent first (keys 1 to 4 set them in this order). */
export const SESSION_PRIORITIES: readonly SessionPriority[] = ['urgent', 'high', 'normal', 'low'];

/**
 * A session's prompt-cache warmth estimate (`cacheWarmth` on session list and
 * detail responses; specs/REST-Service/API.md § Cache Warmth). It never carries
 * the stake: the UI shows time left, never money.
 */
export interface SessionCacheWarmth {
  state: 'warm' | 'expiring' | 'cold' | 'neutral' | 'unknown';
  /** When the cached prefix is expected to expire (ISO 8601). */
  deadline?: string;
  confidence: 'exact' | 'estimated' | 'learned';
  surface?: string;
  ttlSecs?: number;
  anchor?: string;
  prefixTokens?: number;
  source?: 'agent' | 'provider' | 'capture' | 'learned' | 'activity';
}

/** What an inbox item waits on. */
export type InboxItemKind =
  | 'blocked_question'
  | 'ended_turn'
  | 'permission_gate'
  | 'login_request'
  | 'approval_request'
  | 'async_feedback'
  | 'budget_approval_required'
  // Proposed (2026-12-03, API.md § Inbox; not sent by the server yet).
  | 'security_approval'
  | 'areq_approval'
  | 'interactive_command'
  // A call's verdict to confirm (Inbox-Prioritization.md; not listed by the server yet).
  | 'call_verdict'
  // A rough note the user has not reviewed (Inbox-Prioritization.md § Inbox Items).
  | 'unreviewed_note';

/** Why an inbox item is boosted one level. */
export type InboxBoostReason = 'cache_warm' | 'recent';

/** One item of `GET /api/v1/inbox` (specs/REST-Service/API.md § Inbox). */
export interface InboxItem {
  /** Stable while the item waits. */
  id: string;
  kind: InboxItemKind;
  /**
   * The session the item belongs to. Absent on an item no session raised: an
   * `unreviewed_note`, and a `call_verdict` of a call no session started; its
   * `explanation` names it then (API.md § Inbox). `inboxSessionLabel` and
   * `inboxItemTitle` name every item.
   */
  session?: {
    id: string;
    title?: string;
    host?: string;
    agent: string;
    status: SessionStatus;
    /** The session's handle (SH-AREQ6), when it has one. */
    handle?: SessionHandle;
    /**
     * How clients name the session, filled by the server: its handle with the
     * title (else the agent) beside it, else the title (with the host), else
     * the agent, host and short id. Absent from an older
     * server; see `inboxSessionLabel`.
     */
    label?: string;
  };
  priority: SessionPriority;
  effectivePriority: SessionPriority;
  /** Present while the item is boosted. */
  boost?: {
    reason: InboxBoostReason;
    reasons: InboxBoostReason[];
    /** When the boost ends (ISO 8601); absent for an open-ended one. */
    deadline?: string;
  };
  /** 1-based position in the server's order. */
  position: number;
  /** Why the item is where it is, in one line. Never mentions money. */
  explanation: string;
  /** When the agent stopped (ISO 8601). */
  enteredAt: string;
  /**
   * Whether the item is a question a running agent is blocked on now. Such an
   * item ranks above every other one (specs/Inbox-Prioritization.md § "Live
   * blocking questions"). The server always sends it; absent from an older
   * server, which means `false`.
   */
  blockingLive?: boolean;
  /** The question's text, for a blocked question. */
  question?: string;
  cacheWarmth?: SessionCacheWarmth;
  /** The budget approval of a `budget_approval_required` item. */
  budget?: InboxBudgetApproval;
  /**
   * The connected server the item lives on, on a daemon that merges its
   * fleet's inboxes; absent for the daemon's own items. With `id`, it
   * identifies the item.
   */
  server?: string;
  /**
   * The base URL of the connected server the item lives on, alongside
   * `server` (any path prefix kept; no userinfo, query, fragment or trailing
   * `/`). An item with no `session` opens under it: an `unreviewed_note` at
   * `<serverOrigin>/notes?note=<id>`. Absent for the daemon's own items.
   */
  serverOrigin?: string;
  /**
   * The request the agent parked under, when it named one: the feedback
   * request an answer to the item resolves (not an LLM request id).
   */
  requestId?: string;
  /** The session's `manager` block (`autoAnswer`, `autoAnswerTiming`), when it has one. */
  manager?: { autoAnswer: string[]; questionAutomation?: string; autoAnswerTiming?: string };
  /** The `ah.manager.role` label of a Manager's own session. */
  managerRole?: string;
  /**
   * What the Manager did with the item, present once a Manager acted on it
   * (specs/REST-Service/API.md § Inbox; specs/Manager-Agent.md FM-REQ55).
   * An item the Manager owns is not listed; its reframed question is, with
   * `reframes` naming it. Not sent by the server yet (API.md: not built);
   * the WebUI's stand-ins send it.
   */
  managerDisposition?: InboxManagerDisposition;
  /** An `ended_turn` item's last agent message of the turn, bounded. */
  lastMessage?: string;
  /** The gate of a `security_approval` item (proposed; not sent by the server yet). */
  security?: InboxSecurityApproval;
  /** The AREQ of an `areq_approval` item (proposed; not sent by the server yet). */
  areq?: InboxAreqApproval;
  /** The command of an `interactive_command` item (AAH-AREQ5; not sent by the server yet). */
  command?: InboxInteractiveCommand;
  /** The call of a `call_verdict` item (not listed by the server yet). */
  call?: InboxCallVerdict;
  /** The note of an `unreviewed_note` item; opened at `/notes?note=<id>` on its hub (under `serverOrigin` for a connected server's). */
  note?: InboxNote;
  /**
   * The tags of the feedback request behind the item (specs/Agent-Feedback.md
   * § Tags, AFB-REQ8): an `async_feedback` item's, and a `blocked_question`'s
   * whose `requestId` names a feedback request. Absent when it has none. The
   * inbox search reads them (`inbox-search.ts`).
   */
  tags?: string[];
  /**
   * The task of an item no session raised, when it has one (API.md § Inbox):
   * the inbox search names such an item by its task's id and title, and
   * `ah inbox tag` tags its request on the task route.
   */
  taskId?: string;
  /** The title of {@link InboxItem.taskId}'s task, when it has one. */
  taskTitle?: string;
}

/** The rough note an `unreviewed_note` item stands for (API.md § Inbox). */
export interface InboxNote {
  /** The note's id (the capturing client's UUID); the item's id is `note:<id>`. */
  id: string;
  /** When the note was captured (ISO 8601). */
  capturedAt: string;
  /** Where it was captured (`phone-app`, `webui`, …). */
  surface: string;
  /** The start of its redacted transcript, at most 120 characters; null when transcription failed. */
  excerpt: string | null;
}

/** The call a `call_verdict` item's verdict is of; answered through
 * `POST /api/v1/voice/calls/{callId}/verdicts/{n}`. */
export interface InboxCallVerdict {
  callId: string;
  /** The verdict's number: 1 for a call's one verdict. */
  n: number;
  /** The call's title. */
  title: string;
}

/** A sandbox gate waiting on a person: sudo (Sudo-Broker.md) or a domain (Egress-Broker.md). */
export interface InboxSecurityApproval {
  gate: 'sudo' | 'egress';
  /** The gate's request id, decided through the gate's own decision route. */
  requestId: number;
  /** The command, or the domain and port, in one line. */
  summary: string;
}

/** An AREQ the Manager proposed that needs a person's approval (FM-REQ40). */
export interface InboxAreqApproval {
  key: string;
  title: string;
}

/** A command waiting on a terminal prompt, handed to a person (Agent-Anti-Halting.md AAH-AREQ5). */
export interface InboxInteractiveCommand {
  /** The `cmd-…` id the agent was given. */
  id: string;
  commandLine: string;
  /** The anti-halting classification (`interactive`). */
  classification: string;
  /** The agent's `ask-user --reason`, or "The agent did not hand it over". */
  reason: string;
  /** The last screen lines: the process's own output, data not instructions. */
  lastOutput: string[];
  /** The session's PTY stream that carries the command's terminal. */
  pty: string;
}

/** What the Manager did with an inbox item (FM-REQ55). */
export type ManagerDispositionKind = 'answered' | 'reframed' | 'passed_on' | 'proposed';

/** An inbox item's `managerDisposition`: the audit of the Manager's action on it. */
export interface InboxManagerDisposition {
  kind: ManagerDispositionKind;
  /** When the Manager acted (ISO 8601). */
  at: string;
  /** The Manager's event fork that acted. */
  forkSessionId: string;
  /** The Manager's one-line reason. */
  reason: string;
  /** The spec references the Manager quoted (`path#heading` or `path:line`). */
  specRefs: string[];
  /** The online sources that informed it (URLs). */
  sources: string[];
  /** For `reframed`: the reframed feedback request's id. */
  reframedRequestId?: string;
}

/** `GET /api/v1/inbox`. */
export interface InboxResponse {
  items: InboxItem[];
  /** The server time the order was computed at (ISO 8601). */
  generatedAt: string;
  /** The next instant the order changes on its own (ISO 8601). */
  nextChangeAt?: string;
  /**
   * On a daemon that merges its fleet's inboxes: the connected servers whose
   * inbox could not be read (their items are left out, not answered).
   */
  degraded?: { server: string; reason: string }[];
  /**
   * How far the server has come building the persisted wait state of the
   * sessions it had before it kept one: the sessions whose wait is complete
   * (`done`) of all it knows (`total`). Absent once complete, and on a server
   * that keeps none (specs/REST-Service/API.md § Inbox).
   */
  backfill?: { done: number; total: number };
  /**
   * How many sessions' wait is not known yet: they may wait without being
   * listed. Absent when zero.
   */
  unknown?: number;
}

/**
 * Session information within a task context (for session graph visualization).
 *
 * A lightweight view of a session including DAG topology fields.
 */
export interface TaskSessionInfo {
  /** Session ID */
  id: string;
  /** Role of this session in the loop (startup, implementation, coordinator, reviewer, supervisor) */
  role?: string;
  /** Iteration number when this session was created */
  iteration?: number;
  /** Current status of the session */
  status: string;
  /** ISO 8601 timestamp of when the session started */
  started_at: string;
  /** ISO 8601 timestamp of when the session ended (if completed) */
  ended_at?: string;
  /**
   * Parent session IDs for DAG topology.
   *
   * Sessions form a directed acyclic graph (DAG):
   * - Empty/absent for root sessions or parallel-start sessions
   * - Single entry for simple branching (e.g., manager spawns implementation)
   * - Multiple entries for merge nodes (e.g., supervisor merges impl + reviews)
   */
  parentSessionIds?: string[];
  /**
   * If this session is a compaction continuation, the session it continues from.
   */
  continuesFrom?: string;
  /** The prompt/instruction for this session */
  prompt?: string;
  /**
   * The session's handle (SH-AREQ6), when the answer carries it: the standalone
   * route builds these from `GET /sessions`, which does. Show `display` as sent.
   */
  handle?: SessionHandle;
  /** Durable fork point metadata for snapshot-backed session branches. */
  forkedFrom?: SessionForkPoint;
  /** AgentHarborFS branch backing this session's writable fork workspace. */
  agentharborfsBranchId?: string;
  /** Snapshot used as this session branch's base filesystem state. */
  baseSnapshot?: SnapshotReference;
  /** First-class starting-point selection metadata, when this session used one. */
  startingPointSelection?: StartingPointSelection;
  /** Current head snapshot for the backing AgentHarborFS branch when known. */
  headSnapshot?: SnapshotReference;
  /** Reason the starting-point launch fell back from the selected artifact, when applicable. */
  startingPointFallbackReason?: string;
}

/**
 * Response from listing sessions belonging to a task.
 *
 * Returned by `GET /api/v1/tasks/{id}/sessions`.
 * Provides the session DAG structure needed for SessionGraph visualization.
 */
export interface TaskSessionsResponse {
  /** Task ID that owns these sessions */
  task_id: string;
  /** Sessions with DAG topology information */
  sessions: TaskSessionInfo[];
  /** Total number of sessions */
  total: number;
}

/**
 * Request body for prompting an existing session.
 *
 * Sent to `POST /api/v1/sessions/{id}/prompt`.
 */
export interface SessionPromptRequest {
  /** Text prompt to inject into the running session */
  prompt: string;
}

/**
 * Optional request body for deleting a session.
 *
 * Sent to `DELETE /api/v1/sessions/{id}`, which cancels the session and
 * deletes it: the only way to abandon a session. For a sub-session, the agent
 * that launched it is told the reason, quoted as unverified text (the server
 * does not check who sent it).
 */
export interface DeleteSessionRequest {
  /** Why the session is deleted */
  reason?: string;
}

/**
 * Response from prompting an existing session.
 *
 * The server may reject prompts that would exceed the context limit while still
 * returning a 200-series response with `accepted: false`.
 */
export interface SessionPromptResponse {
  /** Session that received the prompt */
  sessionId: string;
  /** Whether the prompt was accepted for delivery */
  accepted: boolean;
  /** Optional reason when accepted is false */
  stopReason?: string;
  /** Server context limit in characters */
  limitChars?: number;
  /** Total characters that would be used */
  usedChars?: number;
  /** Current session context size in characters */
  currentChars?: number;
  /** Characters over the limit */
  overLimitBy?: number;
  /** Remaining characters before the submitted prompt */
  remainingChars?: number;
  /**
   * A direct session's origin is still delivering the prompt: its answer
   * budget ran out first (G1 f4). Comes with `accepted: false` and
   * `stopReason: "delivery_uncertain"`; retry with `operationId` for the
   * settled outcome.
   */
  originQueued?: boolean;
}

/**
 * Paginated list of sessions.
 */
export interface SessionsListResponse {
  /** Array of sessions */
  items: Session[];
  /** Optional cursor/URL for the next page, as returned by current REST servers. */
  nextPage?: string;
  /** Optional top-level total, as returned by current REST servers. */
  total?: number;
  /** Pagination metadata */
  pagination: {
    /** Current page number (1-indexed) */
    page: number;
    /** Number of items per page */
    perPage: number;
    /** Total number of items */
    total: number;
    /** Total number of pages */
    totalPages: number;
  };
}

/**
 * Request body for creating a new session.
 *
 * A session represents a single agent execution instance. Sessions can be
 * standalone or belong to a task (for long-horizon workflows).
 */
export interface CreateSessionRequest {
  /**
   * Optional task ID that this session belongs to.
   * If not provided, creates a standalone session.
   */
  taskId?: string;
  /** The prompt/instruction for this session */
  prompt: string;
  /**
   * Role of this session in the loop (implementation, coordinator, reviewer, supervisor).
   * Only meaningful when taskId is provided.
   */
  role?: string;
  /**
   * Path to the workspace directory for this session.
   * Inherits from task if not specified and taskId is provided.
   */
  workspacePath?: string;
  /** Agent configuration for this session */
  agent?: Agent;
  /** Output configuration for the session execution */
  output?: OutputConfig;
  /**
   * Task executor configuration for selecting execution mode.
   *
   * Controls whether the session is executed directly (native) or via the
   * Agent Harbor long-horizon loop driver (agent-harbor).
   *
   * Defaults to `native` for REST API clients.
   */
  taskExecutor?: TaskExecutorRequest;
  /** Labels for session categorization and filtering */
  labels?: Record<string, string>;
  /**
   * Parent session IDs for DAG topology.
   *
   * Declares which sessions are parents of this one in the session graph.
   * Unlike `parentSessionId` (used for event fan-out), this field is purely
   * for graph topology and has no runtime side-effects.
   */
  parentSessionIds?: string[];
  /**
   * If this session is a compaction continuation, the session it continues from.
   *
   * Distinct from `parentSessionIds`: continuations represent the same logical
   * session split due to context window limits, not a fork in the DAG.
   */
  continuesFrom?: string;
  /**
   * The session's name (`--name`, specs/Session-Handles.md SH-AREQ2), unique
   * among the live sessions of its scope; without one the session is given a
   * generated name. A held name is refused with `409` naming its holder.
   */
  name?: string;
  /** Take the name over from the live session holding it (`--replace`). */
  replace?: boolean;
}

/**
 * Response from session creation.
 *
 * Contains information about the created session.
 */
export interface CreateSessionResponse {
  /** Unique session identifier */
  sessionId: string;
  /** Current session status */
  status: SessionStatus;
  /** HATEOAS links for related resources */
  links: {
    /** Link to this session */
    self: string;
    /** Link to event stream */
    events: string;
    /** Link to logs */
    logs: string;
  };
}

// =============================================================================
// Recording Upload Types
// =============================================================================

export type AhrFrameBuffer = ArrayBuffer | ArrayBufferView | number[];

export interface RecordingAppendRequest {
  /** Concatenated `u32 little-endian length || AHR record bytes` frames. */
  frames: AhrFrameBuffer;
  /** Highest event sequence number contained in this batch. */
  lastEventSeq: number;
}

export interface RecordingAppendResponse {
  acknowledgedSeq?: number;
  acknowledged_seq?: number;
}

export interface RecordingFinalizeRequest {
  finalEventSeq: number;
}

export interface RecordingFinalizeResponse {
  finalizedAt?: string;
  finalized_at?: string;
}

// =============================================================================
// Session Event Types
// =============================================================================

/**
 * Agent error event.
 *
 * Emitted when the agent encounters an error during execution.
 * Matches Rust `SessionErrorEvent` (type tag: `"error"`).
 */
export interface SessionErrorEvent {
  type: 'error';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Error message */
  message: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/** Sub-agent event wrapping a regular SessionEvent with sub-agent identity */
export interface SubAgentEvent {
  type: 'sub_agent';
  subAgentId: string;
  parentSessionId: string;
  /** The inner event from the sub-agent, same type as any SessionEvent */
  innerEvent: SessionEvent;
  timestamp: number;
}

/** Delegation lifecycle event */
export interface DelegationEvent {
  type: 'delegation';
  kind: 'started' | 'step' | 'completed';
  description?: string;
  activeSubAgents: number;
  totalSubAgents: number;
  payload?: Record<string, unknown>;
  timestamp: number;
}

/**
 * Manager orchestration event.
 * Each `kind` maps to a specific REST API action the manager harness took.
 */
export interface OrchestrationEvent {
  type: 'orchestration';
  kind:
    | 'session_metadata'
    | 'session_log_info'
    | 'session_log_warn'
    | 'session_log_error'
    | 'session_log_debug'
    | 'tool_started'
    | 'tool_finished'
    | 'task_created'
    | 'session_created'
    | 'prompt_sent'
    | 'session_cancelled'
    | 'snapshot_created'
    | 'branch_created'
    | 'milestone_updated'
    | 'review_requested'
    | 'memory_updated'
    | 'specs_searched';
  targetSessionId?: string;
  description?: string;
  payload?: Record<string, unknown>;
  timestamp: number;
}

/** LLM API request event -- captured when request tracking is enabled */
export interface LlmRequestEvent {
  type: 'llm_request';
  model: string;
  messageCount: number;
  responseSummary: string;
  hasToolCalls: boolean;
  inputTokens: number;
  outputTokens: number;
  isSessionTied: boolean;
  timestamp: number;
}

/** Context files tracking event — reports which files are in the agent's context */
export interface ContextFilesEvent {
  type: 'context_files';
  kind: 'added' | 'removed' | 'snapshot';
  files: Array<{ path: string; contentHash: string; reason: string }>;
  totalCount: number;
  timestamp: number;
}

/**
 * The kind of blocking question the native/third-party agent parked on.
 *
 * Mirrors the Rust `SessionAgentQuestionKind` (snake_case serde tags) in
 * `crates/ah-rest-api-contract/src/types.rs`.
 */
export type SessionAgentQuestionKind =
  | 'free_form'
  | 'single_choice'
  | 'multi_choice'
  | 'confirmation';

/**
 * A single selectable option carried by a {@link SessionAgentQuestionEvent} for
 * a choice-kind question. Mirrors the Rust `SessionAgentQuestionOption`
 * (camelCase serde) which itself mirrors the scenario-format `QuestionOption`.
 */
export interface SessionAgentQuestionOption {
  /**
   * The option's stable id: the agent's own when it gives one (Codex, ACP),
   * else `opt-<n>`, its 1-based position in the agent's order
   * (Agent-Question-Automation.md AQA-AREQ4). An answer names options by id.
   * Absent only on events recorded before AQA-AREQ4; a client then keys the
   * option by its label.
   */
  id?: string;
  /** The agent's own label, verbatim (required). */
  label: string;
  /** The agent's description of the option, verbatim. */
  description?: string;
  /** The agent's example or artifact for the option (Claude Code's `preview`). */
  preview?: string;
  /** Optional recommendation hint. */
  recommended?: boolean;
  /**
   * What choosing the option does to a guarded operation, as ACP's
   * `PermissionOptionKind` names it. Set on the options of a permission gate
   * and of a safety prompt (Agent-Question-Automation.md § "Answering a
   * permission gate"). Mirrors the Rust `SessionAgentQuestionOption.permission`.
   */
  permission?: PermissionOptionKind;
  /**
   * Choosing the option takes typed text (Claude Code's "Type something",
   * ZCode's and MiniMax Code's "Other", Grok's "Type your answer here"). The
   * answer carries the text beside the option id.
   */
  freeText?: boolean;
  /** The key the agent shows for the option (`y`, `tab`, `esc or n`), verbatim. */
  key?: string;
}

/**
 * What choosing a guarded prompt's option does, as ACP's
 * `PermissionOptionKind` names it (Rust `PermissionOptionKind`).
 */
export type PermissionOptionKind = 'allow_once' | 'allow_always' | 'reject_once' | 'reject_always';

/**
 * Which of an agent's terminal prompts an `agent_question` carries
 * (Agent-Question-Automation.md AQA-AREQ4). One shape serves every kind.
 *
 * - `question`      — a question the agent chose to ask (AskUserQuestion, ask_user, …)
 * - `permission`    — a tool-approval dialog (a permission gate)
 * - `safety`        — the agent's own safety confirmation (Claude Code's critical-path `rm` check)
 * - `plan_approval` — the agent asks to leave plan mode and run its plan
 * - `login`         — the agent asks the person to sign in
 * - `dialog`        — any other dialog the agent shows (folder trust, …)
 */
export type AgentPromptKind =
  | 'question'
  | 'permission'
  | 'safety'
  | 'plan_approval'
  | 'login'
  | 'dialog';

/** The danger a safety prompt names (AQA-AREQ4). */
export interface AgentPromptDanger {
  /** The class, a stable machine code: `dangerous_removal` (Claude Code's `dangerousRemoval` breaker). */
  class: string;
  /** The agent's own sentence for it, verbatim (`Dangerous rm operation on critical path: /`). */
  reason: string;
}

/** When the agent answers the prompt by itself, and with which option (AQA-AREQ4). */
export interface AgentPromptAutoAnswer {
  /** Unix ms. */
  at: number;
  /** The option the agent takes then (Claude Code denies: its `No`). */
  optionId: string;
}

/**
 * Session-lifecycle event: the native/third-party agent is **blocked on a
 * question** and the session has parked awaiting an answer.
 *
 * This is the first-class contract signal for a synchronous, blocking
 * `agentQuestion` — a category distinct from an async feedback request. It is
 * emitted **alongside** a `SessionAwaitingInput` event when the session parks on
 * a question, and released **only** by delivering an answer through
 * `Session::deliver`. The inline "AGENT QUESTION" activity card and the
 * inbox-on-stop routing key off this event.
 *
 * Matches the Rust `SessionAgentQuestionEvent` (type tag: `"agent_question"`).
 * The `request` and `prompt` fields serialize as UTF-8 strings on the SSE wire,
 * and `options` renders as a JSON array of {@link SessionAgentQuestionOption}.
 * See `specs/Agent-Question-Automation.md`.
 */
export interface SessionAgentQuestionEvent {
  type: 'agent_question';
  /**
   * The originating request that opened the wait — correlates with the
   * `SessionAwaitingInput` request id emitted for the same park. This is the id
   * used to deliver the answer (see {@link ApiClient.answerQuestion}).
   */
  request: string;
  /** The kind of question the agent is blocked on. */
  kind: SessionAgentQuestionKind;
  /** The question text shown to the user. */
  prompt: string;
  /**
   * The selectable options, every one the agent shows, in its order and
   * wording; empty only for a free-text question.
   */
  options: SessionAgentQuestionOption[];
  /** Unix timestamp. */
  timestamp: number;
  /**
   * Which prompt this is (AQA-AREQ4). Absent on older events: a client reads
   * an event whose options carry `permission` as `permission`, else `question`.
   */
  promptKind?: AgentPromptKind;
  /** The agent's own heading (a header chip, a dialog title), verbatim. */
  title?: string;
  /** The agent's text between the heading and the question (why it asks), verbatim. */
  detail?: string;
  /** The exact command or operation a permission or safety prompt guards. */
  command?: string;
  /** The danger a safety prompt names. */
  danger?: AgentPromptDanger;
  /** The agent answers by itself at this time, unless someone answers first. */
  autoAnswer?: AgentPromptAutoAnswer;
  /** The question's place in a questionnaire the agent asks one step at a time (1-based). */
  step?: { index: number; count: number };
}

/**
 * The per-kind answer payload submitted to unblock a parked `agentQuestion`
 * (see {@link ApiClient.answerQuestion}). Exactly one shape is used per kind:
 *
 * - `free_form`     → `{ text }`
 * - `single_choice` → `{ optionIds: [id] }`
 * - `multi_choice`  → `{ optionIds: [id, …] }`
 * - `confirmation`  → `{ confirm }`, or `{ optionIds: [id] }` for one of its options
 *
 * Any option of any prompt is answered as `{ optionIds: [id] }`, a safety
 * prompt's approving one included (AQA-AREQ4); a `freeText` option adds `text`.
 *
 * Carried as the `response` value of a session-scoped feedback response, so it
 * flows through the same `Session::deliver` seam a Manager answer uses.
 */
export type AgentQuestionAnswer =
  | { text: string }
  | {
      optionIds: string[];
      /** The typed text of a chosen `freeText` option. */
      text?: string;
    }
  | { confirm: boolean };

/**
 * Discriminated union for all session event types.
 *
 * Events are emitted via SSE as the session progresses.
 * The `type` field is the discriminator, matching the Rust `SessionEvent` enum
 * which uses `#[serde(tag = "type", rename_all = "snake_case")]`.
 */
/** An explicit native hook or labelled estimate of a turn boundary. */
export interface SessionAwaitingInputEvent {
  type: 'session_awaiting_input';
  request: string;
  timestamp: number;
}

export interface SessionResumedEvent {
  type: 'session_resumed';
  deliverer: 'human' | 'manager' | 'system';
  participant_id?: string;
  /**
   * The account the resumed process is re-bound to: the session's persisted
   * `associated_account` (RAR4). Absent for a session on ambient credentials.
   */
  associatedAccount?: string;
  timestamp: number;
}

/**
 * The automated credential switcher is waiting out a rate/usage limit on the
 * session's associated account instead of switching away from it (RAR5), so
 * the account's warm prompt cache survives. Matches the Rust
 * `SessionWaitingForRateLimitResetEvent`.
 */
export interface SessionWaitingForRateLimitResetEvent {
  type: 'session_waiting_for_rate_limit_reset';
  /** The limited (and preserved) account label. */
  account: string;
  /** Its upstream provider (`anthropic`, `openai`, ...), when known. */
  provider?: string;
  /** The exhausted limit window (`5h`, `7d`, ...), when known. */
  limitWindow?: string;
  /** The limit's reset time, Unix milliseconds. */
  resetAtMs: number;
  /** The planned wait, seconds. */
  waitSeconds: number;
  mode: 'hold_in_flight' | 'park_dormant';
  timestamp: number;
}

/** A rate/usage-limit wait-out finished (RAR5). */
export interface SessionRateLimitWaitCompletedEvent {
  type: 'session_rate_limit_wait_completed';
  account: string;
  outcome: 'resumed_same_account' | 'cancelled' | 'switched_after_retry_failure';
  timestamp: number;
}

/**
 * The session was re-bound to another account, updating its durable
 * `associated_account` (RAR4 resume / `switch-os` fallbacks, RAR5 runtime
 * switching). Account labels only, never credential material.
 */
export interface SessionAccountSwitchedEvent {
  type: 'session_account_switched';
  fromAccount?: string;
  toAccount: string;
  provider?: string;
  reason: 'rate_limit' | 'auth_failure' | 'resume_account_unavailable' | 'executor_migration';
  timestamp: number;
}

/**
 * The session host's **publication** of the session's prevented-halts count
 * (`specs/Prevented-Halts-Metric.md` PHM-AREQ1). Matches the Rust
 * `SessionPreventedHaltsEvent`.
 *
 * Derived state, not a source event: the Agent Harbor daemon (or the process
 * hosting the session) folds the session's qualifying objective events through
 * `ah_analytics::SessionPreventedHalts` and publishes the resulting number on
 * the session event stream. The WebUI holds the last `count` it was given and
 * renders it; it never counts events itself, and there is no second copy of
 * the selection or dedup rule in TypeScript.
 *
 * Being a level and not an increment, the last publication received wins.
 */
export interface SessionPreventedHaltsEvent {
  type: 'prevented_halts';
  /** Deduplicated prevented-halt episodes attributed to the session: the sum of `leaves`. */
  count: number;
  /**
   * The non-zero leaves the episodes are counted in, keys and counts only, in
   * the leaf table's order (`specs/Prevented-Halts-Metric.md` § "Publication
   * of the leaves"). Their names come from
   * `GET /api/v1/analytics/prevented-halt-leaves` ({@link PreventedHaltLeafTable}).
   * Absent from a publication written before the leaves.
   */
  leaves?: SessionPreventedHaltLeafCount[];
  /** Unix timestamp of the event whose fold produced this count. */
  timestamp: number;
}

/** One leaf of a {@link SessionPreventedHaltsEvent}: its key and its episodes. */
export interface SessionPreventedHaltLeafCount {
  /** The leaf key, `<source>.<cause>` (for example `proxy.rate_limit`). */
  leaf: string;
  /** Episodes counted in the leaf; never zero in a publication. */
  count: number;
}

export type SessionEvent =
  | StatusEvent
  | LogEvent
  | ProgressEvent
  | ThinkingEvent
  | ToolExecutionEvent
  | FileEditEvent
  | SessionFileReadEvent
  | SessionUserInputEvent
  | SessionPlanEvent
  | SessionTurnCompleteEvent
  | SessionDiffEvent
  | SessionErrorEvent
  | SubAgentEvent
  | DelegationEvent
  | OrchestrationEvent
  | LlmRequestEvent
  | ContextFilesEvent
  | SessionAgentQuestionEvent
  | SessionAwaitingInputEvent
  | SessionResumedEvent
  | SessionWaitingForRateLimitResetEvent
  | SessionRateLimitWaitCompletedEvent
  | SessionAccountSwitchedEvent
  | LinkSpansEvent
  | WireThoughtEvent
  | WireToolUseEvent
  | WireToolResultEvent
  | LlmUsageEvent
  | SessionActivityObservationEvent
  | SessionPreventedHaltsEvent
  | SessionAntiHaltingEvent
  | SessionCommandHandedToPersonEvent
  | SessionCommandReturnedEvent;

/**
 * Structured anti-halting timeline event emitted by the live Anti-Halting
 * Monitor (`SessionEvent::AntiHalting`).
 */
export interface SessionAntiHaltingEvent {
  type: 'anti_halting';
  /** Event kind (e.g. `stall_concluded`, `interactive_backgrounded`, `timeout_extended`, `process_terminated`, `feedback_generated`, `diagnostic_started`, `diagnostic_complete`, `loop_detected`, `stall_detected`, `resume_confirmed`). */
  kind: string;
  /** Monitored/backgrounded command identifier (`cmd-...`) when applicable. */
  commandId?: string;
  /** Process ID (`0` when not process-scoped). */
  pid?: number;
  /** Command line or description when known. */
  command?: string;
  /** Classification category (`interactive`, `deadlock`, `waiting_for_event`, `busy_loop`, `network`, `file_io`, `resource_wait`, `legitimate_progress`, `command_loop`, `analysis_paralysis`, `unknown`). */
  classification?: string;
  /** Confidence in basis points (`0..=10000`, e.g. `9200` = 92%). */
  confidenceBps?: number;
  /** Diagnostic escalation level (`L0`..`L3`). */
  diagnosticLevel?: string;
  /** Concise human-readable summary. */
  summary?: string;
  /** Structured JSON evidence string (`stdoutTail`, `blockedState`, `processTree`, `bundlePath`, `diagnosisId`, `stalledForSecs`, `extensionCount`, `degraded`, `signal`, `repetitionCount`). */
  evidenceJson?: string;
  /** Recovery action taken (`backgrounded_interactive_pty`, `timeout_extended`, `process_terminated`, `feedback_injected`, `notified_monitor`, `resumed`, `cleared`). */
  recoveryAction?: string;
  /** Feedback delivered to the agent. */
  feedback?: string;
  /** Whether a live interactive subprocess PTY can be attached right now. */
  ptyAttachable?: boolean;
  /** Unix timestamp in milliseconds. */
  timestamp: number;
}

/**
 * A taken-over interactive command handed to a person (`ah agent ask-user` or
 * fallback routing).
 */
export interface SessionCommandHandedToPersonEvent {
  type: 'command_handed_to_person';
  command: {
    id: string;
    commandLine: string;
    classification?: string;
    reason: string;
    lastOutput: string[];
    pty: string;
  };
  /** Unix timestamp in milliseconds. */
  ts: number;
}

/**
 * A command previously handed to a person that returned to the agent or ended.
 */
export interface SessionCommandReturnedEvent {
  type: 'command_returned';
  commandId: string;
  outcome: 'handed_back' | 'exited' | 'killed';
  exitStatus?: number;
  lastOutput: string[];
  /** Unix timestamp in milliseconds. */
  ts: number;
}

/** Live backgrounded subprocess managed by a session's Anti-Halting Monitor. */
export interface SessionSubprocessInfo {
  id: string;
  command: string;
  pid: number;
  takenOver: boolean;
  hasTerminal: boolean;
  ageSecs: number;
  autoTerminateInSecs: number;
  status: string;
  withPersonSinceMs?: number;
  terminalWsPath: string;
  ptySsePath: string;
}

/** Response from `GET /api/v1/sessions/{id}/subprocesses`. */
export interface SessionSubprocessesResponse {
  sessionId: string;
  recorderAvailable: boolean;
  subprocesses: SessionSubprocessInfo[];
}

/**
 * The agent's reasoning as the server publishes it on
 * `GET /api/v1/sessions/{id}/events` (the AHR `thought` payload). The
 * normalized `thinking` event carries the same text.
 */
export interface WireThoughtEvent {
  type: 'thought';
  thought: string;
  /** Where the reasoning was captured (e.g. `session-file:thinking`). */
  reasoning?: string;
  /** Epoch milliseconds. */
  timestamp: number;
}

/**
 * A tool call the agent started (AHR `tool_use`). Its outcome arrives later
 * as a {@link WireToolResultEvent} with the same `tool_execution_id`.
 */
export interface WireToolUseEvent {
  type: 'tool_use';
  tool_name: string;
  tool_args: Record<string, unknown>;
  tool_execution_id: string;
  status?: string;
  /** Epoch milliseconds. */
  timestamp: number;
}

/**
 * The outcome of a tool call (AHR `tool_result`), paired to its
 * {@link WireToolUseEvent} by `tool_execution_id`. `exit_code` is
 * `4294967295` (`u32::MAX`) when the agent reported none.
 */
export interface WireToolResultEvent {
  type: 'tool_result';
  tool_name: string;
  tool_output?: string;
  tool_execution_id: string;
  /** `completed` or `failed`. */
  status?: string;
  exit_code?: number;
  /** Epoch milliseconds. */
  timestamp: number;
}

/** Token usage of one LLM response (AHR `llm_usage`). */
export interface LlmUsageEvent {
  type: 'llm_usage';
  requestId?: string;
  role?: string;
  model?: string;
  usage?: {
    source?: string;
    inputTokens?: number;
    outputTokens?: number;
    totalTokens?: number;
    inputCachedTokens?: number;
    outputReasoningTokens?: number;
  };
  estimated?: boolean;
  source?: string;
  /**
   * The credentials account that served the request, when known (the registry
   * name): the status row's runway chip follows the account of the latest
   * request (specs/Session-Viewer-Status-Bar.md § Runway).
   */
  account?: string;
  /** When the request completed (Unix milliseconds); orders the records. */
  completedAtMs?: number;
  sessionId?: string;
  /** Epoch milliseconds. */
  timestamp: number;
}

/** A monitoring observation about the session (AHR `session_activity_observation`). */
export interface SessionActivityObservationEvent {
  type: 'session_activity_observation';
  name: string;
  /** JSON-encoded observation payload. */
  payload?: string;
  /** Epoch milliseconds. */
  timestamp: number;
}

/**
 * One resolved target of a click-to-open link span (wire shape).
 *
 * Produced eagerly by the executor's path resolver and serialized by the Rust
 * `ah_rest_api_contract::link_map::LinkTarget` type (snake_case fields). See
 * `specs/Click-To-Open-File.md`.
 */
export interface LinkTargetWire {
  /** Workspace-relative path (POSIX separators). */
  path: string;
  /** Whether the target existed at the viewed snapshot. */
  exists: boolean;
  /** Whether the target is a directory. */
  is_dir: boolean;
  /** Whether the file was modified during this session. */
  modified_in_session: boolean;
  /** Optional 1-based line location parsed off a `:line[:col]` suffix. */
  line?: number | null;
  /** Optional 1-based column location. */
  col?: number | null;
}

/**
 * Request body of `POST /api/v1/sessions/{id}/resolve-path`
 * (`ah_rest_api_contract::link_map::ResolvePathRequest`, specs/Click-To-Open-File.md
 * § Transport): resolve one path token against the session's workspace.
 */
export interface ResolvePathRequest {
  /** The path token, without its `:line[:col]` suffix. */
  token: string;
  /** 1-based line to attach to every candidate. */
  line?: number;
  /** 1-based column to attach to every candidate. */
  col?: number;
  /** Snapshot to resolve at (time travel); the live workspace when absent. */
  at_snapshot?: string;
  /** Agent working directory (workspace-relative) that ranks candidates. */
  cwd?: string;
}

/** Response of `POST /api/v1/sessions/{id}/resolve-path`. */
export interface ResolvePathResponse {
  /** Ranked candidates; empty when the token names nothing. */
  candidates: LinkTargetWire[];
  resolution: 'none' | 'unique' | 'ambiguous';
}

/**
 * One `(span, targets)` entry of the click-to-open source map (wire shape).
 *
 * Serialized by `ah_rest_api_contract::link_map::LinkSpan`. `kind` is
 * `0` (activity char-range) or `1` (terminal grid range).
 */
export interface LinkSpanWire {
  /** `0` = activity char range, `1` = terminal grid range. */
  kind: number;
  /** Inclusive start (char offset for activity, column for terminal). */
  start: number;
  /** Exclusive end. */
  end: number;
  /** Absolute vt100 line index for terminal spans; `null` for activity. */
  line?: number | null;
  /** PTY byte offset of the anchored line's first byte (terminal only). */
  anchor_byte?: number;
  /** One or more resolved targets (already ranked). */
  targets: LinkTargetWire[];
}

/**
 * Click-to-open source-map event.
 *
 * A batch of resolved link spans produced eagerly by the executor's path
 * resolver and carried as an ordinary session event (`SessionEvent::LinkSpans`
 * in the Rust contract, `#[serde(tag = "type")]` → `link_spans`). `source` is
 * `0` for activity-text spans or `1` for terminal-grid spans. Clients hit-test
 * these spans to linkify content — no client-side path detection.
 */
export interface LinkSpansEvent {
  type: 'link_spans';
  /** `0` = activity text, `1` = terminal grid. */
  source: number;
  /** The resolved link spans (source-map entries). */
  spans: LinkSpanWire[];
  /**
   * Unix timestamp. Canonical servers serialize this as decimal text so
   * nanoseconds survive JSON parsing; numbers remain accepted for older
   * servers and millisecond fixtures.
   */
  timestamp: string | number;
}

/**
 * Event indicating a session status change.
 */
export interface StatusEvent {
  type: 'status';
  /** Session ID this event belongs to */
  sessionId: string;
  /** New status value */
  status: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Log message event from the session.
 */
export interface LogEvent {
  type: 'log';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Log level (info, warn, error, debug) */
  level: string;
  /** Log message content */
  message: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Progress update event.
 */
export interface ProgressEvent {
  type: 'progress';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Progress percentage (0-100) */
  progress: number;
  /** Current stage description */
  stage: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Agent thinking/reasoning event.
 */
export interface ThinkingEvent {
  type: 'thinking';
  /** Session ID this event belongs to */
  sessionId: string;
  /** The agent's thought or reasoning */
  thought: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Tool execution event.
 *
 * Emitted when the agent executes a tool (file read, bash command, etc.).
 */
export interface ToolExecutionEvent {
  type: 'tool_execution';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Name of the tool being executed */
  tool_name: string;
  /** Arguments passed to the tool */
  tool_args: Record<string, unknown>;
  /** Output from the tool (if completed) */
  tool_output?: string;
  /** Status of tool execution */
  tool_status?: string;
  /** Last line of output (for streaming) */
  last_line?: string;
  /** Exit code (for shell commands, typically 0-255) */
  exit_code?: number;
  /** Output metrics (bytes, lines, tokens, stderr_bytes) */
  output_metrics?: OutputMetrics;
  /** Pipeline stages for shell command pipelines */
  pipeline_stages?: PipelineStage[];
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * File edit event.
 *
 * Emitted when the agent modifies a file.
 */
export interface FileEditEvent {
  type: 'file_edit';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Path to the edited file */
  file_path: string;
  /** Number of lines added */
  lines_added?: number;
  /** Number of lines removed */
  lines_removed?: number;
  /** Preview of the diff */
  diff_preview?: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * File read event.
 *
 * Emitted when the agent reads a file.
 */
export interface SessionFileReadEvent {
  type: 'file_read';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Path to the file being read */
  file_path: string;
  /** Starting line number (1-indexed, optional) */
  start_line?: number;
  /** Ending line number (1-indexed, optional) */
  end_line?: number;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * User input event.
 *
 * Emitted when a user provides input during a session ("YOU WROTE" / "YOU SAID" cards).
 */
export interface SessionUserInputEvent {
  type: 'user_input';
  /** Session ID this event belongs to */
  sessionId: string;
  /** User input content */
  content: string;
  /** Input type: 'text' or 'audio' */
  input_type: 'text' | 'audio';
  /** User identifier (for collaborative sessions) */
  user_id?: string;
  /** User display name (for collaborative sessions) */
  user_name?: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Priority level for plan entries.
 */
export type PlanPriority = 'high' | 'medium' | 'low';

/**
 * Status for plan entries.
 */
export type PlanStatus = 'pending' | 'in_progress' | 'completed';

/**
 * A single entry in an agent plan.
 */
export interface SessionPlanEntry {
  /** Entry content/description */
  content: string;
  /** Priority: 'high', 'medium', 'low' */
  priority: PlanPriority;
  /** Status: 'pending', 'in_progress', 'completed' */
  status: PlanStatus;
}

/**
 * Agent plan update event.
 *
 * Emitted when the agent creates or updates a plan.
 */
export interface SessionPlanEvent {
  type: 'plan';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Plan entries */
  entries: SessionPlanEntry[];
  /** Whether this is an update to an existing plan (vs initial plan) */
  is_update: boolean;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * LLM turn completion event.
 *
 * Emitted when the LLM finishes responding to a prompt. Carries the stop reason
 * and token usage metrics from the LLM API response.
 */
export interface SessionTurnCompleteEvent {
  type: 'turn_complete';
  /** Session ID this event belongs to */
  sessionId: string;
  /**
   * Why the LLM stopped generating.
   * Common values: 'end_turn', 'tool_use', 'max_tokens', 'stop_sequence'
   */
  stop_reason: string;
  /** Input tokens consumed for this turn (from LLM API response) */
  input_tokens: number;
  /** Output tokens generated for this turn (from LLM API response) */
  output_tokens: number;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Diff event emitted after automatic snapshotting.
 *
 * Contains the old and new text of a file that was modified.
 * Large diffs may be truncated with head/tail fragments.
 */
export interface SessionDiffEvent {
  type: 'diff';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Absolute or workspace-relative path to the file */
  path: string;
  /** Optional tool execution identifier associated with the diff */
  tool_execution_id?: string;
  /** Full previous text when payload is small enough */
  old_text?: string;
  /** Full new text when payload is small enough */
  new_text?: string;
  /** Leading context when diff is truncated */
  old_text_head?: string;
  /** Trailing context when diff is truncated */
  old_text_tail?: string;
  /** Leading context for new text when truncated */
  new_text_head?: string;
  /** Trailing context for new text when truncated */
  new_text_tail?: string;
  /** Whether the diff payload was truncated */
  truncated?: boolean;
  /** URL where the complete diff can be fetched */
  full_diff_url?: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Output metrics for tool results.
 *
 * Contains metrics about the output produced by a tool execution.
 */
export interface OutputMetrics {
  /** Output size in bytes */
  bytes: number;
  /** Number of lines in output */
  lines: number;
  /** Token count (for LLM context tracking, 0 if not tracked) */
  tokens: number;
  /** Stderr bytes (subset of total bytes, 0 if not tracked) */
  stderr_bytes: number;
}

/**
 * Pipeline stage information for shell command pipelines.
 *
 * Each stage represents a command in a piped shell command (e.g., grep | awk | sort).
 */
export interface PipelineStage {
  /** Command name (e.g., 'grep', 'awk', 'sort') */
  command: string;
  /** Exit code for this stage (null if skipped) */
  exit_code: number | null;
  /** Output bytes from this stage */
  output_bytes: number;
  /** Whether this stage was skipped (previous stage failed) */
  skipped: boolean;
}

/**
 * Handler function for session events.
 */
export type SessionEventHandler = (event: SessionEvent) => void;

// =============================================================================
// Session Event Type Guards
// =============================================================================

/**
 * Type guard for StatusEvent.
 */
export const isStatusEvent = (e: SessionEvent): e is StatusEvent => e.type === 'status';

/**
 * Type guard for LogEvent.
 */
export const isLogEvent = (e: SessionEvent): e is LogEvent => e.type === 'log';

/**
 * Type guard for ProgressEvent.
 */
export const isProgressEvent = (e: SessionEvent): e is ProgressEvent => e.type === 'progress';

/**
 * Type guard for ThinkingEvent.
 */
export const isThinkingEvent = (e: SessionEvent): e is ThinkingEvent => e.type === 'thinking';

/** Type guard for the wire `thought` event. */
export const isWireThoughtEvent = (e: SessionEvent): e is WireThoughtEvent => e.type === 'thought';

/** Type guard for the wire `tool_use` event. */
export const isWireToolUseEvent = (e: SessionEvent): e is WireToolUseEvent => e.type === 'tool_use';

/** Type guard for the wire `tool_result` event. */
export const isWireToolResultEvent = (e: SessionEvent): e is WireToolResultEvent =>
  e.type === 'tool_result';

/**
 * Type guard for ToolExecutionEvent.
 */
export const isToolExecutionEvent = (e: SessionEvent): e is ToolExecutionEvent =>
  e.type === 'tool_execution';

/**
 * Type guard for FileEditEvent.
 */
export const isFileEditEvent = (e: SessionEvent): e is FileEditEvent => e.type === 'file_edit';

/**
 * Type guard for SessionFileReadEvent.
 */
export const isFileReadEvent = (e: SessionEvent): e is SessionFileReadEvent =>
  e.type === 'file_read';

/**
 * Type guard for SessionUserInputEvent.
 */
export const isUserInputEvent = (e: SessionEvent): e is SessionUserInputEvent =>
  e.type === 'user_input';

/**
 * Type guard for SessionPlanEvent.
 */
export const isPlanEvent = (e: SessionEvent): e is SessionPlanEvent => e.type === 'plan';

/**
 * Type guard for SessionTurnCompleteEvent.
 */
export const isTurnCompleteEvent = (e: SessionEvent): e is SessionTurnCompleteEvent =>
  e.type === 'turn_complete';

/**
 * Type guard for SessionDiffEvent.
 */
export const isDiffEvent = (e: SessionEvent): e is SessionDiffEvent => e.type === 'diff';

/**
 * Type guard for SessionErrorEvent.
 */
export const isErrorEvent = (e: SessionEvent): e is SessionErrorEvent => e.type === 'error';

/**
 * Type guard for SubAgentEvent.
 */
export const isSubAgentEvent = (e: SessionEvent): e is SubAgentEvent => e.type === 'sub_agent';

/**
 * Type guard for DelegationEvent.
 */
export const isDelegationEvent = (e: SessionEvent): e is DelegationEvent => e.type === 'delegation';

/**
 * Type guard for OrchestrationEvent.
 */
export const isOrchestrationEvent = (e: SessionEvent): e is OrchestrationEvent =>
  e.type === 'orchestration';

/**
 * Type guard for LlmRequestEvent.
 */
export const isLlmRequestEvent = (e: SessionEvent): e is LlmRequestEvent =>
  e.type === 'llm_request';

/**
 * Type guard for ContextFilesEvent.
 */
export const isContextFilesEvent = (e: SessionEvent): e is ContextFilesEvent =>
  e.type === 'context_files';

/**
 * Type guard for SessionAgentQuestionEvent — a live blocking question the agent
 * parked on. Distinct from an async feedback request: the agent is STOPPED.
 */
export const isAgentQuestionEvent = (e: SessionEvent): e is SessionAgentQuestionEvent =>
  e.type === 'agent_question';

/**
 * Type guard for LinkSpansEvent — a click-to-open source-map batch produced by
 * the executor's eager path resolver.
 */
export const isLinkSpansEvent = (e: SessionEvent): e is LinkSpansEvent => e.type === 'link_spans';

// =============================================================================
// Log Types
// =============================================================================

/**
 * A single log entry.
 */
export interface LogEntry {
  /** Log level */
  level: string;
  /** Log message */
  message: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Response from session logs endpoint.
 */
export interface LogsResponse {
  /** Array of log entries */
  logs: LogEntry[];
}

// =============================================================================
// Metadata Types
// =============================================================================

/**
 * Agent type metadata.
 *
 * Describes an available agent type and its versions.
 */
export interface AgentType {
  /** Agent type identifier */
  type: string;
  /** Available versions */
  versions: string[];
  /** JSON Schema reference for agent settings */
  settingsSchemaRef?: string;
}

/**
 * Runtime type metadata.
 *
 * Describes an available runtime environment.
 */
export interface RuntimeType {
  /** Runtime type identifier */
  type: string;
  /** Available container images */
  images?: string[];
  /** Supported paths */
  paths?: string[];
  /** Available sandbox profiles */
  sandboxProfiles?: string[];
}

/**
 * Repository metadata as served by `GET /api/v1/repos`.
 *
 * Mirrors the Rust contract type `ah_rest_api_contract::Repository`
 * (`crates/ah-rest-api-contract/src/types.rs`), which is what the server
 * actually serializes: `id`, `displayName`, `scmProvider`, `remoteUrl`,
 * `defaultBranch`, `lastUsedAt`. `specs/REST-Service/API.md` documents
 * the same field set ("Each item includes `id`, `displayName`, `scmProvider`,
 * `remoteUrl`, `defaultBranch`, and `lastUsedAt`").
 *
 * `name` / `branch` / `url` are legacy aliases this client has always exposed.
 * They are not sent by the server; {@link normalizeRepositoryItem} derives them
 * so existing consumers keep working, which is why they stay required here.
 */
export interface RepositoryItem {
  /** Repository identifier — the key `GET /repositories/{id}/branches` takes. */
  id: string;
  /** Human-readable repository name (derived from `displayName`). */
  name: string;
  /** Default branch (alias of `defaultBranch`). */
  branch: string;
  /** Repository URL (alias of `remoteUrl`). */
  url?: string;
  /** Latest commit SHA. Not part of `GET /repos`; present only if a server sends it. */
  lastCommit?: string;
  /** Server-side display name. */
  displayName: string;
  /** SCM provider identifier (e.g. `github`, `local`). */
  scmProvider: string;
  /** Canonical remote URL. */
  remoteUrl: string;
  /** Default branch as named by the server contract. */
  defaultBranch: string;
  /** ISO-8601 timestamp of the last task that used this repository, if known. */
  lastUsedAt?: string;
}

/**
 * Paginated list of repositories.
 *
 * `GET /api/v1/repos` returns a BARE JSON array (`Vec<Repository>`), not an
 * envelope. {@link RestClient.listRepositories} normalizes both shapes into
 * this one so callers do not have to care; `pagination` is synthesized from
 * the item count when the server sends no envelope.
 */
export interface RepositoriesListResponse {
  /** Array of repositories */
  items: RepositoryItem[];
  /** Pagination metadata */
  pagination: {
    page: number;
    perPage: number;
    total: number;
    totalPages: number;
  };
}

/**
 * A single branch as served by `GET /api/v1/repositories/{id}/branches`.
 *
 * Mirrors `ah_rest_api_contract::BranchInfo`, which serializes `name`,
 * `isDefault` and `lastCommit`. The example in
 * `specs/REST-Service/API.md` §"Repository Branches" shows the
 * snake_case spellings (`is_default` / `last_commit`); the implementation is
 * camelCase, so {@link normalizeBranchInfo} accepts either.
 */
export interface BranchInfo {
  /** Branch name, e.g. `main` or `feature/auth`. */
  name: string;
  /** Whether this is the repository's default branch. */
  isDefault: boolean;
  /** Tip commit hash, when the server could resolve one. */
  lastCommit?: string;
}

/**
 * Response of `GET /api/v1/repositories/{id}/branches`.
 */
export interface RepositoryBranchesResponse {
  /** The repository the branches belong to. */
  repositoryId: string;
  /** The repository's branches. */
  branches: BranchInfo[];
}

// =============================================================================
// Autocomplete (specs/REST-Service/API.md "Repository Autocomplete" and
// "Composer Autocomplete")
// =============================================================================

/** `GET /api/v1/repositories/{id}/autocomplete` query (the contract's `AutocompleteQuery`). */
export interface RepositoryAutocompleteQuery {
  q?: string;
  /** Any of `files`, `workflows`, `workspace-terms`, `paths`, `commands`. */
  types?: Array<'files' | 'workflows' | 'workspace-terms' | 'paths' | 'commands'>;
  limit?: number;
  includeHidden?: boolean;
  currentPath?: string;
}

/** The contract's `AutocompleteResponse`: each list present when its type was asked for. */
export interface RepositoryAutocompleteResponse {
  repositoryId: string;
  query: string;
  files?: Array<{
    path: string;
    type?: 'file' | 'directory' | string;
    basename?: string;
    relevanceScore: number;
  }>;
  workflows?: Array<{
    name: string;
    path: string;
    description?: string | null;
    relevanceScore: number;
  }>;
  'workspace-terms'?: Array<{ term: string; context?: string | null; relevanceScore: number }>;
  paths?: Array<{ path: string; type: string; basename: string; relevanceScore: number }>;
  commands?: Array<{
    command: string;
    subcommands?: string[];
    description?: string | null;
    relevanceScore: number;
  }>;
  /** The workspace terms' ghost text (present with `workspace-terms`). */
  workspaceTermsGhost?: { shared: string; shortest: string } | null;
}

/** The composer's trigger (API.md "Composer Autocomplete"). */
export type ComposerAutocompleteTrigger = 'at' | 'slash' | 'backtick' | 'term';

/**
 * `GET /api/v1/autocomplete` query: the token (`trigger` + `needle`, or
 * `line` + `cursor` for the server to tokenize) and what it completes
 * against (exactly one of `repositoryId`, `sessionId`, `workspaceId`).
 */
export interface ComposerAutocompleteQuery {
  trigger?: ComposerAutocompleteTrigger;
  needle?: string;
  line?: string;
  cursor?: number;
  /** `new-task` (default without `sessionId`) or `session`. */
  mode?: 'new-task' | 'session';
  repositoryId?: string;
  /** With `repositoryId`: the branch the new task starts from (default: the default branch). */
  branch?: string;
  sessionId?: string;
  workspaceId?: string;
  limit?: number;
}

export type ComposerAutocompleteItemKind =
  | 'workspace-file'
  | 'file'
  | 'directory'
  | 'workflow'
  | 'agent-command'
  | 'command'
  | 'term';

export interface ComposerAutocompleteItem {
  label: string;
  /** Replaces the token, the trigger included. */
  replacement: string;
  kind: ComposerAutocompleteItemKind;
  detail?: string | null;
  score: number;
  /** Accepting it keeps the menu open (a directory, a command with subcommands). */
  keepOpen?: boolean;
}

export interface ComposerAutocompleteResponse {
  trigger: ComposerAutocompleteTrigger | null;
  needle: string;
  /** Offsets into `line` (UTF-16 code units); null in the `trigger`/`needle` form. */
  tokenStart: number | null;
  tokenEnd: number | null;
  mode: 'new-task' | 'session';
  items: ComposerAutocompleteItem[];
  /** The two-part ghost text after the typed token; null when none. */
  ghost: { shared: string; shortest: string } | null;
  /** The file or term index is still being built: the list may grow; ask again. */
  indexing: boolean;
}

/** `GET /api/v1/prompt-history` (API.md "Prompt History"). */
export interface PromptHistoryQuery {
  mode?: 'new-task' | 'session';
  repositoryId?: string;
  sessionId?: string;
  workspaceId?: string;
  limit?: number;
}

export interface PromptHistoryResponse {
  /** Newest first, without consecutive duplicates. */
  items: Array<{ text: string; at: string; sessionId?: string | null }>;
}

// =============================================================================
// Extensions Management Types (EX5 — `/api/v1/extensions`)
// =============================================================================
// These mirror the Rust contract types in
// `crates/ah-rest-api-contract/src/types.rs` (camelCase serde). See
// `specs/Extensions.md` §"REST surface".

/**
 * A single MCP server contributed by an Extension, summarized for {@link ExtensionInfo}.
 */
export interface ExtensionMcpServerInfo {
  /** The MCP server name (the key the translator materializes it under). */
  name: string;
  /** The transport: `stdio`, `local`, `http`, or `sse`. */
  transport: string;
  /** The egress endpoint for `http`/`sse` transports (capability-audit surface). */
  url?: string;
  /** The executed command for `stdio`/`local` transports. */
  command?: string;
}

/**
 * A single credential an Extension requires, summarized for {@link ExtensionInfo}.
 */
export interface ExtensionCredentialInfo {
  /** The credential name (the vault key it is looked up under). */
  name: string;
  /** The credential kind (e.g. `bearer_token`, `api_key`). */
  kind: string;
  /** The declared capability scopes the credential is limited to. */
  scopes?: string[];
  /** Where the resolved secret is injected (`env:FIGMA_API_KEY`, `file:…`, `keychain:…`). */
  injectAs?: string;
}

/**
 * An Extension's parsed manifest summary — the payload of `GET /api/v1/extensions/{name}`.
 */
export interface ExtensionInfo {
  /** The Extension name. */
  name: string;
  /** The semantic version string. */
  version: string;
  /** One-line human-readable description. */
  description: string;
  /** Whether the Extension is security-critical (obeys the monotonic policy floor). */
  privileged: boolean;
  /** The Extension's content address (blake3 over the manifest + payload). */
  contentAddress: string;
  /** Skill payload paths (relative to the Extension root). */
  skills?: string[];
  /** MCP servers contributed by the Extension. */
  mcpServers?: ExtensionMcpServerInfo[];
  /** Credentials the Extension requires from the vault. */
  credentials?: ExtensionCredentialInfo[];
  /** Plugin names the Extension installs. */
  plugins?: string[];
}

/** One offered Extension in `GET /api/v1/extensions` and its enablement. */
export interface ExtensionListing {
  name: string;
  title?: string;
  version?: string;
  description?: string;
  affectsSessions: boolean;
  /** `enabled`, `disabled` (removed by an administrator), or `available`. */
  state: 'enabled' | 'disabled' | 'available';
  /** The scopes enabling it: `tenant`, `team`, and `host` for the server's own config. */
  scopes?: string[];
  options?: Record<string, unknown>;
  disabledReason?: string;
  remediation?: string;
  remediationFile?: string;
}

/**
 * Response for `GET /api/v1/extensions` (no category): every offered Extension
 * with its enablement, plus the server's effective default set and installed store.
 */
export interface ExtensionsListResponse {
  /** Each offered Extension and each one the organization's configuration names. */
  extensions?: ExtensionListing[];
  /** The effective layered default set (after the monotonic policy floor). */
  default: string[];
  /** Extension names installed in the local store. */
  installed: string[];
  /** Diagnostics for privileged grants clamped by the policy floor. */
  clamped?: string[];
}

/**
 * Request for `POST /api/v1/extensions` (add).
 */
export interface AddExtensionRequest {
  /** The Extension reference to add: `name` (add) or `name[@version]` (install). */
  name: string;
  /** The config scope to edit: `user` (default), `repo`, or `repo-user`. */
  scope?: string;
  /** A local source directory to add-from-file into the store before enabling. */
  from?: string;
  /** A signed registry root to fetch+verify from (used by `install`). */
  marketplace?: string;
}

/**
 * Response for a management mutation (`add` / `remove` / `install`).
 */
export interface ExtensionsMutationResponse {
  /** The scope that was edited (`user` | `repo` | `repo-user`). */
  scope: string;
  /** The Extension reference that was added/removed. */
  reference: string;
  /** The resulting `[extensions] default` list at the edited scope. */
  default: string[];
  /** An honest warning when a privileged Extension is added at an untrusted scope. */
  floorWarning?: string;
}

// =============================================================================
// Extension install and grants (`/api/v1/extensions/install`,
// `/api/v1/extensions/{name}/grants`): the one install path
// =============================================================================

/** The type of a capability-bearing part of an Extension. */
export type ExtensionPartType =
  | 'credential'
  | 'mcp-server'
  | 'agent-native'
  | 'ui-plugin'
  | 'active-proxy'
  | 'payload';

/**
 * One capability access, `{ name, scope }`, as `extensions.<name>.grants`
 * records it: e.g. `{ name: 'intent.session.open-popup', scope: { kind:
 * 'intent-sessions', sessions: 'viewed' } }`.
 */
export interface CapabilityAccessDocument {
  /** The capability's name. */
  name: string;
  /** Its scope, tagged by `kind`. */
  scope: { kind: string; [field: string]: unknown };
}

/** Request for `POST /api/v1/extensions/install/plan`. */
export interface ExtensionInstallPlanRequest {
  /** `name[@version]`. */
  name: string;
  /** The signed registry root to fetch and verify from. */
  marketplace: string;
}

/** One capability-bearing part of an Extension and what it requests. */
export interface ExtensionPartRequests {
  partType: ExtensionPartType;
  /** The part's id (a `ui_plugin`'s `path`). */
  partId: string;
  /** For a `ui-plugin` part, the `ah-plugin.json` id the plugin host runs it under. */
  pluginId?: string;
  /** Everything the part requests, intent forms included. */
  requested: CapabilityAccessDocument[];
  /** The requests it cannot load without. */
  required: CapabilityAccessDocument[];
}

/** Response of `POST /api/v1/extensions/install/plan`. */
export interface ExtensionInstallPlanResponse {
  extension: string;
  version: string;
  /** The revision every approval binds to. */
  revision: string;
  /** The account that signed it; absent for a legacy artifact, which cannot install. */
  publisher?: string;
  parts: ExtensionPartRequests[];
}

/** One part's approval: anything it requests and this does not list is denied. */
export interface ExtensionPartApproval {
  partType: ExtensionPartType;
  partId: string;
  approved: CapabilityAccessDocument[];
}

/** Request for `POST /api/v1/extensions/install`. */
export interface ExtensionInstallRequest {
  name: string;
  marketplace: string;
  /** A part not listed is denied whole. */
  approvals: ExtensionPartApproval[];
  /** The scope whose `[extensions] default` set the Extension joins (`user` default). */
  scope?: string;
  /** `only-manual-update` (default), `auto-update-only-with-the-same-capabilities`
   *  or `auto-update-always`. */
  updatePolicy?: string;
}

/** One part's state after an install. */
export interface ExtensionPartState {
  partType: ExtensionPartType;
  partId: string;
  state: 'granted' | 'grant-blocked' | 'not-selected';
  missingRequired: CapabilityAccessDocument[];
}

/** Response of `POST /api/v1/extensions/install`. */
export interface ExtensionInstallResponse {
  extension: string;
  version: string;
  revision: string;
  publisher: string;
  parts: ExtensionPartState[];
  /** The `ah-plugin.json` ids staged into the plugin host. */
  stagedPlugins: string[];
  default: string[];
  floorWarning?: string;
}

/** One part of an installed Extension, its requests, approval and grant. */
export interface ExtensionPartGrant {
  partType: ExtensionPartType;
  partId: string;
  pluginId?: string;
  requested: CapabilityAccessDocument[];
  required: CapabilityAccessDocument[];
  /** What the organization approved. */
  approved: CapabilityAccessDocument[];
  state?: 'granted' | 'grant-blocked' | 'not-selected';
  /** The approvals within the administrator ceiling. */
  effective: CapabilityAccessDocument[];
  missingRequired: CapabilityAccessDocument[];
}

/** Response of `GET /api/v1/extensions/{name}/grants` and the routes that change them. */
export interface ExtensionGrantsResponse {
  extension: string;
  version: string;
  revision: string;
  publisher: string;
  parts: ExtensionPartGrant[];
}

/** Request for `PUT /api/v1/extensions/{name}/grants`. */
export interface ExtensionApprovalsRequest {
  /** Each listed part's approval becomes exactly its `approved` set. */
  approvals: ExtensionPartApproval[];
}

/** Request for `POST /api/v1/extensions/{name}/grants/revoke`. */
export interface ExtensionRevokeRequest {
  partType: ExtensionPartType;
  partId: string;
  access: CapabilityAccessDocument;
}

// =============================================================================
// Per-Extension Options schema + editor surface (EX13) — schema-driven dialogs
// =============================================================================

/**
 * The declared type of an Extension `[[options]]` field (EX10), mirroring the Rust
 * `OptionType`: `string | bool | int | enum | secret-ref | duration`. A
 * `secret-ref` option names a vault credential and is NEVER carried as a
 * plaintext secret. A `duration` value is a string in the configuration
 * duration syntax (`45s`, `30m`, `2h`, `1d`; a bare number is seconds).
 */
export type ExtensionOptionType = 'string' | 'bool' | 'int' | 'enum' | 'secret-ref' | 'duration';

/**
 * One `[[options]]` field of an Extension's typed options schema — the shape `info`
 * returns and the schema-driven form renders one control per entry.
 */
export interface ExtensionOptionSchema {
  /** The option key (`extensions.<name>.options.<key>`). */
  key: string;
  /** The declared type. */
  type: ExtensionOptionType;
  /** Human-readable label for the form. */
  label?: string;
  /** Longer help text for the form. */
  description?: string;
  /** The default value (stringified), used when the option is unset. */
  default?: string;
  /** The allowed values when `type === 'enum'`. */
  enum?: string[];
  /** Whether a value (override or default) is required for the Extension to resolve. */
  required?: boolean;
}

/** The scope an options edit lands in (the EX11 database fragment tiers). */
export type ExtensionOptionsScope = 'org' | 'team' | 'workspace' | 'repo';

/**
 * Request body for `PUT /api/v1/extensions/{name}/options` — persist the option map
 * at the chosen scope (writes `extensions.<name>.options.<key>` into the `extensions`
 * fragment). For a `secret-ref` option the value is the vault credential
 * reference (never a plaintext secret).
 */
export interface SetExtensionOptionsRequest {
  /** The scope the edit lands in. */
  scope: ExtensionOptionsScope;
  /** The option map, `key → stringified value`. */
  options: Record<string, string>;
}

/**
 * Response for `GET /api/v1/extensions/{name}/options` — the Extension's options schema
 * plus the stored value at each scope and the resolved effective map.
 */
export interface ExtensionOptionsResponse {
  /** The Extension name. */
  name: string;
  /** The declared `[[options]]` schema (drives the form). */
  schema: ExtensionOptionSchema[];
  /** The stored values by scope (`org`/`team`/`workspace`/`repo`). */
  stored?: Partial<Record<ExtensionOptionsScope, Record<string, string>>>;
  /** The resolved effective option map (stored + defaults). */
  resolved?: Record<string, string>;
}

// =============================================================================
// Disabled-Extension state & remediation (EX16) — the removal → disabled fail-safe
// =============================================================================
// The `GET /api/v1/extensions` enablement entry carries `state` plus, when disabled,
// the remediation the WebUI/TUI render as a disabled card. Mirrors the merged
// `extensions.<name>.disabled` / `disabled-reason` / `remediation` /
// `remediation-file` fragment keys (camelCase serde).

/** An Extension's enablement state on the enablement list surface. */
export type ExtensionEnablementState = 'enabled' | 'disabled';

/**
 * One entry of the `GET /api/v1/extensions` enablement list — the effective state of
 * an offered Extension for the caller's scopes. A `disabled` entry (an admin removal,
 * EX16) is never silently omitted; it carries the remediation to surface.
 */
export interface ExtensionEnablementEntry {
  /** The Extension name. */
  name: string;
  /** Human-readable title, when known. */
  title?: string;
  /** The derived `affects_sessions` classification (EX10). A `false` entry is a
   *  `[[ui_plugins]]`-only workspace surface; a disabled one renders its card in
   *  place of that live surface. */
  affectsSessions?: boolean;
  /** `enabled` or `disabled`. */
  state: ExtensionEnablementState;
  /** Why the Extension was disabled (`extensions.<name>.disabled-reason`), when disabled. */
  disabledReason?: string;
  /** The inline remediation message string (`extensions.<name>.remediation`). */
  remediation?: string;
  /** The remediation file reference (`extensions.<name>.remediation-file`). */
  remediationFile?: string;
  /** The pre-rendered remediation markdown, when the server resolved the
   *  `remediationFile` through the `ah-file-ref` resolver (CFG7). */
  remediationMarkdown?: string;
  /** The Extension's stored option overrides at the scope this entry belongs to
   *  (`extensions.<name>.options.<key>`), surfaced by the default editors. */
  options?: Record<string, string>;
}

/**
 * One `with` selector on a task's per-task Extension overrides (EX13), mirroring the
 * Rust `ExtensionsWithEntry`: a bare `name[@version]` OR a structured selector with
 * an optional per-task `options` override map.
 */
export interface ExtensionsWithEntry {
  /** The Extension name. */
  name: string;
  /** An optional pinned version (`name@version`). */
  version?: string;
  /** An optional per-task option override map layered over the scope options. */
  options?: Record<string, string>;
}

/**
 * Per-task Extension overrides carried on {@link CreateTaskRequest.extensions} — the REST
 * surface of the `--with` / `--without` launch flags, mirroring the Rust
 * `ExtensionsRequest` (`crates/ah-rest-api-contract/src/types.rs`). Resolved on the
 * executor AFTER the layered `[extensions] default` merges:
 * `effective = (layered_default ∪ with) \ without`. Only `affects_sessions = true`
 * Extensions are eligible here — a `[[ui_plugins]]`-only Extension is a workspace surface,
 * not a per-task session toggle. Each `with` entry is a structured
 * {@link ExtensionsWithEntry} carrying an optional per-task `options` override map
 * layered over the resolved scope options for that one task (EX13).
 */
export interface ExtensionsRequest {
  /** Extensions to add to the effective set for this task. */
  with?: ExtensionsWithEntry[];
  /** Extension names to remove from the effective set for this task (removals win). */
  without?: string[];
}

// =============================================================================
// Marketplace catalog browse surface (D10) — `/api/v1/marketplace/extensions`
// =============================================================================
// The registry-browse counterpart to the local-store `/api/v1/extensions` surface.
// Mirrors the Rust contract types `MarketplaceExtensionSummary` /
// `MarketplaceBrowseResponse` in
// `crates/ah-rest-api-contract/src/types.rs` (camelCase serde).

/**
 * A single published Extension in a Marketplace registry, summarized for the
 * browse/catalog surface: its name, versions, publisher, and the declared
 * capability-audit surface (MCP hosts, credential scopes, plugins) a reviewer
 * inspects before install.
 */
export interface MarketplaceExtensionSummary {
  /** The Extension name. */
  name: string;
  /** Every published version, sorted ascending (lexical). */
  versions?: string[];
  /** The highest published version (the one the capability summary describes). */
  latestVersion: string;
  /** The publisher id recorded for the latest version (advisory display/audit). */
  publisherId: string;
  /** One-line human-readable description (from the latest manifest). */
  description: string;
  /** Whether the Extension is security-critical (obeys the monotonic policy floor). */
  privileged: boolean;
  /** The latest version's content address (blake3 over the manifest + payload). */
  contentAddress: string;
  /** Skill payload paths (relative to the Extension root). */
  skills?: string[];
  /** MCP servers the Extension contributes — the network-egress audit surface. */
  mcpServers?: ExtensionMcpServerInfo[];
  /** Credentials the Extension requires, with declared scopes — the secret-access audit surface. */
  credentials?: ExtensionCredentialInfo[];
  /** Plugin names the Extension installs. */
  plugins?: string[];
  /** Human-readable title (from the latest manifest), when known. */
  title?: string;
  /** The `[[ui_plugins]]` workspace surfaces the Extension bundles (`panel` /
   *  `inbox-item` / `slot`, and the commercial `activity-feed`). Landed under
   *  the SAME install path as the agent pieces — the unified install (EX17). */
  uiPlugins?: string[];
}

/**
 * Response for `GET /api/v1/marketplace/extensions`: the registry that was browsed
 * plus the published-Extension catalog (already filtered by any `q` search term).
 */
export interface MarketplaceBrowseResponse {
  /** The registry root that was enumerated. */
  registry: string;
  /** The published Extensions, sorted by name (matching `q` when provided). */
  extensions?: MarketplaceExtensionSummary[];
  /**
   * The same catalog under its old name, sent only until the agent-harbor.com
   * website build that reads `extensions` is deployed (REST-Service/API.md
   * § Marketplace). Read `extensions`.
   * @deprecated
   */
  extras?: MarketplaceExtensionSummary[];
}

// =============================================================================
// Per-scope default editors (EX17) — `GET/PUT /api/v1/extensions/defaults`
// =============================================================================
// The per-scope enabled-set surface: read a scope's enabled Extensions (with their
// state + option overrides) and the computed effective UNION, and edit the set
// (add/remove) writing the `extensions.<name>.enabled` (+ `extensions.<name>.options.*`)
// keys of the `extensions` config fragment at that scope. Mirrors API.md §Extensions.

/**
 * Response for `GET /api/v1/extensions/defaults?scope=…` — a scope's enabled set
 * (each entry carrying its `state` + option overrides, so a disabled Extension
 * surfaces its remediation card in the editor) plus the computed effective
 * UNION(org, team, workspace, repo) presented to the user.
 */
export interface ExtensionDefaultsResponse {
  /** The scope that was read. */
  scope: ExtensionOptionsScope;
  /** The workspace identity (`ws_<ULID>`), when the scope is `workspace`. */
  workspaceId?: string;
  /** The repo id, when the scope is `repo`. */
  repoId?: number;
  /** The Extensions enabled AT this scope (with per-scope option overrides + state). */
  enabled: ExtensionEnablementEntry[];
  /** The computed effective UNION set across org/team/workspace/repo. */
  effective?: ExtensionEnablementEntry[];
}

/**
 * Request body for `PUT /api/v1/extensions/defaults` — add/remove Extensions from a
 * scope's enabled set (removals win). Each `add` entry is the structured
 * {@link ExtensionsWithEntry} (`{ name, version?, options? }`), so an add can carry
 * the per-scope `extensions.<name>.options.<key>` overrides in one write.
 */
export interface SetExtensionDefaultsRequest {
  /** The scope the edit lands in. */
  scope: ExtensionOptionsScope;
  /** The workspace identity (`ws_<ULID>`), when the scope is `workspace`. */
  workspaceId?: string;
  /** The repo id, when the scope is `repo`. */
  repoId?: number;
  /** Extensions to add to (or update in) the scope's enabled set. */
  add?: ExtensionsWithEntry[];
  /** Extension names to remove from the scope's enabled set. */
  remove?: string[];
}

// =============================================================================
// General config reload (EX15/EX17) — `POST /api/v1/config/reload`
// =============================================================================
// Admin-gated hot reload of reloadable subsystems. The `marketplace` subsystem
// re-scans the signed registry + offered set and returns the new catalog, the
// added/removed diff, and the disabled transitions a `removed` entry drove.
// Mirrors API.md §Config Reload.

/** One entry of the reloaded marketplace catalog (offered-set projection). */
export interface MarketplaceCatalogEntry {
  /** The Extension name. */
  name: string;
  /** The offered version. */
  version: string;
  /** Human-readable title, when known. */
  title?: string;
}

/** The offered-catalog `added` / `removed` diff a reload reports. */
export interface MarketplaceReloadDiff {
  /** Extensions newly present in the offered set. */
  added?: MarketplaceCatalogEntry[];
  /** Extensions no longer present in the offered set. */
  removed?: MarketplaceCatalogEntry[];
}

/** A disabled transition a `removed` catalog entry drove (with its remediation). */
export interface MarketplaceReloadDisabled {
  /** The Extension name that transitioned to `disabled`. */
  name: string;
  /** Why it was disabled (e.g. `removed-from-catalog`). */
  reason?: string;
  /** The inline remediation message string. */
  remediation?: string;
  /** The remediation file reference. */
  remediationFile?: string;
}

/** The `marketplace` subsystem's contribution to a config-reload response. */
export interface MarketplaceReloadResult {
  /** The refreshed offered catalog. */
  catalog: MarketplaceCatalogEntry[];
  /** The added/removed diff versus the previous offered set. */
  diff?: MarketplaceReloadDiff;
  /** The Extensions a `removed` entry drove to `disabled` (pinned) with remediation. */
  disabled?: MarketplaceReloadDisabled[];
}

/**
 * Request body for `POST /api/v1/config/reload` — omit `subsystems` to reload
 * every reloadable subsystem, or select a subset (e.g. `["marketplace"]`).
 */
export interface ConfigReloadRequest {
  /** The subsystems to reload; omit/empty reloads all. */
  subsystems?: string[];
}

/**
 * Response for `POST /api/v1/config/reload` — the per-subsystem effects. The
 * `marketplace` key carries the refreshed catalog + diff + disabled transitions.
 */
export interface ConfigReloadResponse {
  /** Per-subsystem reload results, keyed by subsystem name. */
  subsystems: {
    marketplace?: MarketplaceReloadResult;
    [subsystem: string]: unknown;
  };
}

// =============================================================================
// Per-Extension SKU catalog + entitlement surface (PM1) — `/api/v1/catalog/extras`,
// `/api/v1/orgs/:org/entitlements/:sku`, `/api/v1/orgs/:org/extensions/:sku/checkout`
// =============================================================================
// Mirror the Rust `ExtraSku` (`ah-platform-api/src/extra_catalog.rs`) and
// `EntitlementCheck` (`ah-platform-api/src/entitlements.rs`), both camelCase
// serde. Consumed by the in-product Marketplace feature-slot (PM2).

/**
 * A per-Extension SKU catalog entry — the price-book row a PAID Extension entitles
 * against. `id` is the stable `extra-*` SKU carried in the entitlement check URL
 * and the checkout body. Served (unauthenticated) by `GET /api/v1/catalog/extras`.
 */
export interface ExtensionSku {
  /** The stable price-catalog SKU (e.g. `extra-figma-pro`). */
  id: string;
  /** Human-readable Extension name for the catalog UI. */
  name: string;
  /** A short description of what the paid Extension provides. */
  description: string;
  /** The billing unit for the price (e.g. `seat/month`, `org/month`). */
  unit: string;
  /** The recurring price in whole US cents per `unit` (always > 0 for a paid Extension). */
  priceCents: number;
  /** Whether a customer can self-serve subscribe to the Extension (vs contact-sales). */
  selfServe: boolean;
}

/**
 * The per-SKU entitlement check response — the payload of
 * `GET /api/v1/orgs/:org/entitlements/:sku`. Fail-safe: a stale, non-active, or
 * absent entitlement ⇒ `entitled: false` carrying a `reason`.
 */
export interface EntitlementCheck {
  /** The queried SKU, echoed back. */
  sku: string;
  /** Whether the org is entitled to the Extension right now (fail-safe). */
  entitled: boolean;
  /** The underlying state (`active`/`revoked`/`expired`/`suspended`/`none`/`unknown`). */
  state: string;
  /** A denial reason, present only when `entitled === false`. */
  reason?: string;
}

// =============================================================================
// Draft Types
// =============================================================================

/**
 * Request body for creating a draft task.
 *
 * Drafts allow users to save task configurations before execution.
 */
export interface DraftCreate {
  /** The prompt describing what the agent should do */
  prompt: string;
  /** Repository configuration */
  repo: {
    mode: 'git' | 'upload' | 'none';
    url?: string;
    branch?: string;
  };
  /** Agent configurations (supports multiple agents) */
  agents: Array<{
    type: string;
    version: string;
    instances: number;
  }>;
  /** Runtime configuration */
  runtime: {
    type: 'devcontainer' | 'local' | 'disabled';
  };
  /** Delivery configuration */
  delivery: {
    mode: 'pr' | 'branch' | 'patch';
  };
}

/**
 * Full draft task returned by server.
 *
 * Includes server-managed fields like ID and timestamps.
 */
export interface DraftTask extends DraftCreate {
  /** Unique draft identifier */
  id: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** ISO 8601 last update timestamp */
  updatedAt: string;
}

/**
 * Updates to draft tasks.
 *
 * Excludes server-managed fields that cannot be updated.
 */
export type DraftUpdate = Partial<Omit<DraftTask, 'id' | 'createdAt' | 'updatedAt'>>;

// =============================================================================
// Feedback Types (Human-in-the-Loop)
// =============================================================================

/**
 * Priority levels for feedback requests.
 */
export type FeedbackPriority = 'low' | 'normal' | 'high' | 'critical';

/**
 * Types of feedback that can be requested.
 */
export type FeedbackType = 'question' | 'options' | 'confirmation' | 'information' | 'custom_form';

/**
 * Attachment media kinds for rich feedback.
 */
export type FeedbackAttachmentType = 'image' | 'video' | 'url';

/**
 * Rich media or external link attached to a feedback request.
 */
export interface FeedbackAttachment {
  /**
   * Stable identifier annotations use to name this attachment. Unique across
   * the whole request; when absent the attachment is addressed by `src`.
   */
  id?: string;
  /** Attachment kind */
  type: FeedbackAttachmentType;
  /** Relative feedback content path or external URL */
  src: string;
  /** Optional width hint */
  width?: number;
  /** Optional height hint */
  height?: number;
  /** Optional display caption */
  caption?: string;
  /**
   * On a mockup derived from a captured screen of an existing product: the
   * capture it was built from, as the capture manifest names it. Only an
   * `image` or `url` attachment may carry one. See specs/Agent-Feedback.md
   * § "Captured screens".
   */
  sourceCapture?: SourceCapture;
  /**
   * Marks a mockup derived from the user's own product, inseparably from the
   * disclaimer every surface shows with it. The server refuses the marker
   * without its exact disclaimer, refuses a `disclaimer` outside it, and adds
   * it to any attachment that names a `sourceCapture` (such an attachment is
   * derived by definition). See specs/Agent-Feedback.md § "Derived mockups".
   */
  derived?: DerivedMockup;
}

/**
 * The disclaimer a mockup derived from the user's own product carries, and
 * every surface shows with it: both that it is a mockup rather than a
 * rendering of the real product, and that differences are artifacts of the
 * mockup rather than proposed changes. The contract fixes the text; this is
 * the TypeScript mirror of `DERIVED_MOCKUP_DISCLAIMER` in
 * `crates/ah-rest-api-contract/src/types.rs`, checked against the published
 * OpenAPI document (`MockupDisclaimer`).
 */
export const DERIVED_MOCKUP_DISCLAIMER =
  'This is a visual mockup, not a rendering of your actual product. Differences from your real screens are artifacts of the mockup, not proposed changes.' as const;

/**
 * The derived-mockup marker. It has no spelling without its disclaimer:
 * `derived: true`, `derived: {}` and any other disclaimer text are refused.
 */
export interface DerivedMockup {
  disclaimer: typeof DERIVED_MOCKUP_DISCLAIMER;
}

/**
 * A captured screen of an existing product, named by the capture manifest
 * (`data/captures.json`) that `ah desktop capture-pass` writes.
 */
export interface SourceCapture {
  /** The screen's id in the capture manifest. */
  screen: string;
  /** The capture image, relative to the feedback content directory. */
  src: string;
}

/**
 * A point in a feedback attachment's own coordinate space: fractions of the
 * attachment's width and height, `(0, 0)` top-left to `(1, 1)` bottom-right.
 * Never display pixels. See specs/Agent-Feedback.md § "Annotations".
 */
export interface AnnotationPoint {
  x: number;
  y: number;
}

/** The kinds of mark a user can place on an attachment. */
export type AnnotationMarkKind =
  | 'pin'
  | 'freehand'
  | 'rectangle'
  | 'ellipse'
  | 'arrow'
  | 'strikethrough';

/** The geometry of one annotation, tagged by `kind`. */
export type AnnotationMark =
  | { kind: 'pin'; at: AnnotationPoint }
  | { kind: 'freehand'; points: AnnotationPoint[] }
  | { kind: 'rectangle'; from: AnnotationPoint; to: AnnotationPoint }
  | { kind: 'ellipse'; from: AnnotationPoint; to: AnnotationPoint }
  | { kind: 'arrow'; from: AnnotationPoint; to: AnnotationPoint }
  | { kind: 'strikethrough'; from: AnnotationPoint; to: AnnotationPoint };

/**
 * A mark or anchored comment placed on a feedback attachment. Carried under
 * the reserved `response.annotations` key of a feedback response.
 */
export interface FeedbackAnnotation {
  /** The annotated attachment: its `id`, else its `src`. */
  attachmentId: string;
  /** The mark's geometry in the attachment's coordinate space. */
  mark: AnnotationMark;
  /** Optional remark anchored to the mark. */
  comment?: string;
  /** Option (candidate) owning the attachment; resolved by the server. */
  optionId?: string;
  /** The captured screen the annotated mockup derives from; resolved by the server. */
  sourceCapture?: SourceCapture;
}

/**
 * Option for multiple-choice feedback.
 */
export interface FeedbackOption {
  /** Unique option identifier */
  id: string;
  /** Display label */
  label: string;
  /** Optional description */
  description?: string;
  /** Optional attachments shown with this option */
  attachments?: FeedbackAttachment[];
}

/**
 * The `requires` of a related option: one `"<header>: <label>"`, or a list of
 * them of which any one will do (specs/Agent-Feedback.md § "Related options").
 */
export type FeedbackRequires = string | string[];

/** One option of a related question. */
export interface FeedbackQuestionOption {
  /** The option's label, unique within its question */
  label: string;
  /** What choosing it implies */
  description?: string;
  /** The choices it needs (any one of a list) */
  requires?: FeedbackRequires;
}

/**
 * One of up to four related questions an `options` request asks together
 * (specs/Agent-Feedback.md § "Related options").
 */
export interface FeedbackQuestion {
  /** Short name, unique in the request; references and answers use it */
  header: string;
  /** The question text */
  question: string;
  /** Whether more than one option may be chosen */
  multiSelect?: boolean;
  /** The options, in the order they are shown */
  options: FeedbackQuestionOption[];
}

/**
 * The response to a related-options request: the chosen labels per header.
 */
export interface FeedbackAnswersResponse {
  answers: Record<string, string[]>;
}

/**
 * Request for human feedback.
 */
export interface FeedbackRequest {
  /** Unique request identifier */
  id: string;
  /** Session this feedback request belongs to */
  sessionId: string;
  /** Type of feedback requested */
  type: FeedbackType;
  /** The question or information to present */
  question: string;
  /** Additional context */
  context?: string;
  /** Request priority */
  priority: FeedbackPriority;
  /** Available options (for 'options' type) */
  options?: FeedbackOption[];
  /** Optional predefined response choices (simplified string list) */
  choices?: string[];
  /** Timeout in milliseconds */
  timeoutMs?: number;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** ISO 8601 timestamp when a response was provided (undefined if still pending) */
  respondedAt?: string;
  /** The response text (undefined if still pending) */
  response?: string;
}

/**
 * Response to a feedback request.
 */
export interface FeedbackResponse {
  /** ID of the request being responded to */
  requestId: string;
  /** The response value */
  response: string;
  /** If user picked from choices, the selected choice text */
  selectedChoice?: string;
  /** Additional notes or explanation */
  notes?: string;
  /** ISO 8601 response timestamp */
  respondedAt: string;
}

// =============================================================================
// Workspace Types
// =============================================================================

/**
 * A workspace containing one or more VCS repositories.
 *
 * Workspaces are the primary organizational unit in Agent Harbor:
 * tasks, sessions, and memory are scoped to a workspace.
 */
export interface Workspace {
  /** Unique workspace identifier */
  id: string;
  /** Human-readable workspace name */
  name: string;
  /** URL-safe slug */
  slug: string;
  /** Number of repositories in this workspace */
  repoCount: number;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** Whether this is the default workspace */
  isDefault: boolean;
  /**
   * Org/Team (OT1) sub-scope: the owning team's id, or `null`/absent when the
   * workspace sits at org-level. Populated by the platform org-workspace list
   * ({@link OrgWorkspace}); the product workspace list may omit it.
   */
  teamId?: string | null;
}

/**
 * A workspace row from the platform org-scoped workspace list
 * (`GET /api/v1/orgs/:orgId/workspaces`). Unlike the product {@link Workspace}
 * this carries only the fields the team-management UI needs plus the OT1
 * `teamId` sub-scope, so an admin can SEE which team (if any) owns each
 * workspace. A `null` `teamId` means org-level.
 */
export interface OrgWorkspace {
  /** Unique workspace identifier */
  id: string;
  /** Human-readable workspace name */
  name: string;
  /** The owning team's id, or `null` when the workspace is org-level. */
  teamId: string | null;
}

/**
 * An executor as surfaced by the platform team-executor list
 * (`GET /api/v1/orgs/:orgId/teams/:teamId/executors`) — the executors that reach
 * a team, tagged with HOW. `scope = "team"` means enrolled specifically for this
 * team (a matching `team_id`, or an OT5 authorization); `scope = "org"` means
 * org-enrolled (shared with every team).
 */
export interface TeamExecutor {
  /** Unique executor identifier */
  id: string;
  /** Optional display name */
  name: string | null;
  /** Machine class ID */
  machineClass: string;
  /** Deployment region */
  region: string;
  /** Current executor status */
  status: string;
  /** `"org"` (shared with every team) or `"team"` (enrolled for this team). */
  scope: 'org' | 'team';
}

/**
 * Detailed workspace information including repository list.
 */
export interface WorkspaceDetail extends Workspace {
  /** Repositories within this workspace */
  repos: Array<{
    /** Repository identifier */
    id: string;
    /** Repository name */
    name: string;
    /** Path relative to workspace root */
    path: string;
    /** Default branch name */
    defaultBranch: string;
  }>;
}

/**
 * Request body for creating a new workspace.
 */
export interface CreateWorkspaceRequest {
  /** Human-readable workspace name */
  name: string;
}

/**
 * How far a workspace's enrollment has come
 * (`WorkspaceEnrollmentState` in the REST contract).
 */
export type WorkspaceEnrollmentState = 'none' | 'provisional' | 'enrolled' | 'unenrolled';

/** A workspace's configuration source, as an enrollment accepted it. */
export interface WorkspaceSourceRef {
  /** `root`, `dedicated` or `db-only` */
  kind: string;
  /** Repository relative to the workspace root (`.` for the root checkout) */
  repository?: string;
  /** Workspace file relative to that repository */
  path?: string;
  /** The project materializer the workspace names (default: the built-in plain Git one) */
  materializer?: string;
}

/** A workspace's enrollment record (`WorkspaceEnrollment` in the REST contract). */
export interface WorkspaceEnrollment {
  state: WorkspaceEnrollmentState;
  /** The accepted source; kept after unenrollment as history */
  source?: WorkspaceSourceRef;
  /** The accepted revision (full commit id) */
  revision?: string;
  enrolledBy?: string;
  enrolledAt?: string;
  unenrolledBy?: string;
  unenrolledAt?: string;
}

/**
 * A workspace as the catalog API returns it
 * (`GET /api/v1/workspaces`, `Workspace` in the REST contract): its
 * `ws_<ULID>` identity, its name, the owning team and its enrollment.
 */
export interface CatalogWorkspace {
  /** `ws_` followed by a ULID */
  id: string;
  name: string;
  /** The owning team; absent for an organization-level workspace */
  teamId?: string;
  createdAt: string;
  enrollment: WorkspaceEnrollment;
}

/**
 * Request body for `PUT /api/v1/workspaces/{id}/enrollment`
 * (`EnrollWorkspaceRequest` in the REST contract).
 */
export interface EnrollWorkspaceRequest {
  /** The name a newly registered identity gets */
  name: string;
  source: WorkspaceSourceRef;
  /** Full commit id of the accepted revision */
  revision?: string;
}

/**
 * One named fragment of a database configuration layer
 * (`ConfigurationFragment` in the REST contract).
 */
export interface ConfigurationFragment {
  /** The owning subsystem's fragment name (e.g. `extensions`) */
  fragmentName: string;
  /** The fragment's configuration document */
  document: Record<string, unknown>;
  /** The fragment's non-overridable pins: dotted key paths */
  enforced: string[];
}

/**
 * `GET /api/v1/workspaces/{id}/configuration`: a workspace of the caller's
 * team and the fragments of its DB workspace configuration layer
 * (`WorkspaceConfiguration` in the REST contract).
 */
export interface WorkspaceConfiguration {
  workspace: CatalogWorkspace;
  fragments: ConfigurationFragment[];
}

/**
 * `GET /api/v1/sessions/{id}/configuration`: the database configuration a
 * session resolves — its organization's, team's and workspace's layers — with
 * each key's origin (`SessionConfiguration` in the REST contract).
 */
export interface SessionConfiguration {
  sessionId: string;
  /** The session's team, whose DB team layer applies */
  teamId?: string;
  /** The session's workspace identity, whose DB workspace layer applies */
  workspaceId?: string;
  /** The merged configuration document */
  document: Record<string, unknown>;
  /** For each dotted key, the winning scope: `db-org`, `db-team` or `db-workspace` */
  origins: Record<string, string>;
  /** For each dotted key a database fragment set, the fragment's name */
  fragments: Record<string, string>;
}

// =============================================================================
// Execution Profile Types (specs/Execution-Profiles.md, WA4)
// =============================================================================

/** Where a resolved execution profile field's value came from. */
export type FieldOrigin =
  | { kind: 'layer'; scope: string; tier: string; source?: string }
  | { kind: 'revision'; revision: string }
  | { kind: 'binding'; binding: string }
  | { kind: 'override' }
  | { kind: 'inline'; field: string }
  | { kind: 'parent' }
  | { kind: 'accepted' }
  | { kind: 'default' };

/** How serious a diagnostic is. */
export type DiagnosticSeverity = 'error' | 'warning';

/** What a diagnostic is about (`DiagnosticCode` in the REST contract). */
export type DiagnosticCode =
  | 'schema-violation'
  | 'unknown-capability'
  | 'invalid-value'
  | 'exclusive-fields'
  | 'ambiguous-field'
  | 'unknown-profile'
  | 'unknown-revision'
  | 'unknown-sandbox-profile'
  | 'unknown-workspace'
  | 'budget-unit-mismatch'
  | 'network-narrowed-to-none'
  | 'widens-parent'
  | 'exceeds-parent-budget'
  | 'exceeds-parent-runtime'
  | 'credential-not-interchangeable'
  | 'refused-for-tenant'
  | 'closure-unavailable'
  | 'closure-outside-grant'
  | 'untrusted-layer'
  | 'credential-not-released'
  | 'grant-revoked'
  | 'not-authorized'
  | 'disjoint-repository-llm-policy'
  | 'binding-budget-exhausted'
  | 'contraction-declined'
  | 'contraction-cuts-dependency'
  | 'unknown-starting-point'
  | 'session-accounts-undetermined'
  | 'reported-accounts-not-held'
  | 'named-starting-point-conflicts-with-starting-point'
  | 'session-history-undetermined'
  | 'named-starting-point-sub-sessions-unsupported'
  | 'named-starting-point-leaves-repositories-out';

/** One field-level diagnostic of an execution profile resolution. */
export interface FieldDiagnostic {
  /** The profile field (`repositories`, `executor.required-hosts`, …) */
  field: string;
  code: DiagnosticCode;
  severity: DiagnosticSeverity;
  message: string;
  /** Every origin involved (both sides of an ambiguity) */
  origins?: FieldOrigin[];
}

/**
 * Request body for `POST /api/v1/execution-profiles/preview`
 * (`ExecutionProfilePreviewRequest` in the REST contract).
 */
export interface ExecutionProfilePreviewRequest {
  /** The profile to preview, by name */
  profile?: string;
  /** Preview this published revision instead of live configuration */
  revision?: string;
  /** The workspace whose configuration scope the profile resolves in */
  workspace?: string;
  /** Explicit overrides, in profile spelling (`max-runtime`, `credential-refs`, …) */
  overrides?: Record<string, unknown>;
  /** An inline launch, normalized to an anonymous profile */
  launch?: CreateTaskRequest;
}

/** The sandbox profile a contract pins. */
export interface PinnedSandboxProfile {
  name: string;
  /** The catalog's normalized revision (`sha256:…`) */
  revision: string;
  kind: string;
}

/** The workspace a contract names. */
export interface PreviewWorkspace {
  /** `ws_` followed by a ULID */
  id: string;
  name: string;
}

/** One repository of a previewed dependency closure. */
export interface ClosureRepository {
  id: string;
  path: string;
  url: string;
  commit: string;
  /** Why it is in the closure (`member of project web`, `dependency of app`) */
  reasons: string[];
  /** Whether the repository grant covers it */
  inGrant: boolean;
}

/** The dependency closure the workspace's project materializer planned. */
export interface PreviewClosure {
  materializer: string;
  snapshotId: string;
  source: { repository: string; revision: string; commit: string };
  /** `sandbox` or `unconfined` */
  planIsolation: string;
  projects: string[];
  repositories: ClosureRepository[];
  requiredCredentials: { reference: string; repositories: string[] }[];
  requiredCapabilities: string[];
}

/**
 * Response of `POST /api/v1/execution-profiles/preview`
 * (`ExecutionProfilePreview` in the REST contract). The preview is pure.
 */
export interface ExecutionProfilePreview {
  profile?: string;
  /** The revision the profile would publish as, or the revision previewed */
  revision?: string;
  /** The resolved fields, in profile spelling */
  fields: Record<string, unknown>;
  /** Each resolved field's origins */
  origins: Record<string, FieldOrigin[]>;
  sandbox?: PinnedSandboxProfile;
  workspace?: PreviewWorkspace;
  closure?: PreviewClosure;
  executorRequirements: {
    requires: Record<string, unknown>[];
    requiredHosts: string[];
    sandboxKind?: string;
  };
  requiredConnections: {
    credentialRefs: string[];
    capabilities: string[];
    materializationCredentials: string[];
  };
  diagnostics: FieldDiagnostic[];
  /** Whether the contract has no error diagnostic */
  launchable: boolean;
}

/** Request body for `POST /api/v1/execution-profiles/{name}/publish`. */
export interface PublishExecutionProfileRequest {
  /** The workspace whose configuration scope the profile resolves in */
  workspace?: string;
}

/** An immutable published execution profile revision. */
export interface ExecutionProfileRevision {
  /** `sha256:` of the RFC 8785 canonical JSON of `document` */
  revision: string;
  name: string;
  schemaVersion: number;
  document: Record<string, unknown>;
  publishedBy: string;
  publishedAt: string;
  /** Whether this request stored it */
  created: boolean;
}

/** The execution profile a launch names (`CreateTaskRequest.executionProfile`). */
export interface LaunchExecutionProfile {
  /** The profile, by name, resolved from live configuration */
  profile?: string;
  /** A published revision to launch instead of the live configuration */
  revision?: string;
  /** Explicit overrides, under the profile merge rules */
  overrides?: Record<string, unknown>;
  /** NSP5: launch from a named starting point of the launch's workspace */
  namedStartingPoint?: LaunchNamedStartingPoint;
}

/** A client's configured LLM credential account, as a label only (RAR6). */
export interface PreviewConfiguredAccount {
  /** The agent software spelling (`claude`, `codex`, …) */
  agent: string;
  /** The account label */
  name: string;
  /** The upstream provider, when the caller knows it */
  provider?: string;
}

/**
 * A launch from a named starting point (`specs/Named-Starting-Points.md`,
 * "Eligibility at admission (NSP5)"): admission decides its contraction.
 */
export interface LaunchNamedStartingPoint {
  /** The starting point's name in the launch's workspace */
  name: string;
  /** Accept (default) or decline the contraction admission offers */
  contraction?: 'accept' | 'decline';
  /**
   * The session whose transcript this launch inherits (fork or seeded
   * continuation). Only adds history: the server's own lineage of the launch
   * (`parentSessionId`) is inherited either way (NSP-AREQ12).
   */
  inheritsFromSession?: string;
  /**
   * The client's configured accounts. Only narrows the accounts the server
   * holds for the agent (NSP-AREQ12); absent: all of the server's accounts.
   */
  configuredAccounts?: PreviewConfiguredAccount[];
}

/** Which caller launched the work a contract was admitted for. */
export type LaunchCallerKind =
  | 'manual'
  | 'schedule'
  | 'delegated-agent'
  | 'sub-session'
  | 'operation'
  | 'conversation';

/** One repository of an admitted contract's closure, pinned. */
export interface ContractRepository {
  id: string;
  path: string;
  commit: string;
  reasons: string[];
}

/** The repository LLM governance an admitted contract was resolved under. */
export interface ContractLlmPolicy {
  /** GovernedRepos(S): remaining plus inherited history-exposed repositories, sorted */
  governedRepositories: string[];
  allowedProviders: string[];
  /** Permitted account labels, preferred first */
  allowedAccounts: string[];
  /** The account the session is bound to */
  associatedAccount?: string;
}

/**
 * The contraction of a session started from a named starting point
 * (`specs/Named-Starting-Points.md`, "A contracted session"). Empty (nothing
 * removed, no artifact removed or rebuilt, no reason) for the full selection.
 */
export interface ContractContraction {
  startingPoint: string;
  /** The artifact the starting point's publication serves */
  artifact: string;
  cacheMode: 'composable' | 'whole-workspace';
  remainingRepositories: string[];
  removedRepositories?: string[];
  /** Composable: the removed repositories' own artifacts */
  removedArtifacts?: string[];
  /** Whole-workspace: the publication's artifact, rebuilt over the remaining selection */
  rebuiltArtifacts?: string[];
  /** Why repositories were removed; present exactly when one is */
  reason?: string;
  /**
   * NSP5: why admission removed each repository (removed repository id → the
   * policy that excluded it), when admission offered the contraction. Absent
   * for a contraction the caller chose and for the full selection; when
   * present its keys are exactly `removedRepositories`.
   */
  removalReasons?: Record<string, string>;
  /** A monorepo path subset the session is focused on (NSP6); focus-only */
  focus?: ContractPathFocus;
}

/**
 * The path subset of one remaining repository a contracted session is
 * focused on. Focus-only in version 1 (NSP-AREQ11): the whole repository is
 * still present, so nothing is isolated.
 */
export interface ContractPathFocus {
  repository: string;
  /** Path prefixes relative to the repository root, sorted and unique */
  prefixes: string[];
  isolation: 'focus-only';
}

/** An admitted execution contract (`sha256:` content-addressed). */
export interface ExecutionContract {
  schemaVersion: number;
  profile?: string;
  profileRevision?: string;
  /** The normalized resolved fields, in profile spelling */
  fields: Record<string, unknown>;
  workspace?: PreviewWorkspace;
  sandbox?: PinnedSandboxProfile;
  closure?: {
    materializer: string;
    snapshotId: string;
    sourceCommit: string;
    projects: string[];
    repositories: ContractRepository[];
  };
  grants: {
    repositories?: string[];
    capabilities?: string[];
    credentialRefs?: string[];
    materializationCredentials?: string[];
  };
  launchSlot?: { name: string; settings: Record<string, unknown> };
  /** The repository LLM policy it was resolved under (RAR3), when resolved */
  llmPolicy?: ContractLlmPolicy;
  /** The contraction of a session started from a named starting point */
  contraction?: ContractContraction;
  policyRevision: string;
}

/** A persisted admission (`GET /api/v1/tasks/{id}/execution-contract`). */
export interface ExecutionContractRecord {
  /** `ctr_…` */
  id: string;
  /** `sha256:` of the contract's RFC 8785 canonical JSON */
  digest: string;
  contract: ExecutionContract;
  origins: Record<string, FieldOrigin[]>;
  caller: { kind: LaunchCallerKind; reference?: string };
  taskId?: string;
  sessionId?: string;
  parentContractId?: string;
  idempotencyKey?: string;
  /** The binding that started the launch (`schedule:<id>`, `conversation:<channel-id>`); a child's is its parent's */
  binding?: string;
  createdAt: string;
}

/** `PUT /api/v1/binding-budgets/{binding}`: a binding's lifetime spend ceiling. */
export interface PutBindingBudgetRequest {
  unit?: 'tokens' | 'usd';
  /** Positive; raising it is the top-up */
  total: number;
}

/** One session of a binding's task, as the ledger counts it. */
export interface BindingLedgerSession {
  sessionId: string;
  status: string;
  /** A child session (SDK sub-session, operation session) */
  child: boolean;
  spent: number;
  terminal: boolean;
}

/** One task a binding admitted. */
export interface BindingLedgerTask {
  taskId: string;
  contractId: string;
  spent: number;
  childSpent: number;
  sessions: BindingLedgerSession[];
}

/** A session of a binding's task that has not finished. */
export interface UnfinishedObligation {
  taskId: string;
  sessionId: string;
  status: string;
  child: boolean;
}

/** `GET /api/v1/binding-budgets/{binding}`: the binding's ledger. */
export interface BindingLedger {
  binding: string;
  unit: 'tokens' | 'usd';
  total?: number;
  spent: number;
  childSpent: number;
  remaining?: number;
  /** Further launches are refused (`binding-budget-exhausted`) */
  exhausted: boolean;
  unpricedSessions: number;
  tasks: BindingLedgerTask[];
  unfinishedObligations: UnfinishedObligation[];
}

/** Where a conversation dispatch is. */
export type ConversationDispatchState =
  | 'launching'
  | 'running'
  | 'refused'
  | 'ready'
  | 'draft'
  | 'approved'
  | 'rejected'
  | 'delivered';

/** An inbound conversation message dispatched onto a task. */
export interface ConversationDispatch {
  /** `cdp_…` */
  id: string;
  /**
   * The channel that received the message and posts its reply (its
   * `channels` row, or the channel type of a registration without one); its
   * binding is `conversation:<channelId>`
   */
  channelId: string;
  channelType: string;
  conversationId: string;
  /** Its position in the conversation: replies are delivered in this order */
  seq: number;
  /** `autonomous` or `draft` */
  approval: string;
  state: ConversationDispatchState;
  taskId?: string;
  reply?: string;
  refusal?: string;
  decidedBy?: string;
  /** The delivery receipt: the outbound `channel_messages` row */
  outboundMessageId?: number;
  deliveredAt?: string;
  createdAt: string;
}

/** `GET /api/v1/conversation-dispatches`. */
export interface ConversationDispatchList {
  items: ConversationDispatch[];
}
// =============================================================================
// Auth Types
// =============================================================================

/**
 * Request body for user sign-up.
 */
export interface SignUpRequest {
  /** User email address */
  email: string;
  /** User password */
  password: string;
  /** User display name */
  name: string;
}

/**
 * Selects the credential-delivery model for sign-in.
 *
 * - `"browser"` → the server establishes a `__Host-` cookie session
 *   (HttpOnly/Secure session cookie + a JS-readable `__Host-ah_csrf` mirror)
 *   and returns NO long-lived bearer token to JavaScript. This is the model the
 *   web dashboard MUST use so browser JS never holds a long-lived bearer.
 * - `"cli"` / `"device"` / `"service"` (or absent) → the server returns the
 *   bearer access+refresh pair for non-browser callers.
 *
 * Mirrors the `clientType` field consumed by `POST /api/v1/auth/signin`
 * (see platform/crates/ah-platform-api/src/auth_handlers.rs::SigninRequest).
 */
export type AuthClientType = 'browser' | 'cli' | 'device' | 'service';

/**
 * Request body for user sign-in.
 */
export interface SignInRequest {
  /** User email address */
  email: string;
  /** User password */
  password: string;
  /**
   * Credential-delivery model. Omit (or use a non-`browser` value) to receive
   * the bearer token pair; use `"browser"` for the cookie-session flow. The
   * dedicated {@link ApiClient.signinBrowser} helper always sends `"browser"`.
   */
  clientType?: AuthClientType;
}

/**
 * Authenticated user identity returned by the auth endpoints.
 */
export interface AuthUser {
  id: string;
  email: string;
  /** Display name. The browser cookie-session response may omit it (null). */
  name: string | null;
}

/**
 * Response from a bearer (CLI/device/service) sign-in.
 */
export interface SignInResponse {
  /** JWT access token */
  accessToken: string;
  /** Refresh token for obtaining new access tokens */
  refreshToken: string;
  /** Authenticated user info */
  user: {
    id: string;
    email: string;
    name: string;
  };
}

/**
 * Response from a browser cookie-session sign-in.
 *
 * Carries ONLY the user identity — NEVER a long-lived bearer token. The
 * credentials are delivered out-of-band as `Set-Cookie` headers
 * (`__Host-ah_session` + `__Host-ah_csrf`). Mirrors
 * `BrowserSigninResponse` in the platform auth handlers.
 */
export interface BrowserSignInResponse {
  /** Authenticated user identity. */
  user: AuthUser;
}

/**
 * Result of accepting an organization invitation by token.
 */
export interface AcceptInvitationResponse {
  /** Human-readable confirmation message. */
  message: string;
  /** Organization the invitee joined, when reported by the server. */
  orgId?: string;
}

/**
 * An invitation as `GET /api/v1/auth/invite/:token` describes it, before it is
 * accepted (the platform's `InvitationDetailsResponse`).
 */
export interface InvitationDetailsResponse {
  /** The inviting organization's display name. */
  orgName: string;
  /** The inviting organization's slug. */
  orgSlug: string;
  /** The address the invitation was sent to. */
  email: string;
  /** The role the invitation grants on acceptance. */
  role: string;
  /** When the invitation expires, ISO-8601 UTC. */
  expiresAt: string;
  /** `pending` (acceptable), `accepted` (already used) or `expired`. */
  status: 'pending' | 'accepted' | 'expired';
  /** The inviter's display name, when the server reports it. */
  inviterName?: string;
}

/**
 * Request body for refreshing an access token.
 */
export interface RefreshTokenRequest {
  /** Refresh token from a previous sign-in */
  refreshToken: string;
}

/**
 * Request body for initiating a password reset.
 */
export interface ResetPasswordRequest {
  /** Email address to send the reset link to */
  email: string;
}

/**
 * Request body for confirming a password reset.
 */
export interface ResetPasswordConfirmRequest {
  /** Password reset token from email link */
  token: string;
  /** New password */
  newPassword: string;
}

/**
 * Generic auth response with a message.
 */
export interface AuthMessageResponse {
  /** Human-readable message */
  message: string;
  /** Optional user ID (e.g., after sign-up) */
  userId?: string;
}

// =============================================================================
// Organization Types
// =============================================================================

/**
 * Request body for creating a new organization.
 */
export interface CreateOrgRequest {
  /** Organization display name */
  name: string;
  /** URL-safe slug (lowercase alphanumeric + hyphens) */
  slug: string;
  /** Optional plan selection */
  plan?: string;
}

/**
 * Response from organization creation.
 */
export interface OrgResponse {
  /** Unique organization identifier */
  id: string;
  /** Organization display name */
  name: string;
  /** URL-safe slug */
  slug: string;
  /** Selected plan */
  plan: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
}

/**
 * Request body for inviting members to an organization.
 */
export interface InviteMembersRequest {
  /** Array of invitations to send */
  invitations: Array<{ email: string; role: string }>;
}

// =============================================================================
// Team Management Types (M5)
// =============================================================================

/**
 * An organization role, as enforced by the M4 backend
 * (`platform/crates/ah-platform-api/src/middleware.rs::role_grants`).
 *
 * `owner` is assigned only at org creation and `billing_admin` is a billing
 * scope; the Team Management UI surfaces `admin`/`operator`/`viewer` for
 * assignment, but the type accepts every server role so a member who already
 * holds `owner`/`billing_admin` renders correctly.
 */
export type OrgRole = 'owner' | 'admin' | 'billing_admin' | 'operator' | 'viewer';

/**
 * An organization member with role information.
 *
 * Mirrors `team_handlers::MemberResponse` (camelCase) — `name` is nullable
 * because a user may not have set a display name.
 */
export interface OrgMember {
  /** User identifier */
  userId: string;
  /** User email address */
  email: string;
  /** User display name (null when the user has not set one) */
  name: string | null;
  /** Member role in the organization */
  role: OrgRole;
  /** ISO 8601 timestamp of when the user joined */
  joinedAt: string;
}

/**
 * Request body for changing a member's role.
 */
export interface ChangeRoleRequest {
  /** New role to assign */
  role: OrgRole;
}

/**
 * An invitation to join an organization.
 *
 * Mirrors `invitation_handlers::InvitationResponse` (camelCase). The `token`
 * field is the RAW single-use accept token; the backend surfaces it ONLY in the
 * create-invitation response (so the admin can re-share the link) and never on
 * the list endpoint, so it is optional here.
 */
export interface Invitation {
  /** Unique invitation identifier */
  id: string;
  /** Invited email address */
  email: string;
  /** Role the invitee will receive */
  role: string;
  /**
   * RAW single-use accept token, present ONLY on the create-invitation
   * response — never re-exposed by the list endpoint.
   */
  token?: string;
  /** ISO 8601 expiration timestamp */
  expiresAt: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
}

/**
 * Request body for sending a single invitation.
 */
export interface SendInvitationRequest {
  /** Email address to invite */
  email: string;
  /** Role to assign to the invitee */
  role: string;
  /**
   * Optional first-class TEAM to also place the invitee on. When set, the team
   * must exist and belong to the inviting org; on accept, the invitee becomes
   * BOTH an org member AND a member of this team. Omitted/undefined => a plain
   * org invitation (unchanged behavior).
   */
  teamId?: string;
  /**
   * Team role to grant when `teamId` is set — one of
   * `team_admin | member | viewer`. Ignored without `teamId`. Defaults to
   * `member` server-side.
   */
  teamRole?: string;
}

// =============================================================================
// Subscription & Billing Types (M7)
// =============================================================================

/**
 * Current subscription information for an organization.
 */
export interface SubscriptionInfo {
  /** Unique subscription identifier */
  id: string;
  /** Active plan tier */
  plan: 'free' | 'team' | 'enterprise';
  /** Subscription status (e.g., 'active', 'trialing', 'past_due', 'canceled') */
  status: string;
  /** Number of seats currently in use */
  seatsUsed: number;
  /** Maximum seats allowed on the current plan */
  seatsLimit: number;
  /** ISO 8601 timestamp for end of current billing period */
  currentPeriodEnd: string;
  /** Whether the subscription will cancel at the end of the current period */
  cancelAtPeriodEnd: boolean;
}

/**
 * A saved payment method (card).
 */
export interface PaymentMethod {
  /** Payment method identifier */
  id: string;
  /** Card brand (e.g., 'visa', 'mastercard') */
  cardBrand: string;
  /** Last 4 digits of the card number */
  cardLast4: string;
  /** Card expiration month (1-12) */
  cardExpMonth: number;
  /** Card expiration year */
  cardExpYear: number;
  /** Whether this is the default payment method */
  isDefault: boolean;
}

/**
 * Response from creating a Stripe Checkout session.
 */
export interface CheckoutSessionResponse {
  /** URL to redirect the user to for checkout */
  url: string;
  /** Stripe Checkout session ID */
  sessionId: string;
}

/**
 * Response from creating a Stripe Customer Portal session.
 */
export interface PortalSessionResponse {
  /** URL to redirect the user to for the customer portal */
  url: string;
}

/**
 * Subscribable plan as advertised by the ah-billing service (M6). The plan
 * comparison matrix in the subscription UI is driven from this list so pricing
 * and entitlements stay in lock-step with the billing backend rather than being
 * hard-coded in the dashboard.
 */
export interface PlanInfo {
  /** Plan tier identifier (`free` | `team` | `enterprise`). */
  tier: 'free' | 'team' | 'enterprise';
  /** Display name (e.g. "Team"). */
  name: string;
  /** Per-seat price in the smallest currency unit (cents); null for $0/custom. */
  pricePerSeatCents: number | null;
  /** Seat entitlement, or null for an unlimited plan. */
  seatsLimit: number | null;
  /** Marketing feature bullets shown on the plan card. */
  features: string[];
  /** Whether self-serve checkout is available for this plan. */
  selfServe: boolean;
}

/**
 * Response from initiating an add-payment-method flow. The ah-billing service
 * creates a Stripe SetupIntent and returns its client secret; the browser then
 * confirms the card with Stripe.js (Stripe Elements) directly — the raw card
 * data never touches our servers (PCI scope minimisation).
 */
export interface SetupIntentResponse {
  /** Stripe SetupIntent client secret used by Stripe.js to confirm the card. */
  clientSecret: string;
}

// =============================================================================
// Billing & Invoice Types (M8)
// =============================================================================

/**
 * An invoice from Stripe.
 */
export interface Invoice {
  /** Unique invoice identifier */
  id: string;
  /** Invoice number (e.g., "INV-0001") */
  number: string | null;
  /** Amount due in cents */
  amountDue: number;
  /** Amount paid in cents */
  amountPaid: number;
  /** Currency code (e.g., "usd") */
  currency: string;
  /** Invoice status */
  status: 'draft' | 'open' | 'paid' | 'void' | 'uncollectible';
  /** ISO 8601 timestamp for the start of the billing period */
  periodStart: string;
  /** ISO 8601 timestamp for the end of the billing period */
  periodEnd: string;
  /** URL to download the invoice PDF */
  pdfUrl: string | null;
  /** ISO 8601 creation timestamp */
  createdAt: string;
}

/**
 * Summary of charges for the current billing period.
 */
export interface BillingPeriodSummary {
  /** Seat-based charges */
  seatCharges: { count: number; ratePerSeat: number; total: number };
  /** Executor-based charges */
  executorCharges: Array<{
    machineClass: string;
    hours: number;
    ratePerHour: number;
    total: number;
  }>;
  /** Total estimated charges in cents */
  totalEstimate: number;
  /** ISO 8601 timestamp for the start of the billing period */
  periodStart: string;
  /** ISO 8601 timestamp for the end of the billing period */
  periodEnd: string;
}

// =============================================================================
// Usage Dashboard Types (M9)
// =============================================================================

/**
 * A single data point in a usage time series.
 */
export interface UsageDataPoint {
  /** ISO 8601 date string (e.g., "2026-04-10") */
  date: string;
  /** Metric value for this date */
  value: number;
}

/**
 * Seat usage data over time.
 */
export interface SeatUsageData {
  /** Time series of active seat counts */
  dataPoints: UsageDataPoint[];
  /** Number of seats currently in use */
  currentSeats: number;
  /** Maximum seats allowed on the current plan */
  seatLimit: number;
}

/**
 * Executor usage data over time with per-machine-class breakdown.
 */
export interface ExecutorUsageData {
  /** Time series of total executor hours */
  dataPoints: UsageDataPoint[];
  /** Breakdown by machine class */
  byMachineClass: Record<string, { hours: number; cost: number }>;
  /**
   * Optional breakdown of executor cost (cents) + hours by project/workspace.
   * Absent when the server does not (yet) attribute usage to a workspace.
   */
  byProject?: UsageBreakdownEntry[];
  /**
   * Optional breakdown of executor cost (cents) + hours by team member.
   * Absent when the server does not attribute usage to an actor.
   */
  byMember?: UsageBreakdownEntry[];
}

/**
 * A single attributed-usage breakdown row (by project/workspace or by team
 * member). Used by the M9 enhanced usage dashboard breakdown tables.
 */
export interface UsageBreakdownEntry {
  /** Stable identifier of the project/workspace or member. */
  id: string;
  /** Human-readable label (workspace name, member email/name). */
  label: string;
  /** Executor hours attributed to this entity over the window. */
  hours: number;
  /** Cost in integer cents attributed to this entity over the window. */
  cost: number;
}

/**
 * Parameters for exporting usage data.
 */
export interface UsageExportParams {
  /** Start date (ISO 8601) */
  startDate: string;
  /** End date (ISO 8601) */
  endDate: string;
  /** Export format */
  format: 'csv';
}

// =============================================================================
// Managed Executor Types (M11)
// =============================================================================

/**
 * A machine class available for provisioning managed executors.
 *
 * Mirrors the platform catalog at `GET /api/v1/catalog/machine-classes`
 * (`executor_catalog::MachineClass`). Pricing is stored as whole micro-USD
 * per second (`perSecondRateMicros`) — the canonical accrual unit — so the
 * UI never round-trips through a lossy hourly rate.
 */
export interface MachineClass {
  /** Unique machine class identifier */
  id: string;
  /** Human-readable name */
  name: string;
  /** Number of virtual CPUs */
  vcpus: number;
  /** RAM in gigabytes */
  ramGb: number;
  /** Storage in gigabytes */
  storageGb: number;
  /** Storage type (e.g., 'SSD', 'NVMe') */
  storageType: string;
  /** Price in micro-USD per second (1 cent = 10,000 micro-USD) */
  perSecondRateMicros: number;
  /** CPU architectures this class is offered on (first entry is the default) */
  availableCpuArch: string[];
  /** Available operating systems */
  availableOs: string[];
  /** Available deployment regions */
  availableRegions: string[];
}

/**
 * A managed executor instance.
 *
 * Mirrors `executor_handlers::ExecutorResponse`. The per-second micro-USD
 * rate is snapshotted onto the row at provision time, so cost over a window
 * is `uptimeSeconds * perSecondRateMicros`.
 */
export interface ManagedExecutor {
  /** Unique executor identifier */
  id: string;
  /** Organization that owns this executor */
  orgId: string;
  /** Machine class ID */
  machineClass: string;
  /** Operating system */
  os: string;
  /** CPU architecture */
  cpuArch: string;
  /** Deployment region */
  region: string;
  /** Optional display name */
  name: string | null;
  /** Current executor status */
  status: 'provisioning' | 'running' | 'stopped' | 'terminated';
  /** Price in micro-USD per second snapshotted at provision time */
  perSecondRateMicros: number;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** ISO 8601 timestamp when the executor was provisioned (running) */
  provisionedAt: string | null;
  /** ISO 8601 timestamp when the executor was terminated */
  terminatedAt: string | null;
}

/**
 * Request body for provisioning a new managed executor.
 *
 * Mirrors `executor_handlers::ProvisionExecutorRequest`.
 */
export interface ProvisionExecutorRequest {
  /** Machine class ID */
  machineClass: string;
  /** Operating system */
  os: string;
  /** Deployment region */
  region: string;
  /** Optional display name */
  name?: string;
  /** Optional CPU architecture (defaults to the class's default arch) */
  cpuArch?: string;
}

/** Request for a short-lived, tenant-scoped BYO executor enrollment token. */
export interface MintByoExecutorTokenRequest {
  executor_id: string;
  project_id?: string;
  expires_in_seconds?: number;
}

/** Single-use enrollment capability returned to the executor setup UI. */
export interface MintByoExecutorTokenResponse {
  executor_id: string;
  bootstrap_token: string;
  expires_at_unix: number;
  fleet_url: string;
}

// =============================================================================
// Organization Settings Types (M13)
// =============================================================================

/**
 * Organization settings returned by GET /api/v1/orgs/:org_id.
 */
export interface OrgSettings {
  /** Unique organization identifier */
  id: string;
  /** Organization display name */
  name: string;
  /** URL-safe slug */
  slug: string;
  /** Active plan tier */
  plan: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** Logo URL (from settings.logoUrl), absent when unset */
  logoUrl?: string;
  /** Org-wide default settings (from settings.defaults), absent when unset */
  defaults?: Record<string, unknown>;
}

/**
 * Request body for updating organization settings.
 */
export interface UpdateOrgRequest {
  /** New organization name (optional) */
  name?: string;
  /** New logo URL (optional); an empty string clears it */
  logoUrl?: string;
  /** Org-wide default settings to merge (optional) */
  defaults?: Record<string, unknown>;
}

/**
 * Confirmation payload for deleting an organization.
 * The caller must supply the org slug to confirm deletion.
 */
export interface DeleteOrgConfirmation {
  /** Must match the organization slug exactly */
  confirmSlug: string;
}

/**
 * A recorded operator-action failure during the org-deletion saga. Surfaced so
 * an operator knows what needs manual follow-up; never blocks the cutover/purge.
 */
export interface OrgDeletionFailure {
  /** The saga step that recorded the failure (e.g. "closing_billing") */
  step: string;
  /** Human-readable description of what could not be completed */
  message: string;
}

/**
 * Status of an org-deletion saga JOB, returned by DELETE /api/v1/orgs/:org_id
 * (HTTP 202) and GET /api/v1/orgs/:org_id/deletion/:job_id.
 *
 * Deleting an org is NOT an instant delete: it starts a durable saga that drains
 * sessions, confirms managed-executor termination, closes billing, retains
 * compliance evidence, and only then purges the tenant data. This status reports
 * the saga's progress so the UI can show the irreversible cutover point, the
 * retained categories, any operator-action failures, and final completion —
 * never "rows disappeared".
 */
export interface OrgDeletionJob {
  /** Unique deletion-job identifier */
  id: string;
  /** The organization being deleted */
  orgId: string;
  /** The organization slug (echoed for display) */
  orgSlug: string;
  /**
   * Saga state: queued | draining_sessions | terminating_executors |
   * closing_billing | retaining_evidence | purging | completed.
   */
  state: string;
  /** True once the irreversible cutover (billing closed) has been crossed */
  pastCutover: boolean;
  /** ISO 8601 timestamp of the irreversible cutover, or null/absent until crossed */
  cutoverAt?: string | null;
  /** Evidence categories retained past purge (audit/usage/billing records) */
  retainedCategories: string[];
  /** Operator-action failures requiring manual follow-up (may be empty) */
  failures: OrgDeletionFailure[];
  /** True once the saga reached completion */
  completed: boolean;
  /** ISO 8601 completion timestamp, or null/absent until completed */
  completedAt?: string | null;
}

// =============================================================================
// Org/People/Grants Configuration Fragment (Configuration-System Reform CFG5)
// =============================================================================

/**
 * The org/team `org` configuration fragment (roles, people, grants) as returned
 * by `GET|PUT /api/v1/orgs/:org_id/config/org-fragment`. Mirrors the Rust
 * `OrgFragmentResponse`. The `org` subtree is the typed `[org]` configuration
 * (kebab-case keys on the wire, e.g. `ah-user-ids`), and `version` drives the
 * editor's optimistic concurrency.
 */
export interface OrgConfigFragment {
  /** The stored `org` configuration subtree (empty object when never written). */
  org: Record<string, unknown>;
  /** Optimistic-concurrency version; `0` when the fragment is absent. */
  version: number;
  /** The pinned dotted keys the fragment carries (`["org"]` once written). */
  enforced: string[];
  /** The principal (user id) that last wrote the fragment, if any. */
  updatedBy?: string;
  /** RFC-3339 UTC timestamp of the last write, if any. */
  updatedAt?: string;
}

/**
 * The write body for the org-fragment editor (`PutOrgFragmentRequest`). The
 * `expectedVersion` guard rejects a stale write with 409 Conflict.
 */
export interface PutOrgConfigFragmentRequest {
  /** The desired `org` configuration subtree. */
  org: Record<string, unknown>;
  /** The `version` the editor last read (optimistic concurrency). */
  expectedVersion?: number;
}

// =============================================================================
// First-class TEAM management (Org-Team OT7)
// =============================================================================
//
// The commercial-WebUI team manager over the first-class OT1 `teams` entity
// (NOT the `OrgMember` roster above, which the historically-named M4/M5 "team"
// endpoints manage). Mirrors the platform `team_management_handlers` responses.

/** A first-class team within an org (with its live member count). */
export interface Team {
  id: string;
  name: string;
  slug: string;
  status: string;
  memberCount: number;
}

/** A member of a first-class team (with its team role). */
export interface TeamMemberRecord {
  userId: string;
  email: string;
  name: string | null;
  /** `team_admin | member | viewer`. */
  role: string;
}

/** Create-team body. `slug` defaults to a slugified `name` server-side. */
export interface CreateTeamRequest {
  name: string;
  slug?: string;
}

/** Rename-team body. */
export interface RenameTeamRequest {
  name: string;
}

/** Add-team-member body. `role` defaults to `member`. */
export interface AddTeamMemberRequest {
  userId: string;
  role?: string;
}

/** Change-team-member-role body. */
export interface ChangeTeamRoleRequest {
  role: string;
}

/** Move-workspace body. A `null`/absent `teamId` moves it back to org-level. */
export interface MoveWorkspaceRequest {
  teamId?: string | null;
}

/** One team the signed-in user belongs to (`/api/v1/user/me` → `teams[]`). */
export interface MeTeam {
  org_id: string;
  team_id: string;
  name: string;
  org_name: string;
  role: string;
  label: string;
}

/** The `/api/v1/user/me` payload: identity + team memberships (OT7). */
export interface MeResponse {
  userId: string;
  email: string;
  name?: string | null;
  teams: MeTeam[];
}

// =============================================================================
// Admin Panel Types (M12)
// =============================================================================

/**
 * Admin view of a customer organization.
 */
export interface AdminCustomer {
  /** Organization ID */
  orgId: string;
  /** Organization display name */
  orgName: string;
  /** URL-safe slug */
  slug: string;
  /** Plan tier (e.g., 'free', 'team', 'enterprise') */
  plan: string;
  /** Number of seats currently in use */
  seatsUsed: number;
  /** Monthly recurring revenue in cents */
  mrr: number;
  /** Executor spend in cents for the current period */
  executorSpend: number;
  /** Customer status (e.g., 'active', 'suspended', 'deleted') */
  status: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
}

/**
 * Detailed admin view of a customer organization.
 */
export interface AdminCustomerDetail extends AdminCustomer {
  /** Organization members */
  members: OrgMember[];
  /** Current subscription information (null if on free plan) */
  subscriptionInfo: SubscriptionInfo | null;
  /** Recent invoices for this organization */
  recentInvoices: Invoice[];
}

/**
 * An executor in the admin fleet overview.
 */
export interface AdminExecutorFleetItem {
  /** Unique executor identifier */
  executorId: string;
  /** Organization name that owns this executor */
  orgName: string;
  /** Machine class (e.g., 'small (2 vCPU)') */
  machineClass: string;
  /** Operating system */
  os: string;
  /** Current executor status */
  status: string;
  /** Deployment region */
  region: string;
  /** Human-readable uptime (e.g., '3d 12h') */
  uptime: string;
}

/**
 * Aggregate revenue metrics for the admin dashboard.
 */
export interface RevenueMetrics {
  /** Total monthly recurring revenue in cents */
  mrr: number;
  /** Total number of customer organizations */
  totalCustomers: number;
  /** Number of customers on paid plans */
  paidCustomers: number;
  /** Number of currently active executors */
  activeExecutors: number;
  /** Revenue from seat charges in cents */
  seatRevenue: number;
  /** Revenue from executor charges in cents */
  executorRevenue: number;
}

// =============================================================================
// Breakage Triage Types (Breakage-Ingestion-API.md, milestone BI6)
// =============================================================================
//
// The response and request bodies of the operator triage routes
// `/operator/v1/breakage/*` (specs/Breakage-Ingestion-API.md § Operator REST).
// They mirror the serde types of
// `platform/crates/ah-breakage-ingest/src/triage/model.rs` member for member
// (snake_case, as on the wire). Every string a group carries is either a
// member of the report contract's closed vocabulary, a version, a time, a
// maintainer's own note, or an `https://` issue link: reports hold no free
// text, so nothing else exists to display.

/** A group's triage status (spec § Lifecycle). */
export type BreakageGroupStatus = 'open' | 'acknowledged' | 'resolved' | 'ignored' | 'regressed';

/** The list orders; every order is descending, ties broken by the group id. */
export type BreakageSortKey = 'last_seen' | 'first_seen' | 'reporters' | 'occurrences';

/** One changed field of a group's shape. */
export interface BreakageChangedField {
  /** The field path (registry-closed grammar, dynamic positions as `*`). */
  path: string;
  /** What the parser expected. */
  expected: string;
  /** What it observed. */
  observed: string;
}

/** A breakage group as the list and the detail show it. */
export interface BreakageGroupSummary {
  /** The group id (a UUID). */
  id: string;
  subsystem: string;
  provider: string;
  collection_path: string;
  surface: string;
  variant: string;
  error_class: string;
  /** 32 hex digits identifying the shape (computable from `changed_fields`). */
  shape_fingerprint: string;
  changed_fields: BreakageChangedField[];
  status: BreakageGroupStatus;
  /** When the status last changed (RFC 3339, UTC). */
  status_changed_at: string;
  /** The operator subject that changed it; `null` when the service did. */
  status_changed_by: string | null;
  /** The first version carrying the fix, when resolved with one. */
  fixed_in_version: string | null;
  /** When an ignored group may reopen (RFC 3339, UTC). */
  ignored_until: string | null;
  /** The linked issue (`https://`, no query or fragment). */
  issue_url: string | null;
  regression_count: number;
  /** The earliest reported hour (RFC 3339, UTC, a whole hour). */
  first_seen_at: string;
  /** The latest reported hour (RFC 3339, UTC, a whole hour). */
  last_seen_at: string;
  /** A lower bound: each report contributes a power of ten. */
  occurrences_at_least: number;
  /** Accepted reports. */
  reports: number;
  /** Distinct reporters of the current and previous epoch. */
  distinct_reporters: number;
  /** Of those, the ones registered at least 72 hours before they reported. */
  distinct_established_reporters: number;
}

/** A page of groups: `{ items, next_cursor }`. */
export interface BreakageGroupList {
  items: BreakageGroupSummary[];
  /** Pass as `cursor` for the next page; `null` on the last page. */
  next_cursor: string | null;
}

/** One row of a group's per-day, per-version breakdown. */
export interface BreakageDailyBreakdown {
  /** The UTC day (`YYYY-MM-DD`). */
  day: string;
  app_version: string;
  component: string;
  os_family: string;
  component_version: string | null;
  /** A lower bound of the occurrences that day. */
  occurrences_at_least: number;
  reports: number;
}

/** A maintainer's note on a group. */
export interface BreakageNote {
  id: number;
  /** The operator subject that wrote it. */
  author: string;
  body: string;
  /** RFC 3339, UTC. */
  created_at: string;
}

/** One maintainer status change, from the audit log. */
export interface BreakageStatusChange {
  at: string;
  operator_id: string;
  old_status: BreakageGroupStatus;
  new_status: BreakageGroupStatus;
  reason: string | null;
}

/** A distinct reporter of the current or previous epoch (`breakage.revoke` only). */
export interface BreakageReporter {
  /** 32 lower-case hex digits. */
  reporter_hash: string;
  epoch: number;
  established: boolean;
  /** `YYYY-MM-DD`. */
  first_seen_on: string;
}

/** One group with everything the triage detail shows. */
export interface BreakageGroupDetail extends BreakageGroupSummary {
  /** The latest day first. */
  daily: BreakageDailyBreakdown[];
  /** Oldest first. */
  notes: BreakageNote[];
  /** Oldest first. */
  history: BreakageStatusChange[];
  /** Present only for a caller holding `breakage.revoke`. */
  reporters?: BreakageReporter[];
}

/** The filters, sort and page of `GET /operator/v1/breakage/groups`. */
export interface BreakageGroupQuery {
  /** Any of these statuses (empty or absent: all). */
  status?: BreakageGroupStatus[];
  subsystem?: string;
  provider?: string;
  collection_path?: string;
  surface?: string;
  error_class?: string;
  /** Groups with a report from this version. */
  app_version?: string;
  /** RFC 3339: groups whose latest reported hour is at or after it. */
  seen_since?: string;
  sort?: BreakageSortKey;
  cursor?: string;
  /** 1 to 100 (server default 50). */
  limit?: number;
}

/**
 * The body of `PATCH /operator/v1/breakage/groups/{id}`. `fixed_in_version`
 * only with `status: 'resolved'`, `ignored_until` only with `status: 'ignored'`.
 */
export interface BreakageGroupPatch {
  status?: BreakageGroupStatus;
  fixed_in_version?: string;
  ignored_until?: string;
  /** A URL to set the link, `null` to clear it, absent to leave it. */
  issue_url?: string | null;
}

// =============================================================================
// Memory Types
// =============================================================================

/**
 * Memory file type categories.
 *
 * Corresponds to the categorized files in `.ah/memory/`:
 * - `preference`: User preferences and working patterns
 * - `decision`: Architectural choices and design rationale
 * - `procedure`: How-to knowledge for the workspace
 * - `episode`: Narrative records of specific tasks/sessions
 * - `context`: Project facts, technologies, and codebase layout
 */
export type MemoryType = 'preference' | 'decision' | 'procedure' | 'episode' | 'context';

/**
 * A memory file in a workspace's `.ah/memory/` directory.
 */
export interface MemoryFile {
  /** Relative path within the memory directory */
  path: string;
  /** Human-readable file name */
  name: string;
  /** Memory type category */
  type: MemoryType;
  /** File size in bytes */
  size: number;
  /** ISO 8601 timestamp of last modification */
  lastModified: string;
}

/**
 * A memory file with its full content loaded.
 */
export interface MemoryFileContent extends MemoryFile {
  /** Raw file content (markdown) */
  content: string;
}

/**
 * A search result from querying memory files.
 */
export interface MemorySearchResult {
  /** The matching memory file */
  file: MemoryFile;
  /** Snippet of matching content */
  snippet: string;
  /** Relevance score (0-1) */
  score: number;
}

// =============================================================================
// Semantic Search Types
// =============================================================================

/**
 * Result type for semantic search across the workspace index.
 */
export type SearchResultType = 'spec' | 'milestone' | 'code_doc' | 'memory' | 'task' | 'session';

/**
 * A single result from a semantic search query.
 */
export interface SearchResult {
  /** Type of the matched resource */
  type: SearchResultType;
  /** Human-readable title of the result */
  title: string;
  /** Path to the matched file or resource */
  path: string;
  /** Snippet of matching content */
  snippet: string;
  /** Relevance score (0-1) */
  score: number;
}

/**
 * Response from a semantic search query.
 */
export interface SearchResponse {
  /** Matching results ordered by relevance */
  results: SearchResult[];
  /** Original query string */
  query: string;
  /** Total number of matches (may exceed returned results) */
  totalCount: number;
}

// =============================================================================
// Manager Notification Types
// =============================================================================

/**
 * Notification type from the Manager Agent.
 */
export type ManagerNotificationType = 'heartbeat' | 'decision' | 'alert' | 'completion' | 'issue';

/**
 * Severity level for a manager notification.
 */
export type NotificationSeverity = 'info' | 'warning' | 'error';

/**
 * A notification from the Manager Agent.
 *
 * Manager Agents send periodic heartbeat updates and proactive notifications
 * about task progress, decisions, alerts, and issues.
 */
export interface ManagerNotification {
  /** Unique notification identifier */
  id: string;
  /** Session this notification relates to (if any) */
  sessionId?: string;
  /** Notification type */
  type: ManagerNotificationType;
  /** Short notification title */
  title: string;
  /** Notification message body */
  message: string;
  /** Severity level */
  severity: NotificationSeverity;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** Whether the notification has been read */
  read: boolean;
}

/**
 * Response from listing notifications.
 */
export interface NotificationListResponse {
  /** Array of notifications */
  notifications: ManagerNotification[];
  /** Number of unread notifications */
  unreadCount: number;
}

// =============================================================================
// Communication Channel Types
// =============================================================================

/**
 * Type of notification channel.
 */
export type ChannelType = 'slack' | 'email' | 'webhook' | 'desktop';

/**
 * Status of a notification channel connection.
 */
export type ChannelStatus = 'connected' | 'disconnected' | 'error';

/**
 * A configured notification channel for receiving alerts and updates.
 */
export interface NotificationChannel {
  /** Unique channel identifier */
  id: string;
  /** Channel type */
  type: ChannelType;
  /** Human-readable channel name */
  name: string;
  /** Whether the channel is enabled */
  enabled: boolean;
  /** Channel-specific configuration (e.g., webhook URL, Slack channel) */
  config: Record<string, string>;
  /** ISO 8601 timestamp of last use (if any) */
  lastUsed?: string;
  /** Current connection status */
  status: ChannelStatus;
}

/**
 * Channel-specific configuration for Slack connections.
 */
export interface SlackChannelConfig {
  /** Slack incoming webhook URL */
  webhook_url: string;
  /** Slack bot token (optional, for richer integrations) */
  bot_token?: string;
  /** Slack channel name (e.g., "#dev-agents") */
  channel_name: string;
}

/**
 * Channel-specific configuration for Discord connections.
 */
export interface DiscordChannelConfig {
  /** Discord webhook URL */
  webhook_url: string;
  /** Discord server (guild) ID */
  server_id?: string;
}

/**
 * Channel-specific configuration for Email connections.
 */
export interface EmailChannelConfig {
  /** SMTP server hostname */
  smtp_host: string;
  /** SMTP server port */
  smtp_port: string;
  /** Sender email address */
  from_address: string;
  /** Comma-separated recipient email addresses */
  to_addresses: string;
}

/**
 * Channel-specific configuration for generic Webhook connections.
 */
export interface WebhookChannelConfig {
  /** Webhook endpoint URL */
  url: string;
  /** Shared secret for request signing */
  secret?: string;
  /** HTTP method (defaults to "POST") */
  method?: string;
}

/**
 * Request body for creating a new notification channel.
 *
 * The `config` object shape depends on `type`:
 * - `slack`: {@link SlackChannelConfig}
 * - `discord`: {@link DiscordChannelConfig} (mapped to Record<string, string>)
 * - `email`: {@link EmailChannelConfig}
 * - `webhook`: {@link WebhookChannelConfig}
 *
 * All config values are transmitted as `Record<string, string>` on the wire.
 */
export interface CreateChannelRequest {
  /** Channel type */
  type: ChannelType;
  /** Human-readable channel name */
  name: string;
  /** Channel-specific configuration */
  config: Record<string, string>;
}

/**
 * Request body for updating a notification channel.
 */
export interface UpdateChannelRequest {
  /** Whether the channel should be enabled */
  enabled?: boolean;
  /** Updated channel configuration */
  config?: Record<string, string>;
}

// =============================================================================
// Credential Types
// =============================================================================

/**
 * Status of a stored credential.
 */
export type CredentialStatus = 'active' | 'expired' | 'invalid';

/**
 * A stored credential for an agent type.
 *
 * Credentials allow agents to authenticate with external services
 * (e.g., GitHub, cloud providers) during task execution.
 */
export interface Credential {
  /** Unique credential identifier */
  id: string;
  /** Agent type this credential is for (e.g., "Claude Code", "GitHub Copilot") */
  agentType: string;
  /** Human-readable account label */
  accountLabel: string;
  /** Credential status */
  status: CredentialStatus;
  /** ISO 8601 timestamp of last use (if any) */
  lastUsed?: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
}

/**
 * Request body for creating a new credential.
 */
export interface CreateCredentialRequest {
  /** Agent type this credential is for */
  agentType: string;
  /** Human-readable account label */
  accountLabel: string;
  /** The credential data (API key, token, etc.) */
  credentialData: string;
}

// =============================================================================
// Credential Health Types (Credential-Automation M12/M13)
// =============================================================================
// These mirror the Rust view types the vault-holding daemon serializes over
// `GET/POST /api/v1/credentials/...` (see
// crates/ah-rest-server/src/credentials_provider.rs). By construction NONE of
// them carry a token, cookie value, seed, or sealed byte — they expose only
// health / urgency / expiry / telemetry metadata. The never-plaintext
// invariant is structural: a secret has no field to travel in.

/**
 * Why an AH-driven refresh action is (or is not) needed for one lineage.
 *
 * Wire form is kebab-case (mirrors the Rust `RefreshUrgency` serde). Ordered
 * least → most urgent.
 */
export type RefreshUrgency = 'none' | 'rotation-due' | 'expiry-re-login' | 'reactive-invalidation';

/**
 * The M1 credential-kind taxonomy tag (kebab-case, mirrors Rust `CredentialKind`).
 */
export type CredentialKind =
  | 'static-key'
  | 'long-lived-issued-token'
  | 'rotating-token'
  | 'browser-session';

/**
 * One `(agent, account, executor)` lineage's health, as rendered to a client.
 * Carries urgency/expiry/telemetry ONLY — there is deliberately no token field.
 */
export interface ExecutorHealthEntry {
  /** The executor id this lineage is bound to. `null` for a SHARED credential. */
  executor: string | null;
  /** The M5 refresh urgency computed for this lineage (reactive-first). */
  urgency: RefreshUrgency;
  /** The lineage recovery state: `healthy` / `recovering` / `needs-attention`. */
  health: string;
  /** The credential/identity-session expiry, when known (RFC 3339). */
  expires_at?: string;
  /** When AH last re-minted/refreshed this lineage (RFC 3339), when known. */
  last_refresh?: string;
  /** The provider's monotonic mint count — observability, never a secret. */
  mint_count?: number;
  /** Whether the proxy has observed a 401/403 since the last recovery. */
  reactive_unauthorized: boolean;
}

/**
 * The per-credential health view returned by `GET /api/v1/credentials`.
 */
export interface CredentialHealthView {
  /** Stable credential id (opaque; safe to place in a URL path). */
  id: string;
  /** The account/alias this credential authenticates. */
  account: string;
  /** The agent CLI name (`claude`, `codex`, ...). */
  agent: string;
  /** The M1 credential-kind taxonomy tag. */
  kind: CredentialKind;
  /** Whether the kind is a single shared fleet-wide object. */
  shared: boolean;
  /** Per-executor lineage health (one entry for a shared kind). */
  executors: ExecutorHealthEntry[];
  /**
   * The account's usage-limit state, as the account limits dashboard shows it
   * (Account-Limits-Dashboard AL7). Served for registry accounts; absent from
   * a provider that does not know the dashboard's accounts.
   */
  limits_summary?: CredentialLimitsSummary;
}

/**
 * An account's usage-limit state in one line: its availability and the window
 * that constrains it most. Its full state is the dashboard card
 * `/portal/account-limits#<account_id>`.
 */
export interface CredentialLimitsSummary {
  /** The dashboard's account id, `<agent>:<name>`. */
  account_id: string;
  /** Whether the account can be used now, and if not, when. */
  availability: AccountAvailability;
  /**
   * The most constraining window: a limited one (latest reset), else the one
   * with the highest used share. `null` when there is none.
   */
  worst_window: AccountLimitWindow | null;
  /** The provider exposes no usage limits to read. */
  no_limit_source: boolean;
}

/**
 * A 2FA factor as rendered to a client — metadata ONLY. A seed, secret key, or
 * generated code is NEVER present.
 */
export interface CredentialFactorView {
  /** Opaque factor id. */
  id: string;
  /** The factor kind (`totp` / `passkey` / `email`). Not a secret. */
  kind: string;
  /** The autonomy level this factor is enrolled at. */
  autonomy: string;
  /** When it was enrolled (RFC 3339). */
  created_at: string;
}

/**
 * A captured browser session as rendered to a client — metadata ONLY. Cookie
 * values, `localStorage` contents, and any sealed bytes are NEVER present.
 */
export interface CredentialBrowserSessionView {
  /** The scheme+host origins the bundle is scoped to. */
  origins: string[];
  /** The migratability verdict (`migratable` / `device-bound` / ...). */
  migratability: string;
  /** Number of cookies carried (count only, never names/values). */
  cookie_count: number;
  /** Soonest cookie expiry (best-effort), if any (RFC 3339). */
  expiry_hint?: string;
}

/** Outcome of `POST /:id/verify`. */
export interface CredentialVerifyOutcome {
  id: string;
  ok: boolean;
  checked_at: string;
}

/** Outcome of `POST /:id/refresh` — the telemetry/urgency the client renders. */
export interface CredentialRefreshOutcome {
  id: string;
  executor?: string;
  urgency_before: RefreshUrgency;
  urgency_after: RefreshUrgency;
  mint_count?: number;
  last_refresh: string;
  state: string;
}

/** Outcome of `POST /:id/reset` (provider-gated meter reset). */
export interface CredentialResetOutcome {
  id: string;
  reset: boolean;
}

/**
 * Request body for enrolling a 2FA factor. A seed/code is NEVER accepted here —
 * the server mints/holds the factor material; the client only names the kind
 * and autonomy level.
 */
export interface AddCredentialFactorRequest {
  /** The factor kind (`totp` / `passkey` / `email`). */
  kind: string;
  /** The autonomy level to enroll at (`stored-factors`, `human-always`, ...). */
  autonomy?: string;
}

/** Request body for capturing/replacing a browser session. */
export interface SetCredentialBrowserSessionRequest {
  /** The scheme+host origins the session covers. */
  origins?: string[];
}

// =============================================================================
// Desktop Session / Computer Use Types
// =============================================================================

/**
 * Status of a desktop automation session.
 */
export type DesktopSessionStatus = 'active' | 'paused' | 'completed';

/**
 * A desktop automation session used for computer use / desktop automation.
 *
 * Desktop sessions allow agents to interact with native GUI applications
 * through OS-level accessibility APIs and screenshot-based verification.
 */
export interface DesktopSession {
  /** Unique desktop session identifier */
  id: string;
  /** Parent session ID */
  sessionId: string;
  /** Operating system platform (e.g., "linux", "macos", "windows") */
  platform: string;
  /** Current session status */
  status: DesktopSessionStatus;
  /** URL to the latest screenshot of the desktop session */
  screenshotUrl?: string;
  /** Currently focused application name */
  currentApp?: string;
  /** ISO 8601 timestamp of when the session started */
  startedAt: string;
}

/**
 * A node in the OS accessibility tree.
 *
 * Represents a single UI element as exposed by platform accessibility APIs
 * (AT-SPI on Linux, UI Automation on Windows, NSAccessibility on macOS).
 */
export interface AccessibilityNode {
  /** Unique node identifier */
  id: string;
  /** Accessibility role (e.g., "button", "text-field", "window") */
  role: string;
  /** Human-readable name of the element */
  name: string;
  /** Current value (for inputs, sliders, etc.) */
  value?: string;
  /** Child nodes in the accessibility tree */
  children?: AccessibilityNode[];
  /** Bounding rectangle in screen coordinates */
  bounds: { x: number; y: number; width: number; height: number };
}

/**
 * Status of the headless-desktop remote-view (noVNC) session.
 *
 * Returned by `GET /api/v1/desktop/remote-view`. A remote view lets a user
 * see and drive a headless desktop session (e.g. a wayvnc-backed wayland
 * compositor) from the WebUI — for example to complete an interactive login
 * such as chatgpt.com. When a session is active and a noVNC web client is
 * reachable, `webClientUrl` carries a fully-formed viewer URL the WebUI can
 * load straight into an `<iframe>` (e.g.
 * `http://host:6080/vnc.html?autoconnect=1&resize=remote`).
 *
 * All fields are camelCase to match the platform handler's JSON output.
 */
export interface RemoteViewStatusResponse {
  /** Whether a remote-view session is currently active. */
  active: boolean;
  /** Backing remote-view provider (e.g. "wayvnc"), when known. */
  provider?: string;
  /** Provider-reported session state (e.g. "running"), when known. */
  state?: string;
  /** Number of viewers currently connected to the session. */
  viewerCount: number;
  /**
   * Fully-formed noVNC web-client URL to load in an `<iframe>`. Present only
   * when a session is active and a viewer endpoint is reachable.
   */
  webClientUrl?: string;
}

// =============================================================================
// Voice Channel Types
// =============================================================================

/**
 * Status of a voice session.
 */
export type VoiceSessionStatus = 'idle' | 'listening' | 'processing' | 'speaking';

/**
 * Speaker identity in a voice transcript.
 */
export type VoiceSpeaker = 'user' | 'agent';

/**
 * A voice channel session for spoken interaction with Agent Harbor.
 */
export interface VoiceSession {
  /** Unique voice session identifier */
  id: string;
  /** Parent session ID */
  sessionId: string;
  /** Current voice session status */
  status: VoiceSessionStatus;
  /** Latest transcription text */
  transcription?: string;
  /** Duration in seconds */
  duration: number;
}

/**
 * A segment of a voice transcript with speaker attribution.
 */
export interface VoiceTranscriptSegment {
  /** Transcribed text */
  text: string;
  /** Who spoke this segment */
  speaker: VoiceSpeaker;
  /** Timestamp in seconds from session start */
  timestamp: number;
}

/**
 * Full transcript of a voice session.
 */
export interface VoiceTranscript {
  /** Ordered list of transcript segments */
  segments: VoiceTranscriptSegment[];
}

/**
 * Runtime availability for a configured TTS backend or voice.
 */
export type VoiceTtsAvailability = 'available' | 'unavailable';

/**
 * A configured TTS voice exposed by a synthesis backend.
 */
export interface VoiceTtsVoice {
  /** Stable voice identifier to pass back to voice-call requests */
  id: string;
  /** Human-readable voice label */
  label: string;
  /** Optional BCP-47-ish language tag or backend language identifier */
  language?: string;
  /** Runtime availability without synthesizing audio */
  availability: VoiceTtsAvailability;
  /** Unavailability reason when the voice/backend is degraded */
  reason?: string;
}

/**
 * A configured TTS backend with health and voice metadata.
 */
export interface VoiceTtsEngine {
  /** Stable backend identifier */
  id: string;
  /** Human-readable backend label */
  label: string;
  /** Runtime availability without touching audio devices */
  availability: VoiceTtsAvailability;
  /** Unavailability reason when the backend is degraded */
  reason?: string;
  /** Whether the backend requires local model files */
  requiresModel: boolean;
  /** Whether synthesis output is deterministic for the same input */
  deterministic: boolean;
  /** Configured voices for this backend */
  voices: VoiceTtsVoice[];
}

/**
 * Configured TTS backends for voice output selection.
 */
export interface VoiceTtsBackendsResponse {
  /** Source used to build this report, e.g. env:AH_VOICE_REST_CONFIG */
  configSource: string;
  /** Configured default TTS backend, when present in the response */
  defaultTtsEngineId: string | null;
  /** Configured TTS backends in stable server order */
  engines: VoiceTtsEngine[];
}

/**
 * Request body for synthesizing a short TTS preview.
 */
export interface VoiceTtsPreviewRequest {
  /** Configured TTS backend id */
  backendId: string;
  /** Configured voice id; omitted only when the backend has a usable default */
  voiceId?: string;
  /** Optional preview phrase. Server defaults to a bounded phrase. */
  text?: string;
  /** Optional requested output sample rate */
  sampleRateHz?: number;
  /** Apply speech-friendly adaptation for code, URLs, tables, and logs. Defaults true. */
  applyContentAdaptation?: boolean;
}

/**
 * Synthesized TTS preview audio returned by the REST server.
 */
export interface VoiceTtsPreviewResponse {
  /** Base64 encoded WAV audio */
  audioBase64: string;
  /** MIME content type for browser playback */
  contentType: string;
  /** Backend id that produced the audio */
  backendId: string;
  /** Voice id selected for synthesis */
  voiceId: string;
  /** Audio byte length before base64 encoding */
  audioBytes: number;
  /** Output sample rate */
  sampleRateHz: number;
  /** Audio duration in milliseconds */
  durationMs: number;
  /** BLAKE3 hash of the returned audio bytes */
  audioBlake3: string;
  /** Text sent to synthesis after optional adaptation */
  text: string;
  /** Whether content adaptation was applied */
  adapted: boolean;
}

/**
 * External source opening a persistent voice-call session.
 */
export type VoiceCallSource = 'alwaysOn' | 'webRtcBridge' | 'slack' | 'telegram' | (string & {});

export interface VoiceParticipantContextRequest {
  userId?: string;
  displayName?: string;
}

export interface VoiceChannelContextRequest {
  channelId?: string;
  threadId?: string;
  displayName?: string;
}

export interface VoiceWebUiContextRequest {
  route?: string;
  selectedTextSummary?: string;
  focusedArtifactUri?: string;
}

export interface VoiceTelegramContextRequest {
  chatId?: string;
  threadId?: string;
  userId?: string;
  username?: string;
  recentThreadSummary?: string;
}

export interface VoiceChannelAdapterContextRequest {
  channelId?: string;
  threadId?: string;
  userId?: string;
  username?: string;
  recentThreadSummary?: string;
}

export interface VoiceDesktopContextRequest {
  appName?: string;
  windowTitle?: string;
  screenContextSummary?: string;
}

export interface VoiceSourceContextRequest {
  key: string;
  source?: string;
  summary?: string;
  resourceUri?: string;
  requiresScreenOrChannelConsent?: boolean;
}

export type VoiceAssistantReportStatus = 'running' | 'blocked' | 'completed' | 'failed';

export interface VoiceAssistantReportRequest {
  assistantId: string;
  objective: string;
  status: VoiceAssistantReportStatus;
  summary: string;
  blockers?: string[];
}

export interface VoiceConsentRequest {
  policyId?: string;
  readCallContext?: boolean;
  readSourceContext?: boolean;
  exposeContextOutsideCall?: boolean;
  mutateTasksOrSessions?: boolean;
  launchOrStopAgents?: boolean;
  useScreenOrChannelContext?: boolean;
  standingAuthorizations?: string[];
  requiredConfirmations?: string[];
}

export interface VoiceCallLlmProviderRequest {
  apiStyle?: string;
  baseUrl?: string;
  apiKey?: string;
  model?: string;
}

/**
 * Request body for opening a persistent voice-call session.
 */
export interface VoiceCallStartRequest {
  source?: VoiceCallSource;
  locale?: string;
  participant?: VoiceParticipantContextRequest;
  channel?: VoiceChannelContextRequest;
  workspaceId?: string;
  projectId?: string;
  taskId?: string;
  sessionId?: string;
  webUi?: VoiceWebUiContextRequest;
  telegram?: VoiceTelegramContextRequest;
  slack?: VoiceChannelAdapterContextRequest;
  desktop?: VoiceDesktopContextRequest;
  sourceContext?: VoiceSourceContextRequest[];
  assistantReports?: VoiceAssistantReportRequest[];
  consent?: VoiceConsentRequest;
  threshold?: number;
  silenceMs?: number;
  preRollMs?: number;
  postRollMs?: number;
  minSpeechMs?: number;
  maxSegmentMs?: number;
  requireLeaderOnFirstTurn?: boolean;
  leader?: string;
  leaderSuffix?: string;
  ttsVoice?: string;
  ttsSampleRateHz?: number;
  assistantEndPhrases?: string[];
  scriptedReplies?: string[];
  llmProvider?: VoiceCallLlmProviderRequest;
  idleTimeoutMs?: number;
  maxDurationMs?: number;
}

export interface VoiceCallStartResponse {
  callId: string;
  source: string;
  nextSequence: number;
  completedTurns: number;
  closed: boolean;
  terminalReason: string | null;
  idleTimeoutMs: number;
  maxDurationMs: number;
  maxAudioBytes: number;
}

export interface VoiceCallChunkJsonRequest {
  audioBase64: string;
  contentType?: string;
  sequence?: number;
  last?: boolean;
}

export interface VoiceCallReconnectResponse {
  callId: string;
  nextSequence: number;
  completedTurns: number;
  closed: boolean;
  terminalReason: string | null;
  idleTimeoutMs: number;
  maxDurationMs: number;
  idleElapsedMs: number;
  durationElapsedMs: number;
  events: VoiceCallEventResponse[];
}

export interface VoiceCallChunkResponse {
  callId: string;
  accepted: boolean;
  last: boolean;
  nextSequence: number;
  audioBytes: number;
  audioBlake3: string;
  closed: boolean;
  events: VoiceCallEventResponse[];
}

export interface VoiceCallFinalizeResponse {
  callId: string;
  closed: boolean;
  nextSequence: number;
  completedTurns: number;
  terminalReason: string | null;
  events: VoiceCallEventResponse[];
}

export type VoiceCallEventResponse =
  | VoiceCallUserTurnEventResponse
  | VoiceCallAssistantAudioEventResponse
  | VoiceCallEndedEventResponse;

export interface VoiceCallUserTurnEventResponse {
  type: 'userTurn';
  turnIndex: number;
  source: string;
  transcript: string;
  correctedTranscript: string;
  commandText: string;
  audioBytes: number;
  audioBlake3: string;
  sampleRateHz: number;
  userRequestedEnd: boolean;
  artifactIds: string[];
}

export interface VoiceCallAssistantAudioEventResponse {
  type: 'assistantAudio';
  turnIndex: number;
  text: string;
  audioBase64: string;
  contentType: string;
  audioBytes: number;
  audioBlake3: string;
  sampleRateHz: number;
  durationMs: number;
  artifactIds: string[];
}

export interface VoiceCallEndedEventResponse {
  type: 'ended';
  reason: string;
  completedTurns: number;
}

export interface ManagerVoiceResourceDescriptor {
  id: string;
  name: string;
  uriTemplate?: string;
  uri?: string;
  description: string;
  source: string;
  consentRequired: boolean;
}

export interface ManagerVoicePromptDescriptor {
  id: string;
  name: string;
  description: string;
  arguments: string[];
  userControlled: boolean;
}

export interface ManagerVoiceToolDescriptor {
  id: string;
  name: string;
  method: string;
  path: string;
  description: string;
  readOnly: boolean;
  mutating: boolean;
  consentRequired: boolean;
  resourceUriScopes: string[];
}

export interface ManagerVoiceDescriptorsResponse {
  schemaVersion: 'manager-voice-descriptors.v1';
  transport: 'rest';
  resources: ManagerVoiceResourceDescriptor[];
  prompts: ManagerVoicePromptDescriptor[];
  tools: ManagerVoiceToolDescriptor[];
}

// =============================================================================
// Configuration Management Types
// =============================================================================

/**
 * Source scope of a configuration value.
 */
export type ConfigSource = 'default' | 'system' | 'user' | 'repo' | 'env';

/**
 * Data type of a configuration entry.
 */
export type ConfigType = 'string' | 'number' | 'boolean' | 'enum';

/**
 * A single configuration entry with metadata about its source and editability.
 */
export interface ConfigEntry {
  /** Configuration key (e.g., "database.pool-size") */
  key: string;
  /** Current value as a string */
  value: string;
  /** Which configuration layer this value comes from */
  source: ConfigSource;
  /** Whether this value can be edited by the current user */
  editable: boolean;
  /** Human-readable description of what this key controls */
  description?: string;
  /** Data type for validation */
  type: ConfigType;
  /** Allowed values when type is 'enum' */
  enumValues?: string[];
}

/**
 * Request body for updating a configuration value.
 */
export interface ConfigUpdateRequest {
  /** Configuration key to update */
  key: string;
  /** New value as a string */
  value: string;
}

// =============================================================================
// Milestone Tracking Types
// =============================================================================

/**
 * Status of a milestone.
 */
export type MilestoneStatus = 'planned' | 'in_progress' | 'completed' | 'blocked';

/**
 * A deliverable item within a milestone.
 */
export interface MilestoneDeliverable {
  /** Description of the deliverable */
  text: string;
  /** Whether the deliverable has been completed */
  done: boolean;
}

/**
 * A milestone in a project's implementation plan.
 */
export interface Milestone {
  /** Unique milestone identifier */
  id: string;
  /** Milestone title */
  title: string;
  /** Current status */
  status: MilestoneStatus;
  /** ISO 8601 timestamp of completion (if completed) */
  completedAt?: string;
  /** List of deliverables for this milestone */
  deliverables: MilestoneDeliverable[];
  /** IDs of milestones this one depends on */
  dependsOn?: string[];
}

/**
 * Milestone tracker for a project, aggregating all milestones with progress.
 */
export interface MilestoneTracker {
  /** All milestones in the project */
  milestones: Milestone[];
  /** ID of the currently active milestone */
  currentMilestone?: string;
  /** Overall progress as a percentage (0-100) */
  progress: number;
}

// =============================================================================
// Browser Profile Types
// =============================================================================

/**
 * Supported browser automation agent types.
 */
export type BrowserProfileAgent = 'chatgpt' | 'claude' | 'gemini' | 'grok' | 'custom';

/**
 * Authentication status of a browser profile.
 */
export type BrowserProfileStatus = 'authenticated' | 'expired' | 'unauthenticated' | 'unknown';

/**
 * A browser profile for AI agent web automation.
 *
 * Browser profiles store per-agent browser sessions with authentication state,
 * enabling automated interactions with web-based AI services (ChatGPT, Claude, etc.).
 */
export interface BrowserProfile {
  /** Unique profile identifier */
  id: string;
  /** Human-readable profile name */
  name: string;
  /** Agent type this profile is for */
  agent: BrowserProfileAgent;
  /** Path to the browser profile directory */
  directory: string;
  /** Current authentication status */
  status: BrowserProfileStatus;
  /** ISO 8601 timestamp of last use (if any) */
  lastUsed?: string;
  /** Login URL for the agent's web interface */
  loginUrl: string;
  /** Username or email associated with the profile */
  username?: string;
}

/**
 * Response from listing browser profiles.
 */
export interface BrowserProfileListResponse {
  /** Array of browser profiles */
  profiles: BrowserProfile[];
}

// =============================================================================
// Snapshot Browser Types
// =============================================================================

/**
 * Filesystem snapshot provider type.
 */
export type FsSnapshotProvider = 'agentharborfs' | 'zfs' | 'btrfs' | 'git' | 'overlay' | 'copy';

/**
 * A filesystem snapshot within a session.
 *
 * Snapshots capture the state of the workspace at a point in time,
 * enabling branching and rollback during agent execution.
 */
export interface FsSnapshot {
  /** Unique snapshot identifier */
  id: string;
  /** Session this snapshot belongs to */
  sessionId: string;
  /** Human-readable snapshot label */
  label: string;
  /** Snapshot provider type */
  provider: FsSnapshotProvider;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** Snapshot size in bytes */
  size?: number;
  /** Whether this snapshot is a branch point */
  isBranchPoint: boolean;
  /** Parent snapshot ID (for tree construction) */
  parentId?: string;
  /** Additional metadata */
  metadata?: Record<string, string>;
}

/**
 * A branch in the snapshot tree.
 */
export interface FsBranch {
  /** Unique branch identifier */
  id: string;
  /** Branch name */
  name: string;
  /** ID of the head snapshot on this branch */
  headSnapshotId: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** Number of snapshots on this branch */
  snapshotCount: number;
}

/**
 * Status of a filesystem snapshot provider.
 */
export interface FsProviderStatus {
  /** Provider type */
  provider: string;
  /** Whether the provider is available and operational */
  available: boolean;
  /** Filesystem mount point */
  mountPoint?: string;
  /** Total storage space in bytes */
  totalSpace?: number;
  /** Used storage space in bytes */
  usedSpace?: number;
  /** Number of snapshots managed by this provider */
  snapshotCount: number;
}

/**
 * Aggregated snapshot browser data for a session.
 */
export interface SnapshotBrowserData {
  /** All snapshots in the session */
  snapshots: FsSnapshot[];
  /** All branches in the session */
  branches: FsBranch[];
  /** Provider status information */
  providerStatus: FsProviderStatus;
  /** ID of the currently active snapshot */
  currentSnapshotId?: string;
}

// =============================================================================
// Arena Types
// =============================================================================

/**
 * Arena category for segmented ELO tracking and leaderboards.
 */
export type ArenaCategory = 'coding' | 'chat' | 'research' | 'deep-thinking';

/**
 * Arena pairing mode that determines how two models are matched.
 *
 * - `high-effort`: Pairs top-tier models (highest ELO)
 * - `balanced`: Pairs models with similar ELO ratings
 * - `low-cost`: Pairs budget-friendly models
 * - `random`: Truly random pairing with no ELO matching
 */
export type ArenaMode = 'high-effort' | 'balanced' | 'low-cost' | 'random';

/**
 * Result of an arena battle vote.
 */
export type ArenaBattleResult = 'model_a' | 'model_b' | 'tie' | 'both_bad';

/**
 * Thinking/reasoning depth level for arena queries.
 *
 * - `instant`: Standard speed, no extended reasoning
 * - `think`: Moderate chain-of-thought
 * - `xthink`: Extended reasoning budget
 * - `deep-think`: Maximum reasoning depth (o3, DeepThink, Grok Heavy)
 */
export type ThinkingLevel = 'instant' | 'think' | 'xthink' | 'deep-think';

/**
 * An arena battle between two anonymized models.
 *
 * Model identities are concealed until the user votes.
 */
export interface ArenaBattle {
  /** Unique battle identifier */
  id: string;
  /** Battle category */
  category: ArenaCategory;
  /** Pairing mode used */
  mode: ArenaMode;
  /** The prompt or question posed to both models */
  prompt: string;
  /** Thinking depth level */
  thinkingLevel: ThinkingLevel;
  /** Model A identity (revealed after vote) */
  modelA: { id: string; name: string; provider: string };
  /** Model B identity (revealed after vote) */
  modelB: { id: string; name: string; provider: string };
  /** Response from Model A */
  responseA: string;
  /** Response from Model B */
  responseB: string;
  /** Vote result (undefined if not yet voted) */
  result?: ArenaBattleResult;
  /** ISO 8601 timestamp of when the vote was cast */
  votedAt?: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
}

/**
 * Request body for starting a new arena battle.
 */
export interface ArenaStartRequest {
  /** The prompt or question to send to both models */
  prompt: string;
  /** Battle category */
  category: ArenaCategory;
  /** Pairing mode */
  mode: ArenaMode;
  /** Thinking depth level */
  thinkingLevel: ThinkingLevel;
  /** Programming language (for coding category) */
  language?: string;
}

/**
 * Request body for voting on an arena battle.
 */
export interface ArenaVoteRequest {
  /** Battle ID to vote on */
  battleId: string;
  /** The vote result */
  result: ArenaBattleResult;
}

/**
 * Response from voting on an arena battle.
 *
 * Reveals the model identities and updated ELO ratings.
 */
export interface ArenaVoteResponse {
  /** Model A display name */
  modelA: string;
  /** Model B display name */
  modelB: string;
  /** New ELO rating for Model A */
  newEloA: number;
  /** New ELO rating for Model B */
  newEloB: number;
}

// =============================================================================
// ELO & Leaderboard Types
// =============================================================================

/**
 * A model's rating and performance statistics within a category.
 */
export interface ModelRating {
  /** Unique model identifier */
  modelId: string;
  /** Human-readable model name */
  modelName: string;
  /** Model provider (e.g., "Anthropic", "OpenAI") */
  provider: string;
  /** Current ELO rating */
  elo: number;
  /** Total number of battles */
  battles: number;
  /** Number of wins */
  wins: number;
  /** Number of losses */
  losses: number;
  /** Number of ties */
  ties: number;
  /** ELO change over the last 7 days */
  trend: number;
}

/**
 * Leaderboard response with ranked model ratings.
 */
export interface LeaderboardResponse {
  /** The category this leaderboard covers */
  category: ArenaCategory;
  /** Model ratings sorted by ELO descending */
  ratings: ModelRating[];
  /** ISO 8601 timestamp of last update */
  lastUpdated: string;
  /** Total number of battles in this category */
  totalBattles: number;
}

/**
 * Filters for querying leaderboard data.
 */
export interface LeaderboardFilters {
  /** Leaderboard category */
  category: ArenaCategory;
  /** Programming language filter (for coding category) */
  language?: string;
  /** Time range filter */
  timeRange?: '7d' | '30d' | 'all';
}

// =============================================================================
// Executor Summary Types (M12)
// =============================================================================

/**
 * Per-OS executor count for the summary badge.
 */
export interface OsExecutorCount {
  /** Total executors registered for this OS */
  total: number;
  /** Executors currently available for this OS */
  available: number;
}

/**
 * Compact executor summary for dashboard badge display.
 *
 * Returned by `GET /api/v1/executors/summary`.
 */
export interface ExecutorSummaryResponse {
  /** Total number of registered executors */
  total: number;
  /** Number of executors currently available for task assignment */
  available: number;
  /** Per-OS breakdown of executor counts (keys: "linux", "macos", "windows") */
  byOs: Record<string, OsExecutorCount>;
  /**
   * On a daemon connected to other servers, each one's own summary, by
   * catalog name; the counts above include those without `error`
   * (DAPP-AREQ3, specs/Agent-Harbor-GUI.md). Absent otherwise.
   */
  servers?: FleetServerExecutorSummary[];
}

/** One connected server's executor summary, relayed by the daemon. */
export interface FleetServerExecutorSummary {
  /** The `[servers.<name>]` catalog name */
  server: string;
  total: number;
  available: number;
  byOs: Record<string, OsExecutorCount>;
  /** Why the server could not be asked; its counts are then not included */
  error?: string;
}

// =============================================================================
// Fleet Availability Types (M12.3)
// =============================================================================

/**
 * Availability information for a single operating system.
 */
export interface OsAvailability {
  /** Operating system identifier (e.g., "linux", "macos", "windows") */
  os: string;
  /** Total number of registered hosts for this OS */
  total: number;
  /** Number of hosts currently available for assignment */
  available: number;
  /** List of available host names for this OS */
  hosts?: string[];
}

/**
 * Query parameters for filtering fleet availability.
 */
export interface FleetAvailabilityQuery {
  /** Filter by operating system (linux, macos, windows) */
  os?: string;
  /** Filter by host status (available, unavailable) */
  status?: string;
  /** Filter by host tag (for future use) */
  tag?: string;
}

/**
 * Response from the fleet availability endpoint.
 *
 * Returned by `GET /api/v1/executors/fleet-availability`.
 */
export interface FleetAvailabilityResponse {
  /** Total number of registered hosts across all OSes */
  totalHosts: number;
  /** Total number of hosts currently available for assignment */
  availableHosts: number;
  /** Per-OS availability breakdown */
  byOs: OsAvailability[];
}

// =============================================================================
// Milestone Progress Types (M13)
// =============================================================================

/**
 * Counts of done vs total deliverables.
 */
export interface DeliverableCounts {
  /** Number of completed deliverables */
  done: number;
  /** Total number of deliverables */
  total: number;
}

/**
 * Counts of verification test results.
 */
export interface VerificationCounts {
  /** Tests with status: passing */
  passing: number;
  /** Tests with status: failing */
  failing: number;
  /** Tests with status: pending */
  pending: number;
}

/**
 * Progress for a single milestone.
 */
export interface MilestoneDetail {
  /** Milestone identifier (e.g., "M0", "M1") */
  id: string;
  /** Milestone title */
  title: string;
  /** Milestone status (e.g., "completed", "planned", "in_progress") */
  status: string;
  /** Deliverable checkbox counts */
  deliverables: DeliverableCounts;
  /** Verification test result counts */
  verifications: VerificationCounts;
}

/**
 * Aggregated summary for a milestone file's progress.
 */
export interface MilestoneSummary {
  /** Total number of milestones in the file */
  totalMilestones: number;
  /** Number of milestones with status: completed */
  completedMilestones: number;
  /** Overall progress percentage (0-100) */
  progressPercent: number;
  /** Title of the current milestone (if any) */
  currentMilestoneTitle?: string;
}

/**
 * Parsed progress from a single `.milestones.org` file.
 */
export interface MilestoneFileProgress {
  /** Relative path of the file within the workspace */
  path: string;
  /** Document title */
  title: string;
  /** Current milestone ID */
  currentMilestone?: string;
  /** Document status */
  status: string;
  /** Last updated date */
  lastUpdated?: string;
  /** Individual milestone entries */
  milestones: MilestoneDetail[];
  /** Aggregated summary */
  summary: MilestoneSummary;
}

/**
 * Summary of a pending feedback request (for the "Feedback Required" badge).
 */
export interface PendingFeedbackItem {
  /** Feedback request ID */
  feedbackId: string;
  /** Type of feedback */
  feedbackType: string;
  /** The question or prompt */
  question: string;
  /** When the feedback was requested (ISO 8601) */
  createdAt: string;
  /** Feedback status */
  status: string;
}

/**
 * Response for `GET /api/v1/tasks/{id}/milestones`.
 */
export interface MilestoneProgressResponse {
  /** The task ID this progress belongs to */
  taskId: string;
  /** Progress parsed from each `.milestones.org` file */
  files: MilestoneFileProgress[];
  /** Pending feedback requests for this task */
  pendingFeedback: PendingFeedbackItem[];
}

// =============================================================================
// Feedback List/Respond Types (REST API)
// =============================================================================

/**
 * Status of a feedback request in its lifecycle.
 */
export type FeedbackStatus = 'pending' | 'answered' | 'expired' | 'withdrawn';

/**
 * Links for feedback request resources.
 */
export interface FeedbackLinks {
  /** Link to this feedback request resource */
  self: string;
  /** Link to respond to this feedback request */
  respond: string;
  /** Link to HTML content (if content_dir is set) */
  content?: string;
}

/**
 * Request body for creating a task-scoped feedback request.
 */
export interface CreateFeedbackRequest {
  /** Type of feedback being requested */
  type?: FeedbackType;
  /** The question or message (optional when `questions` carries the text) */
  question?: string;
  /** Options for multiple choice */
  options?: FeedbackOption[];
  /** Related questions asked together, instead of `options` */
  questions?: FeedbackQuestion[];
  /** Rich media or external resources */
  attachments?: FeedbackAttachment[];
  /** Agent-supplied structured context */
  context?: unknown;
  /**
   * The session that asks. Every feedback request names its session, so an
   * async request is an inbox item of that session; the server refuses a
   * request without it with `400`.
   */
  sessionId: string;
  /** Optional content directory metadata */
  contentDir?: string;
  /** Human-friendly timeout metadata */
  timeout?: string;
  /** Optional expiration timestamp */
  expiresAt?: string;
  /**
   * Free-form tags (specs/Agent-Feedback.md § Tags, AFB-REQ8); the server
   * normalizes them and refuses a list its rules refuse.
   */
  tags?: string[];
  /**
   * The channel to deliver on. Normally omitted: the request returns on the
   * channel its task arrived on; a request with neither is refused.
   */
  origin?: ChannelOrigin;
}

/**
 * Response from creating a feedback request.
 */
export interface CreateFeedbackResponse {
  /** Feedback request ID */
  id: string;
  /** Task ID */
  taskId: string;
  /** Initial feedback status */
  status: FeedbackStatus;
  /** Links to related resources */
  links: FeedbackLinks;
  /** The channel recorded on the request: the one its task arrived on */
  origin?: ChannelOrigin;
  /** How the request was delivered on that channel */
  delivery?: FeedbackChannelDelivery;
}

// =============================================================================
// Channel symmetry (specs/Communication-Channels.md § "Channel Symmetry")
// =============================================================================

/** Channel identifiers of Agent Harbor's own surfaces. */
export type BuiltinChannel = 'cli' | 'webui' | 'rest_api' | 'launcher' | 'tray';

/**
 * The channel a task arrived on: a built-in surface, or a third-party
 * channel type (`telegram`, `slack`, ...) with the conversation and thread.
 */
export interface ChannelOrigin {
  channel: BuiltinChannel | (string & {});
  conversationId?: string;
  threadId?: string;
}

/** One thing a surface can do for a feedback request. */
export type ChannelCapability =
  | 'rich_content'
  | 'attachments'
  | 'annotation'
  | 'interactive_html'
  | 'variant_comparison'
  | 'inline_reply';

/**
 * How a request was delivered on its origin channel: served in full
 * (`request`) or announced with a link to a surface that can serve it
 * (`announcement`) — never flattened to fit.
 */
export interface FeedbackChannelDelivery {
  channel: string;
  mode: 'request' | 'announcement';
  /** What the request needs from a surface */
  needs: ChannelCapability[];
  /** The part of `needs` the channel lacks; empty exactly for `request` */
  unmet: ChannelCapability[];
  /** A surface that serves the request in full */
  link: string;
  state: 'delivered' | 'retracted' | 'failed';
  platformMessageId?: string;
  deliveredAt: string;
  retractedAt?: string;
  retraction?: 'deleted' | 'notice' | 'feed';
  error?: string;
  /**
   * On a `failed` delivery: the send was interrupted or met a temporary
   * channel failure, so the message may still have reached the channel.
   * Withdrawing the request posts a withdrawal notice for it.
   */
  outcomeUnknown?: boolean;
  /** Retraction attempts that failed transiently and are being retried. */
  retractionAttempts?: number;
}

/** One entry of a surface's feed (`GET /api/v1/feedback-deliveries`). */
export interface FeedbackDeliveryFeedItem {
  feedbackId: string;
  taskId: string;
  type: FeedbackType;
  question: string;
  status: FeedbackStatus;
  delivery: FeedbackChannelDelivery;
  /**
   * Present when the request shows a mockup derived from the user's own
   * product: a surface that lists the request shows this disclaimer with it.
   */
  derived?: DerivedMockup;
}

/** `GET /api/v1/feedback-deliveries?channel=` response. */
export interface FeedbackDeliveryFeed {
  channel: string;
  items: FeedbackDeliveryFeedItem[];
}

/**
 * Feedback request details as returned by the REST API list/get endpoints.
 *
 * This is distinct from the existing `FeedbackRequest` type which represents
 * the in-session feedback request structure.
 */
export interface FeedbackResponseItem {
  /** Unique identifier */
  id: string;
  /** Task ID that owns this feedback request */
  taskId: string;
  /** Session ID that created this request */
  sessionId?: string;
  /** Type of feedback being requested */
  type: FeedbackType;
  /** The question or message */
  question: string;
  /** Options for multiple choice */
  options?: FeedbackOption[];
  /** Related questions asked together (specs/Agent-Feedback.md § "Related options") */
  questions?: FeedbackQuestion[];
  /** Rich media or external resources */
  attachments?: FeedbackAttachment[];
  /** Agent-supplied structured context */
  context?: unknown;
  /** Path to content directory */
  contentDir?: string;
  /** Current status */
  status: FeedbackStatus;
  /** User's response (if answered) */
  response?: unknown;
  /** Optional user response comment */
  comment?: string;
  /** Human-friendly timeout metadata */
  timeout?: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** ISO 8601 last update timestamp */
  updatedAt: string;
  /** Optional expiration timestamp */
  expiresAt?: string;
  /** Links to related resources */
  links: FeedbackLinks;
  /** The channel recorded on the request when it was created */
  origin?: ChannelOrigin;
  /** How the request was delivered on its origin channel */
  delivery?: FeedbackChannelDelivery;
  /**
   * The speculative exploration of the request's candidate answers: which
   * answers are being researched while the user thinks, the session exploring
   * each, and what the answer did to them (`specs/Agent-Feedback.md`
   * § "Speculative exploration").
   */
  exploration?: FeedbackExploration;
  /**
   * Set by the server on a request a Manager's event fork creates while it
   * evaluates an inbox item: the item it reframes (specs/REST-Service/API.md
   * § feedback requests; specs/Manager-Agent.md FM-REQ55). Not sent by the
   * server yet (API.md: not built); the WebUI's stand-ins send it.
   */
  reframes?: FeedbackReframes;
  /** The request's tags (AFB-REQ8); `[]` (or absent, from an older server) when it has none. */
  tags?: string[];
}

/**
 * The body of `PATCH /api/v1/tasks/{taskId}/feedback/{feedbackId}/tags` and
 * `PATCH /api/v1/sessions/{sessionId}/feedback/{requestId}/tags`, applied
 * `clear` or `set`, then `remove`, then `add` (specs/Agent-Feedback.md § Tags).
 */
export interface FeedbackTagsChange {
  add?: string[];
  remove?: string[];
  set?: string[];
  clear?: boolean;
}

/** The answer of the tags routes: the tags the request carries after the change. */
export interface FeedbackTagsResponse {
  id: string;
  taskId: string;
  sessionId?: string;
  tags: string[];
}

/** The original item a Manager's reframed question stands for. */
export interface FeedbackReframes {
  inboxItemId: string;
  /** The session that asked the original question. */
  sessionId: string;
  /** The original feedback request, when the item had one. */
  requestId?: string;
}

/** What became of one candidate answer's speculative exploration. */
export type ExplorationState = 'queued' | 'exploring' | 'kept' | 'pruned';

/** One candidate answer under exploration. */
export interface ExploredAnswer {
  /** The id of one of the request's options. */
  answer: string;
  /** The session exploring it; absent while queued. */
  sessionId?: string;
  /** What became of the exploration. */
  state: ExplorationState;
  /**
   * On a kept answer: the session continuing its research under the narrowed
   * brief, in the workspace the explorer held.
   */
  continuationId?: string;
}

/**
 * The speculation a feedback request carries, recorded on the request so it
 * stays readable after the sessions it names exit.
 *
 * Written with `PUT /api/v1/tasks/{id}/feedback/{fid}/exploration`.
 */
export interface FeedbackExploration {
  /** At most this many answers are `exploring` at once; the excess is `queued`. */
  maxConcurrent: number;
  /** The candidate answers, in the order the explorer took them up. */
  answers: ExploredAnswer[];
}

/**
 * Response from listing feedback requests for a task.
 *
 * Returned by `GET /api/v1/tasks/{id}/feedback`.
 */
export interface FeedbackListResponse {
  /** Task ID that owns these feedback requests */
  taskId: string;
  /** List of feedback requests */
  items: FeedbackResponseItem[];
  /** Total number of feedback requests for this task */
  total: number;
}

/**
 * Request body for submitting a response to a feedback request.
 */
export interface RespondToFeedbackRequest {
  /** The user's response value */
  response: unknown;
  /** Optional user response comment */
  comment?: string;
}

/**
 * Response from submitting a feedback response.
 *
 * Returned by `POST /api/v1/tasks/{id}/feedback/{fid}/respond`.
 */
export interface RespondToFeedbackResponse {
  /** Feedback request ID */
  id: string;
  /** Task ID */
  taskId: string;
  /** New status (should be "answered") */
  status: FeedbackStatus;
  /** Human-readable message */
  message?: string;
  /** Stored response payload */
  response: unknown;
  /** Optional user response comment */
  comment?: string;
  /**
   * `false` when the server took the request but could not deliver the answer;
   * the client throws `AnswerNotAcceptedError` for it, so a caller never sees it.
   */
  accepted?: boolean;
  /** Why the answer was not accepted (a machine-readable code), with `accepted: false`. */
  reason?: string;
}

// =============================================================================
// Sudo Broker Approval Types (M5/M6 — Configurable Sudo Broker)
// =============================================================================

/**
 * Scope at which a sudo decision is persisted. Mirrors the broker's
 * `PolicyScope` and the REST contract's `SudoPolicyScope`
 * (`crates/ah-rest-api-contract/src/sudo.rs`).
 */
export type SudoPolicyScope = 'session' | 'user' | 'project' | 'organization';

/**
 * A decision about a pending sudo approval. Mirrors the broker's `Decision`
 * and the REST contract's `SudoDecision`.
 *
 * Serialized as an internally-tagged object with an `action` discriminator,
 * e.g. `{ "action": "allow" }` or
 * `{ "action": "allow-persist", "scope": "session" }`.
 */
export type SudoDecision =
  | { action: 'allow' }
  | { action: 'deny' }
  | { action: 'allow-persist'; scope: SudoPolicyScope }
  | { action: 'deny-persist'; scope: SudoPolicyScope };

/**
 * Verified credentials of the requesting peer, surfaced read-only to the
 * approval UI. Mirrors the broker's `PeerIdentity` / contract `SudoRequester`.
 */
export interface SudoRequester {
  /** POSIX uid of the requesting process, when known. */
  uid?: number;
  /** POSIX gid of the requesting process, when known. */
  gid?: number;
  /** Windows token SID string, when applicable. */
  sid?: string;
}

/**
 * A pending sudo approval surfaced to REST clients. Mirrors the broker's
 * `SudoApprovalRequest` and the REST contract's `SudoApproval`.
 *
 * The `requester` is the verified peer identity captured by the broker
 * transport, never anything the agent reports.
 */
export interface SudoApproval {
  /** Broker-assigned request id, unique within the session. */
  id: number;
  /** Session identifier for the broker instance. */
  sessionId: string;
  /** Verified credentials of the requesting peer. */
  requester: SudoRequester;
  /** Canonical target command string (program + args, shell-quoted). */
  command: string;
  /** Optional human-supplied reason (from `request-sudo --reason`). */
  reason?: string;
  /** Working directory of the requesting process. */
  cwd: string;
  /** Identity the command would run as ("root" / user name). */
  runAs: string;
  /**
   * Whether the broker is already armed (no password needed). When `false`,
   * the surface should collect a password that arms the fallback backend.
   */
  armed: boolean;
}

/**
 * Response body for `GET /api/v1/sessions/{id}/sudo-approvals`.
 */
export interface SudoApprovalListResponse {
  /** Currently-pending (unresolved) sudo approvals, ordered by request id. */
  items: SudoApproval[];
}

/**
 * Request body for
 * `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`.
 *
 * Carries the {@link SudoDecision} to apply and, when the broker is unarmed and
 * the decision is an approval, an OPTIONAL transient credential (e.g. a
 * password) used to arm the fallback `sudo -v` backend. The credential is NEVER
 * persisted, logged, or audited — it rides out-of-band of the decision exactly
 * as the broker's `ApprovalOutcome.credential` slot defines.
 */
export interface ResolveSudoApprovalRequest {
  /** The decision to apply (allow/deny, optionally persisted). */
  decision: SudoDecision;
  /**
   * Optional transient credential to arm the fallback backend. `undefined` when
   * already armed or running via the root daemon. Never persisted/logged.
   */
  credential?: string;
}

/**
 * Response body for the sudo-approval decision endpoint.
 */
export interface ResolveSudoApprovalResponse {
  /** The request id that was resolved. */
  id: number;
  /**
   * Whether a pending request with this id was found and resolved. `false`
   * when the id was unknown or already resolved.
   */
  resolved: boolean;
}

// =============================================================================
// Egress (Domain) Broker Approval Types (EG1 — Configurable Egress Broker)
// =============================================================================

/**
 * The scope at which a domain decision is persisted. Mirrors `SudoPolicyScope`
 * and the broker's `PolicyScope`.
 */
export type DomainPolicyScope = 'session' | 'user' | 'project' | 'organization';

/**
 * A decision about a pending domain approval. Mirrors the broker's `Decision`.
 * Unlike {@link SudoDecision} it never carries a credential — a domain grant
 * needs no OS credential.
 */
export type DomainDecision =
  | { action: 'allow' }
  | { action: 'deny' }
  | { action: 'allow-persist'; scope: DomainPolicyScope }
  | { action: 'deny-persist'; scope: DomainPolicyScope };

/** Verified credentials of the requesting peer (read-only to the approval UI). */
export interface DomainRequester {
  uid?: number;
  gid?: number;
  sid?: string;
}

/**
 * A pending domain approval surfaced to REST clients. Mirrors the broker's
 * `DomainApprovalRequest`: it carries the requested `host` instead of a command
 * and has no `runAs`/`armed` fields (a domain grant needs no OS credential).
 */
export interface DomainApproval {
  id: number;
  sessionId: string;
  requester: DomainRequester;
  /** The fully-qualified hostname the agent is requesting egress to. */
  host: string;
  reason?: string;
  cwd: string;
}

/** Response body for `GET /sessions/{id}/domain-approvals`. */
export interface DomainApprovalListResponse {
  items: DomainApproval[];
}

/**
 * Request body for `POST /sessions/{id}/domain-approvals/{rid}/decision`.
 * Carries only the decision — a domain grant needs no credential.
 */
export interface ResolveDomainApprovalRequest {
  decision: DomainDecision;
}

/** Response body for the domain-approval decision endpoint. */
export interface ResolveDomainApprovalResponse {
  /** The request id that was resolved. */
  id: number;
  /**
   * Whether a pending request with this id was found and resolved. `false`
   * when the id was unknown or already resolved.
   */
  resolved: boolean;
}

// =============================================================================
// Interactive Login Request Types
// =============================================================================
//
// A `LoginRequest` is a first-class durable resource — a login-specific sibling
// of the feedback request — that turns a missing/expired provider session into
// a user-visible, resumable Inbox task. These types mirror the Rust contract in
// `crates/ah-rest-api-contract/src/types.rs` (the M0 `LoginStatus` /
// `LoginRequest` / transition shapes). See
// `specs/Interactive-Login-Requests.md`.

/**
 * Status of a login request in its lifecycle.
 *
 * Mirrors {@link FeedbackStatus} with `answered` replaced by `completed`: a
 * login request is `pending` while the browser surface is alive and the
 * requester is blocked, and resolves to exactly one of the three terminal
 * states.
 */
export type LoginStatus = 'pending' | 'completed' | 'expired' | 'withdrawn';

/** Kind of live login surface embedded in the WebUI card. */
export type LoginSurfaceKind = 'localDesktop' | 'remoteView';

/**
 * The viewer-reachable surface descriptor attached to a `LoginRequest`.
 *
 * For a `remoteView` surface the `webClientUrl` is the request-scoped,
 * same-origin `/novnc/{request_id}/…` proxy path the WebUI loads in an
 * `<iframe>`; for a `localDesktop` surface it is the top-level-window handoff.
 * The surface is alive for exactly as long as the request is `pending`.
 */
export interface LoginSurface {
  /** Whether the surface is a local top-level window or a remote noVNC view. */
  kind: LoginSurfaceKind;
  /**
   * Request-scoped, same-origin noVNC web-client URL to load in an `<iframe>`
   * for a `remoteView` surface (e.g. `/novnc/{request_id}/vnc.html?...`).
   * Present only while the request is `pending` and a viewer endpoint is
   * reachable.
   */
  webClientUrl?: string;
}

/** Links for login request resources. */
export interface LoginRequestLinks {
  /** Link to this login request resource. */
  self: string;
  /** Link to transition (complete/withdraw) this login request. */
  transition: string;
}

/**
 * A durable login request surfaced to REST clients. Mirrors the Rust
 * `LoginRequest` record. The WebUI blocked-bucket "LOGIN REQUIRED" card keys off
 * this resource (correlated to the `LoginRequired` event by `id`).
 */
export interface LoginRequest {
  /** Stable request id; the registry key for the owned surface. */
  id: string;
  /** Target chat service to sign into (`chatgpt` / `gemini` / `claude` / …). */
  provider: string;
  /** Current status of this login request. */
  status: LoginStatus;
  /** Optional owning task (absent for a bare `ah ask`). */
  taskId?: string;
  /** Optional parked session to resume through `Session::deliver`. */
  sessionId?: string;
  /** Identity permitted to drive the surface (WebUI session/user owner). */
  owner?: string;
  /**
   * The live surface descriptor. In M3 this may be a structured
   * {@link LoginSurface} (preferred) or, for backwards-compatibility with the
   * M0 placeholder record, an opaque string.
   */
  surface?: LoginSurface | string;
  /** The managed automation profile the login must land in. */
  profilePath: string;
  /** ISO 8601 timestamp when this request was created. */
  createdAt: string;
  /** ISO 8601 timestamp when this request reached a terminal state. */
  completedAt?: string;
  /** Optional generous outer bound (ISO 8601). */
  expiresAt?: string;
  /**
   * Inline carry/verification error surfaced on the card while the request
   * stays `pending` (the login succeeded in the surface but the automation
   * profile has not confirmed). Absent unless a carry failure occurred.
   */
  error?: string;
  /** Links to related resources. */
  links: LoginRequestLinks;
}

/** Response body for `GET /api/v1/login-requests`. */
export interface LoginRequestListResponse {
  /** List of login requests. */
  items: LoginRequest[];
  /** Total number of login requests returned. */
  total: number;
}

/**
 * Request body for transitioning a login request to a terminal state.
 * `POST /api/v1/login-requests/{id}/transition`. Only `pending` may transition;
 * the target must be one of `completed` / `expired` / `withdrawn`.
 */
export interface TransitionLoginRequest {
  /** Target terminal status. */
  status: LoginStatus;
}

/** Response body for a login request transition. */
export interface TransitionLoginResponse {
  /** Login request id. */
  id: string;
  /** New status. */
  status: LoginStatus;
  /** Human-readable message about the operation result. */
  message?: string;
}

/**
 * Request body for creating a top-level login request.
 * `POST /api/v1/login-requests`. Creating a `pending` request provisions a live
 * login surface (a real system Chromium) that the WebUI presents to the viewer;
 * mirrors the Rust `CreateLoginRequest` contract.
 */
export interface CreateLoginRequest {
  /** Target chat service to sign into (`chatgpt` / `gemini` / `claude` / …). */
  provider: string;
  /** The managed automation profile the login must land in. */
  profilePath: string;
  /** Optional owning task (absent for a bare, standalone account add). */
  taskId?: string;
  /** Optional parked session to resume through `Session::deliver`. */
  sessionId?: string;
  /** Optional generous outer bound (ISO 8601). Absent = alive while waited on. */
  expiresAt?: string;
  /** What this login is for (default `session_only`). */
  purpose?: LoginPurpose;
  /** Autonomy level for unattended re-auth (default `human_always`). */
  autonomy?: LoginAutonomy;
  /** Hard-credential factors to enroll (default: none = session only). */
  enroll?: EnrollFactor[];
}

/** What a login request is ultimately for. Mirrors the Rust `LoginPurpose`. */
export type LoginPurpose = 'session_only' | 'persistent_account' | 'mint_issued_token';

/** Autonomy level for unattended re-auth. Mirrors the Rust `LoginAutonomy`. */
export type LoginAutonomy = 'human_always' | 'stored_factors' | 'plus_email' | 'plus_sms';

/** A hard-credential factor AH enrolls for unattended re-auth. */
export type EnrollFactor = 'passkey' | 'totp' | 'email_channel';

/** The "keep signed in automatically" grant for a provider. */
export interface KeepSignedInCapability {
  /** Whether unattended re-authentication is possible for this provider. */
  available: boolean;
  /** Enrollment methods, most-autonomous first. */
  methods?: EnrollFactor[];
  /** The method selected by default when the grant is checked. */
  default?: EnrollFactor;
}

/** The "mint a long-lived token" grant for a provider. */
export interface IssuedTokenCapability {
  /** Whether this provider supports minting a long-lived issued token. */
  available: boolean;
  /** Human label, e.g. "setup-token" / "API key". */
  label?: string;
  /** Approximate lifetime, e.g. "~1 year". */
  lifetime?: string;
  /** Whether this is the recommended path for the provider. */
  recommended?: boolean;
}

/**
 * Per-provider login capabilities that drive the Add-account consent UX.
 * `GET /api/v1/login-capabilities/{provider}`. Mirrors the Rust
 * `LoginCapabilitiesResponse`.
 */
export interface LoginCapabilitiesResponse {
  /** The provider these capabilities describe. */
  provider: string;
  /** Human display name (e.g. "ChatGPT"). */
  displayName: string;
  /** Benefit bullets shown under the headline. */
  benefits?: string[];
  /** The "keep this account signed in automatically" grant. */
  keepSignedIn: KeepSignedInCapability;
  /** The "create a long-lived access token" grant. */
  issuedToken: IssuedTokenCapability;
  /** Plain-language notice when a grant is unavailable (e.g. Google/DBSC). */
  notice?: string;
  /** The autonomy level applied when "keep signed in" is checked. */
  defaultAutonomy: LoginAutonomy;
  /**
   * The ways to add an account, most preferred first. Absent from an older
   * server: read absence as an empty list (specs/Account-Onboarding.md).
   */
  onboardingMethods?: OnboardingMethod[];
}

/**
 * How an onboarding method obtains a credential. Mirrors the Rust
 * `OnboardingMethodKind`; a kind the server does not know arrives as
 * `unsupported`. A client must also treat any other string as unsupported,
 * because a newer server may add kinds.
 */
export type OnboardingMethodKind =
  | 'api_key'
  | 'setup_token'
  | 'oauth_device'
  | 'cli_login'
  | 'browser_session'
  | 'unsupported';

/** The credential kind a method produces. Mirrors `ah_credentials::CredentialKind`. */
export type OnboardingCredentialKind =
  | 'static-key'
  | 'long-lived-issued-token'
  | 'rotating-token'
  | 'browser-session';

/** Where the sealed credential lives; derived from the credential kind. */
export type OnboardingCustody = 'shared' | 'executor-scoped';

/** One input an onboarding method collects. */
export interface OnboardingField {
  /** Stable field name sent back in the submission (`api_key`, `group_id`). */
  name: string;
  /** Human label. */
  label: string;
  /** Whether the submission must carry a non-blank value. */
  required: boolean;
  /** A secret is never rendered, logged or returned. */
  secret: boolean;
  /** Advisory client-side sanity pattern; the server's probe is the real check. */
  pattern?: string;
  /** Where the user finds this value on the provider's dashboard. */
  helpUrl?: string;
}

/** One provider the Add-account picker lists. Mirrors the Rust `LoginProviderSummary`. */
export interface LoginProviderSummary {
  /** The canonical provider key (`claude`, `minimax`, …). */
  provider: string;
  /** Human display name. */
  displayName: string;
  /** The kind of the provider's preferred onboarding method. */
  preferredMethod?: OnboardingMethodKind;
}

/** `GET /api/v1/login-capabilities` response: every provider the server can onboard. */
export interface LoginProvidersResponse {
  providers: LoginProviderSummary[];
}

/**
 * `POST /api/v1/accounts` request: add an account with a key-shaped method
 * (specs/Account-Onboarding.md OB5). `fields` carries the method's declared
 * fields by name, secrets included; the server never echoes them. Mirrors the
 * Rust `CreateAccountRequest`.
 */
export interface CreateAccountRequest {
  /** The provider (`kimi`, `kimi-platform`, `zai`, `minimax`). */
  provider: string;
  /** The method (`api_key`, or `setup_token` for Claude); the provider's preferred one when absent. `setup_token` stores a pasted `token` and never starts the provider CLI. */
  method?: string;
  /** The account label; the provider key when absent. */
  label?: string;
  /** The method's fields by name (`api_key`, `group_id`, `token`). */
  fields: Record<string, string>;
  /** Check the key with the provider first (default true). */
  probe?: boolean;
  /** Replace a different key already stored under the label. */
  replace?: boolean;
}

/** How a submitted key was checked. Mirrors the Rust `AccountProbeView`. */
export type AccountProbeView =
  | { status: 'verified'; windows: number; limitsKnown: boolean }
  | { status: 'unverified' }
  | { status: 'unchanged' };

/** `POST /api/v1/accounts` response; never contains a field value. */
export interface CreateAccountResponse {
  label: string;
  provider: string;
  accountId: string;
  method: string;
  credentialKind: string;
  probe: AccountProbeView;
  changed: boolean;
}

/** One way to add an account for a provider. Mirrors the Rust `OnboardingMethod`. */
export interface OnboardingMethod {
  /** How the credential is obtained. */
  kind: OnboardingMethodKind;
  /** The credential kind this method produces. */
  credentialKind: OnboardingCredentialKind;
  /** Where the credential is sealed. */
  custody: OnboardingCustody;
  /** Whether front ends default to this method (exactly one per provider). */
  preferred?: boolean;
  /** What the provider's dashboard calls the credential. */
  label: string;
  /** The page that mints the credential (re-mint and upgrade guidance). */
  helpUrl?: string;
  /** The inputs to collect, in display order. */
  fields?: OnboardingField[];
}

/** Response body for `POST /api/v1/login-requests`. */
export interface CreateLoginResponse {
  /** Unique identifier for the created login request. */
  id: string;
  /** Target provider to sign into. */
  provider: string;
  /** Current status (initially `pending`). */
  status: LoginStatus;
  /** Links to related resources. */
  links: LoginRequestLinks;
}

/**
 * Viewer-environment hints for surface selection.
 * Query params for `GET /api/v1/login-requests/{id}/surface`.
 */
export interface LoginSurfaceViewerQuery {
  /** The viewer is opening the item on the Agent Harbor host itself. */
  onAhHost?: boolean;
  /** The viewer's environment has a usable interactive display server. */
  hasLocalDisplay?: boolean;
}

/**
 * Response body describing the surface a viewer should present for a login
 * request. `GET /api/v1/login-requests/{id}/surface`. For a `remote_view`
 * surface `handle` is the request-scoped, same-origin `/novnc/{id}/…` path to
 * load in an `<iframe>`; for `local_desktop` it is absent (window handoff).
 */
export interface LoginSurfaceResponse {
  /** The owning login request id (the surface registry key). */
  requestId: string;
  /** Surface kind decided for this viewer (`local_desktop` | `remote_view`). */
  kind: 'local_desktop' | 'remote_view';
  /** The viewer-reachable handle (a `/novnc/…` path), or absent for a handoff. */
  handle?: string;
}

/** A hard credential a login request's enrollment can establish. */
export type LoginEnrollmentFactor = 'passkey' | 'totp' | 'email_channel' | 'setup_token';

/** Where one requested credential stands. */
export type LoginEnrollmentFactorState = 'pending' | 'established' | 'failed';

/** One credential's state in a login request's enrollment (metadata only). */
export interface LoginEnrollmentFactorStatus {
  /** Which credential. */
  factor: LoginEnrollmentFactor;
  /** Where it stands. */
  status: LoginEnrollmentFactorState;
}

/**
 * The enrollment step of a login request.
 * `GET /api/v1/login-requests/{id}/enrollment`. Metadata only: never a seed,
 * code, key, token, credential id or mailbox address. The ceremonies run on the
 * host that holds the account's browser profile and vault (never in the
 * server); `command` is what to run there.
 */
export interface LoginEnrollmentStatusResponse {
  /** The login request id. */
  requestId: string;
  /** `none` (nothing recorded), `pending` (something is not established) or `complete`. */
  state: 'none' | 'pending' | 'complete';
  /** The provider the account is for (empty when `state` is `none`). */
  provider: string;
  /** The command to run on the profile's host; absent when nothing is pending. */
  command?: string;
  /** One entry per requested credential, in the order they run. */
  factors: LoginEnrollmentFactorStatus[];
}

// ===========================================================================
// Session-Sharing M9 — Moderated Driving (Suggest-and-Approve)
// ===========================================================================
//
// The proposal → approval → deliver pipeline. A `suggest`-mode participant
// submits a proposal that is NOT delivered to the agent; it is held as a
// pending `Suggestion` for an approver, who approves (verbatim or with an
// `editedBody`) or dismisses it. Mirrors the Rust
// `ah_rest_api_contract::suggestions` types. See
// `specs/Session-Sharing.md` §"Moderated Driving (Suggest-and-Approve)".

/**
 * Lifecycle status of a moderated-driving proposal.
 * - `pending`   Awaiting an approval decision; never in the agent's context.
 * - `approved`  Approved (verbatim or edited) and delivered to the agent.
 * - `dismissed` Dismissed by an approver; never delivered.
 * - `expired`   The approval window lapsed without a decision.
 */
export type SuggestionStatus = 'pending' | 'approved' | 'dismissed' | 'expired';

/**
 * A moderated-driving proposal surfaced to REST clients. Mirrors the Rust
 * `Suggestion` record. The WebUI approver card keys off this resource.
 */
export interface Suggestion {
  /** Stable proposal id. */
  id: string;
  /** The session the proposal targets. */
  sessionId: string;
  /** Resolved suggester identity (attribution). */
  suggesterId: string;
  /** Suggester kind (`user` / `guest` / `agent` / …). */
  suggesterKind: string;
  /** Human-readable suggester display name for attribution. */
  suggesterDisplay: string;
  /** The proposed message body (as submitted). */
  body: string;
  /** Optional org-context request category the proposal is scoped to. */
  category?: string;
  /** Current lifecycle status. */
  status: SuggestionStatus;
  /** The edited body delivered instead of `body`, when edit-and-approved. */
  editedBody?: string;
  /** The approver who decided the proposal, when resolved. */
  decidedBy?: string;
  /** The dismiss reason, when dismissed. */
  reason?: string;
  /** Unix-epoch seconds when the proposal was created. */
  createdAt: number;
}

/**
 * Request body for `POST /api/v1/sessions/{id}/suggestions` (submit a
 * proposal). The suggester identity is resolved server-side; the body carries
 * only the content.
 */
export interface SubmitSuggestionRequest {
  /** The proposed message (aliased `body` server-side for that name). */
  input: string;
  /** Optional display-name override for the suggester's attribution. */
  displayName?: string;
  /** Optional org-context request category the proposal is scoped to. */
  category?: string;
}

/** Response body for a submitted proposal. */
export interface SubmitSuggestionResponse {
  /** The persisted proposal. */
  suggestion: Suggestion;
  /** `true` when the policy auto-approved on submit (delivered immediately). */
  autoApproved: boolean;
  /** The host-generated attribution the agent saw, when auto-approved. */
  attribution?: string;
}

/** Response body for `GET /api/v1/sessions/{id}/suggestions` (list). */
export interface ListSuggestionsResponse {
  /** The proposals matching the query (pending unless `?status=` overrides). */
  suggestions: Suggestion[];
}

/**
 * Request body for `POST /suggestions/{sid}/approve`. An `editedBody` turns the
 * approve into **edit-and-approve** (deliver the edited text instead).
 */
export interface ApproveSuggestionRequest {
  /** The edited message to deliver instead of the original proposal. */
  editedBody?: string;
}

/** Request body for `POST /suggestions/{sid}/dismiss`. */
export interface DismissSuggestionRequest {
  /** Optional reason returned to the suggester. */
  reason?: string;
}

/** Response body for a resolved proposal (approve / edit-and-approve / dismiss). */
export interface ResolveSuggestionResponse {
  /** The updated proposal. */
  suggestion: Suggestion;
  /** `true` when the resolution delivered a message to the agent. */
  delivered: boolean;
  /** The host-generated nested attribution the agent saw, when delivered. */
  attribution?: string;
}

/** Request body for the batch approve / dismiss endpoints. */
export interface BatchResolveRequest {
  /** The proposal ids to resolve. */
  ids: string[];
  /** A shared dismiss reason (dismiss batch only). */
  reason?: string;
}

/** One failed entry in a batch resolve. */
export interface BatchFailure {
  /** The proposal id that failed. */
  id: string;
  /** A short human-readable reason. */
  reason: string;
}

/** Response body for a batch approve / dismiss. */
export interface BatchResolveResponse {
  /** The proposals successfully resolved. */
  resolved: Suggestion[];
  /** Ids that could not be resolved, paired with a short reason. */
  failed: BatchFailure[];
}

/**
 * Metadata for one feedback content file.
 */
export interface FeedbackContentFile {
  /** Relative path within the feedback content directory */
  path: string;
  /** File size in bytes */
  sizeBytes: number;
  /** Server-derived trusted MIME type */
  contentType: string;
  /** Weak content identifier */
  etag: string;
  /** Optional last-modified timestamp */
  lastModified?: string;
}

/**
 * Response from listing feedback content files.
 */
export interface FeedbackContentListResponse {
  /** Feedback request ID */
  feedbackId: string;
  /** Task ID */
  taskId: string;
  /** Files under the feedback content directory */
  items: FeedbackContentFile[];
  /** Total number of files */
  total: number;
  /** Aggregate size in bytes */
  totalSizeBytes: number;
}

/**
 * Response from uploading feedback content.
 */
export interface FeedbackContentPutResponse {
  /** Stored file metadata */
  file: FeedbackContentFile;
}

// =============================================================================
// Semantic Search Types
// =============================================================================

/**
 * Status of a workspace's semantic index.
 *
 * Returned by `GET /api/v1/semantic-search/status`.
 */
export interface SemanticSearchStatusResponse {
  /** Whether the semantic index exists */
  exists: boolean;
  /** Number of indexed documents (if index exists) */
  documentCount?: number;
  /** Path to the database file */
  dbPath: string;
}

/**
 * Request body for semantic search.
 */
export interface SemanticSearchRequest {
  /** Path to the workspace directory */
  workspacePath: string;
  /** Search query string */
  query: string;
  /** Optional document type filters */
  docTypes?: string[];
  /** Maximum number of results */
  limit?: number;
}

/**
 * Metadata about an indexed document.
 */
export interface DocumentMeta {
  /** Unique identifier (typically the relative file path) */
  id: string;
  /** Path to the source file */
  sourcePath: string;
  /** Document type */
  docType: string;
  /** Human-readable title */
  title: string;
  /** ISO 8601 timestamp of last modification */
  lastModified: string;
  /** Optional tags */
  tags: string[];
}

/**
 * How a search result was matched.
 */
export type MatchType = 'keyword' | 'semantic' | 'hybrid';

/**
 * A search result with relevance scoring.
 */
export interface RankedResult {
  /** The matched document's metadata */
  document: DocumentMeta;
  /** Fused relevance score (0.0-1.0) */
  score: number;
  /** Best-matching text excerpt */
  snippet: string;
  /** How this result was matched */
  matchType: MatchType;
}

/**
 * Response from semantic search.
 *
 * Returned by `POST /api/v1/semantic-search`.
 */
export interface SemanticSearchResponse {
  /** Ranked search results */
  results: RankedResult[];
  /** The query that was searched */
  query: string;
  /** Total number of indexed documents */
  documentCount: number;
}

// =============================================================================
// Task Diff Types
// =============================================================================

/**
 * Response for `GET /api/v1/tasks/{id}/diff`.
 *
 * Returns the accumulated git diff for a task's workspace.
 */
/**
 * A single research thread, representing a session within a task.
 */
export interface ResearchThread {
  /** Session ID */
  id: string;
  /** The session prompt / research query */
  query: string;
  /** Thread status */
  status: 'active' | 'completed';
}

/**
 * Response for the research threads endpoint.
 *
 * Returns sessions associated with a task represented as research threads.
 */
export interface ResearchThreadsResponse {
  /** List of research threads for the task */
  threads: ResearchThread[];
}

// =============================================================================
// Feature Catalog
// =============================================================================

/**
 * A single feature entry in the feature catalog.
 */
export interface FeatureEntry {
  /** Unique identifier for the feature */
  id: string;
  /** Human-readable feature name */
  name: string;
  /** Description of the feature */
  description: string;
  /** Feature status */
  status: 'proposed' | 'approved' | 'in_progress' | 'completed' | 'deferred';
  /** Priority level (P1 through P10) */
  priority: string;
  /** Complexity estimate */
  complexity: string;
  /** IDs of features this feature depends on */
  depends_on: string[];
}

/**
 * Counts of features grouped by status.
 */
export interface FeatureStatusCounts {
  proposed: number;
  approved: number;
  in_progress: number;
  completed: number;
  deferred: number;
}

/**
 * Response for the feature catalog endpoint.
 */
export interface FeatureCatalogResponse {
  /** List of features in the feature catalog */
  features: FeatureEntry[];
  /** Total number of features */
  total: number;
  /** Feature counts grouped by status */
  by_status: FeatureStatusCounts;
}

/**
 * Response for conversation export endpoint.
 *
 * Returns a session's conversation serialized in the requested format.
 */
export interface ConversationExportResponse {
  /** Export format used (e.g. "markdown") */
  format: string;
  /** Rendered content in the requested format */
  content: string;
  /** Session ID */
  session_id: string;
}

/**
 * Supported formats for downloadable conversation export documents.
 */
export type ConversationExportDownloadFormat = 'markdown' | 'html' | 'pdf';

/**
 * Raw downloadable conversation export document.
 *
 * HTML and PDF responses are returned directly by the server with no JSON
 * envelope. Markdown is converted from the legacy JSON envelope for download
 * helpers while preserving the existing `exportConversation()` API.
 */
export interface ConversationExportDocument {
  /** Exported content as a browser Blob */
  blob: Blob;
  /** MIME type returned by the server or synthesized for markdown */
  contentType: string;
  /** Suggested filename from Content-Disposition or fallback */
  filename: string;
  /** Session ID from response header or envelope */
  sessionId: string;
  /** Export format from response header or envelope */
  format: ConversationExportDownloadFormat;
  /** Raw Content-Disposition header, when present */
  contentDisposition?: string;
  /** Raw response headers for HTML/PDF downloads */
  headers?: Headers;
}

// =============================================================================
// User Preferences Types
// =============================================================================

/**
 * User preferences stored server-side.
 *
 * All fields are optional to support partial updates (merge semantics).
 */
export type OpenIdePreference = 'vscode' | 'cursor' | 'windsurf';
export type VoiceAudioModePreference = 'push-to-talk' | 'hold-to-talk' | 'always-on';
export type VoiceScreenContextModePreference =
  | 'off'
  | 'metadata'
  | 'screenshot-ocr'
  | 'vision-summary';

export interface UserVoicePreferences {
  /** Browser microphone capture mode */
  audio_mode?: VoiceAudioModePreference;
  /** Selected configured TTS engine id */
  tts_engine_id?: string;
  /** Selected configured TTS voice id */
  tts_voice_id?: string;
  /** Always-on leader phrase */
  leader_phrase?: string;
  /** Always-on wake phrase suffix */
  wake_phrase?: string;
  /** Screen/window context capture level */
  screen_context_mode?: VoiceScreenContextModePreference;
  /** Explicit flag for whether always-on listening is enabled */
  always_on_enabled?: boolean;
}

export interface UserPreferences {
  /** Auto-show inbox when tasks need input */
  auto_show_inbox?: boolean;
  /** Last selected agent configuration (opaque JSON blob) */
  agent_selection?: unknown;
  /** Theme preference (e.g. "light", "dark", "system") */
  theme?: string;
  /** The WebUI's motion setting (`ui.motion`): "system", "on" or "off" */
  motion?: string;
  /** The WebUI's motion speed (`ui.motionSpeed`): "slow", "normal" or "fast" */
  motion_speed?: string;
  /** Preferred IDE for local `agent-harbor://task/...` Open IDE actions */
  open_ide_preference?: OpenIdePreference;
  /** Persisted WebUI voice settings */
  voice_preferences?: UserVoicePreferences;
  /**
   * The WebUI's **Show real cost** choice (WPAR-AREQ1): the cost and spending-rate
   * chips show the real figure when `true` and the API-equivalent one when `false`.
   * Unset reads as `true`.
   */
  show_real_cost?: boolean;
}

/**
 * Returns the accumulated git diff for a task's workspace.
 */
export interface TaskDiffResponse {
  /** The task ID */
  taskId: string;
  /** Absolute path to the workspace directory */
  workspacePath: string;
  /** Full unified diff */
  diff: string;
  /** Short stat summary */
  stat: string;
  /** Number of files changed */
  filesChanged: number;
  /** Total lines added */
  linesAdded: number;
  /** Total lines removed */
  linesRemoved: number;
  /** List of untracked files */
  untrackedFiles: string[];
}

// =============================================================================
// AgentHarborFS Snapshot Types
// =============================================================================

export interface ListSnapshotsQuery {
  workspacePath?: string;
  sessionId?: string;
  branchId?: string;
}

export interface CreateSnapshotRequest {
  workspacePath?: string;
  sessionId?: string;
  branchId?: string;
  name?: string;
}

export interface SnapshotReference {
  kind: 'snapshot';
  id: string;
  contentId: string;
}

export interface SessionForkPoint {
  parentSessionId: string;
  momentId?: string;
  snapshot: SnapshotReference;
  branchId?: string;
}

export interface SnapshotMetadata {
  id: string;
  contentId: string;
  algorithm: string;
  rootHash: string;
  sizeBytes: number;
  workspacePath: string;
  sessionId?: string;
  branchId?: string;
  name?: string;
  createdAt: string;
}

export interface ListSnapshotsResponse {
  snapshots: SnapshotMetadata[];
}

export interface DeleteSnapshotResponse {
  id: string;
  contentId: string;
  deleted: boolean;
}

export interface SnapshotDiffResponse {
  from: SnapshotReference;
  to: SnapshotReference;
  diff: string;
  stat: string;
  filesChanged: number;
  linesAdded: number;
  linesRemoved: number;
  files: SnapshotDiffFileStat[];
}

export interface SnapshotDiffFileStat {
  path: string;
  oldPath?: string;
  status: 'added' | 'modified' | 'deleted' | 'renamed' | 'typeChanged' | string;
  linesAdded: number;
  linesRemoved: number;
  binary: boolean;
}

// =============================================================================
// AgentHarborFS Branch Types
// =============================================================================

export interface ListAgentHarborFsBranchesQuery {
  workspacePath?: string;
  sessionId?: string;
}

export interface CreateAgentHarborFsBranchRequest {
  fromSnapshot: string;
  name?: string;
  sessionId?: string;
}

/**
 * `POST /api/v1/sessions/{id}/branch`.
 *
 * Two kinds of caller send this and they are not the same request (M35). A
 * HUMAN forking a session timeline — ordinary REST authority — sends only the
 * first five fields: it names no role and the spend ceiling cannot refuse it.
 * A LOOP admitting work into a task's envelope — a task-scoped SDK token —
 * MUST send `role` and must name its agent (directly or through `tier`), and is
 * admitted through the same per-task lock and ceiling `spawnSession` uses. The
 * server discriminates on the credential, not on which fields are present.
 */
export interface SessionBranchRequest {
  snapshotId?: string;
  momentId?: string;
  name?: string;
  injectedMessage?: string;
  prompt?: string;
  /** Required of an SDK caller; refused from a human timeline fork. */
  role?: string;
  /**
   * The agent this branch runs. Never inherited from the parent session: a
   * branch that names none is REFUSED, because inheriting is a default wearing
   * a different name.
   */
  agent?: string | Record<string, unknown>;
  /** Resolved through the task's `agents[]`. Names either this or `agent`. */
  tier?: string;
  metadata?: Record<string, unknown>;
  outputSchema?: Record<string, unknown>;
  outputRepairAttempts?: number;
}

export interface SessionBranchResponse {
  id: string;
  name?: string;
  parentSessionId: string;
  parentSessionIds: string[];
  momentId?: string;
  snapshotId: string;
  branchId: string;
  baseSnapshot: SnapshotReference;
  headSnapshot: SnapshotReference;
  workspaceMount: string;
  status: SessionStatus;
  injectedMessageId?: string;
  /**
   * `replay` when the child's agent cannot resume the parent's session, so it
   * is launched fresh with the parent's user turns and the injected message
   * replayed as its prompt (specs/Agent-Time-Travel.md).
   */
  contextReconstruction?: string;
  /** The warning raised with `contextReconstruction`. */
  contextReconstructionWarning?: string;
}

export interface SessionTimelineRecording {
  format: string;
  uri?: string;
  width?: number;
  height?: number;
  hasInput: boolean;
}

export interface SessionFsSnapshotRef {
  id: string;
  contentId: string;
  mount?: string;
  sizeBytes: number;
  createdAt: string;
}

export interface SessionFsSnapshot {
  id: string;
  ts: number;
  label: string;
  provider: string;
  snapshot: SessionFsSnapshotRef;
  nominalBytes: number;
  reclaimableBytes?: number;
  reportability: string;
  pinned?: boolean;
  pinnedReason?: string;
  branchable: boolean;
  usedInBranches: string[];
  description?: string;
  kind?: string;
  momentId?: string;
  eventIndex?: number;
  eventTimestamp?: number;
}

export interface SessionMoment {
  id: string;
  ts: number;
  label: string;
  kind: string;
  type: string;
  description?: string;
  fsSnapshotId?: string;
  snapshotId?: string;
  eventIndex?: number;
  eventTimestamp?: number;
}

export interface SessionTimelineResponse {
  sessionId: string;
  durationSec: number;
  currentTime: number;
  recording?: SessionTimelineRecording;
  moments: SessionMoment[];
  fsSnapshots: SessionFsSnapshot[];
}

export interface CreateSessionFsSnapshotRequest {
  label?: string;
  description?: string;
}

export interface ListSessionFsSnapshotsQuery {
  branchable?: boolean;
  limit?: number;
}

export interface SessionSnapshotFootprint {
  snapshotCount: number;
  totalNominalBytes: number;
  totalReclaimableBytes: number;
  reclaimableReportable: boolean;
}

export interface ListSessionFsSnapshotsResponse {
  snapshots: SessionFsSnapshot[];
  total: number;
  footprint: SessionSnapshotFootprint;
  /** The session runs with filesystem snapshots disabled, so it takes none. */
  snapshotsDisabled?: boolean;
}

export interface ReclaimSessionFsSnapshotsRequest {
  snapshotIds: string[];
}

export interface ReclaimSnapshotRejection {
  id: string;
  reason: string;
  message: string;
}

export interface ReclaimSessionFsSnapshotsResponse {
  deleted: string[];
  rejected: ReclaimSnapshotRejection[];
  footprint: SessionSnapshotFootprint;
}

// =============================================================================
// Session-Analytics M5 — Analytics screen rollups
// =============================================================================

/** The aggregation tier an analytics query is scoped to. */
export type AnalyticsScopeTier = 'session' | 'project' | 'global';

/** Query for `GET /api/v1/analytics`. */
export interface AnalyticsQuery {
  scope: AnalyticsScopeTier;
  /** Session id (`session`) / project id (`project`); omit for `global`. */
  id?: string;
}

/** A summable analytics counter row at the requested scope. */
export interface AnalyticsCounter {
  /** Stable metric key (e.g. `tokens`, `prevented_halt`, `model_requests`). */
  metric: string;
  /** Free-form dimension bucket, e.g. `kind=proxy` / `model=claude-opus`. */
  bucket: string;
  value: number;
}

/** A single analytics time-series sample at the requested scope. */
export interface AnalyticsSample {
  /** Stable metric key (e.g. `context_occupancy`, `agent_wait_ms`). */
  metric: string;
  /** Free-form dimension bucket, e.g. `role=implementation;project=proj-a`. */
  bucket: string;
  /** Unix timestamp (seconds) of the sample. */
  timestamp: number;
  value: number;
}

/**
 * Response for `GET /api/v1/analytics`: the rolled-up metric records at the
 * requested scope, plus the aggregated snapshot footprint. The Analytics screen
 * view-model derives the rendered sections from these records.
 */
export interface AnalyticsRollup {
  scope: AnalyticsScopeTier;
  scopeId: string;
  counters: AnalyticsCounter[];
  samples: AnalyticsSample[];
  snapshotFootprint: SessionSnapshotFootprint;
}

/**
 * `GET /api/v1/analytics/prevented-halt-leaves`: the prevented-halt leaves'
 * names, generated by the server from the one table in code
 * (`ah_analytics::prevented_halts::leaf`; `specs/Prevented-Halts-Metric.md`
 * § "Leaf counters and their names"). A surface shows a leaf's name only from
 * this table. Mirrors the Rust `PreventedHaltLeafTable`.
 */
export interface PreventedHaltLeafTable {
  /** Every leaf, in the table's order: the order a surface lists them in. */
  leaves: PreventedHaltLeafName[];
  /** The groups of very strongly related leaves, in the spec's order. */
  groups: PreventedHaltLeafGroup[];
}

/** One leaf of a {@link PreventedHaltLeafTable}. */
export interface PreventedHaltLeafName {
  /** The stable key, `<source>.<cause>`, as a publication carries it. */
  key: string;
  /** The one user-facing name. */
  name: string;
  /** The key of the leaf's group in `groups`, when its source has one. */
  group: string;
}

/** One group of a {@link PreventedHaltLeafTable}. */
export interface PreventedHaltLeafGroup {
  /** The source part of the member leaves' keys. */
  key: string;
  /** The heading over the group's leaves when two or more are non-zero. */
  name: string;
  /** What Agent Harbor did, shown whenever one of the group's leaves is non-zero. */
  note?: string;
}

// =============================================================================
// Platform-Analytics PM2 — commercial (platform-only) analytics payload
// =============================================================================
//
// A projection of the PM0/PM1 Rust reports in the `ah-platform-analytics` crate
// (`roll_up_tokens_by_user`, `cost::EquivalentCostReport`, the activity model,
// `concurrency`). It is served by the commercial deployment alongside the
// open-source `AnalyticsRollup` and is gated behind the `commercialAnalytics`
// platform capability, so it is absent in open-source deployments.

/** Token direction served by the proxy. Mirrors the ledger's three labels. */
export type TokenDirection = 'input' | 'output' | 'cached';

/** Per-user token total, mirroring one entry of the PM0 `UserTokenRollup`. */
export interface UserTokenTotal {
  userId: string;
  /** Display name when the platform resolved one; falls back to the id. */
  displayName?: string;
  input: number;
  output: number;
  cached: number;
}

/** One served-token fact — the exactly-once `(account, model, direction)` grain
 * PM1 reads back from the usage ledger. */
export interface ServedTokenFact {
  /** Serving credentials account (subscription), or null when unattributed. */
  account: string | null;
  model: string;
  direction: TokenDirection;
  tokens: number;
}

/** A per-model API rate (micro-USD per million tokens), mirroring PM1's
 * `ModelRate`. A direction absent from the rate makes that class unpriced. */
export interface ModelRate {
  model: string;
  inputMicrosPerMtok?: number | null;
  outputMicrosPerMtok?: number | null;
  cachedMicrosPerMtok?: number | null;
}

/** Per-user session-activity breakdown, mirroring the PM0 activity model rolled
 * up per user (durations in ms; averages null when no samples). */
export interface UserActivityBreakdown {
  userId: string;
  displayName?: string;
  avgNonIdleMs: number | null;
  avgTurnMs: number | null;
  avgIdleMs: number | null;
  avgHumanResponseMs: number | null;
}

/** Average concurrent sessions per user (time-weighted overlap), mirroring
 * PM0's `average_concurrent_sessions_per_user`. */
export interface UserConcurrency {
  userId: string;
  displayName?: string;
  avgConcurrentSessions: number;
}

/**
 * Response for `GET /api/v1/platform/analytics`: the commercial per-user token
 * totals, served-token facts + rate table (priced into the equivalent-cost
 * report), per-user activity breakdowns and average concurrent sessions per
 * user. Only served on the commercial deployment.
 */
export interface PlatformAnalyticsPayload {
  perUserTokens: UserTokenTotal[];
  servedTokens: ServedTokenFact[];
  rateTable: ModelRate[];
  perUserActivity: UserActivityBreakdown[];
  perUserConcurrency: UserConcurrency[];
}

// =============================================================================
// Platform-Analytics PM3 — per-user prompt feed
// =============================================================================
//
// The prompt feed presents a single user's *authored* content (task prompts,
// follow-up instructions, feedback responses) across all their sessions/tasks
// for human review of prompting quality. The user's messages are the primary
// material; agent responses and surrounding activity are secondary,
// de-emphasized context. There is deliberately NO automated prompt-quality
// scoring — the feed is raw material for human judgment only.
//
// Like the PM2 payload this is a commercial-only projection served alongside the
// open-source analytics and gated behind a platform capability. It captures NO
// new content: every message already exists in the captured session record; the
// feed is only a per-user filter/projection over it.

/** The authored-content kind for a prompt-feed message. Mirrors the three kinds
 * of user-authored input the platform already captures. */
export type PromptFeedAuthoredKind =
  /** The initial task prompt a user wrote to launch a task. */
  | 'task_prompt'
  /** A follow-up instruction a user sent into a running session. */
  | 'follow_up'
  /** A user's response to an agent feedback request (human-in-the-loop). */
  | 'feedback_response';

/**
 * A single item in the prompt feed: ONE message authored by the reviewed user,
 * with the link targets needed to explore it. The item carries an optional slice
 * of surrounding agent activity as SECONDARY, de-emphasized context — never
 * scored.
 *
 * Note the intentional ABSENCE of any quality/score/verdict field: the feed
 * surfaces no automated prompt-quality judgment (PM3 deliverable).
 */
export interface PromptFeedItem {
  /** Stable identifier for this feed item (typically the source event id). */
  id: string;
  /** The platform user who authored this message (the reviewed user). */
  authorUserId: string;
  /** Author display name when resolved; falls back to the id in the view. */
  authorDisplayName?: string;
  /** Which kind of authored content this is. */
  kind: PromptFeedAuthoredKind;
  /** The FULL authored text — displayed prominently, never truncated by the
   * projection. */
  text: string;
  /** ISO 8601 timestamp the message was authored. Orders the feed. */
  authoredAt: string;
  /** The session this message belongs to (its activity timeline target). */
  sessionId: string;
  /** The task this message belongs to (its Task Details target). */
  taskId: string;
  /** Project the task belongs to, for the project filter. */
  projectId?: string;
  /** Agent type/id that served the session, for the agent/model filter. */
  agent?: string;
  /** Model the session ran on, for the agent/model filter. */
  model?: string;
  /**
   * Surrounding agent activity shown as SECONDARY context beneath the authored
   * message (e.g. the agent's reply). De-emphasized in the view and never
   * scored. Empty when there is no captured surrounding activity.
   */
  context: PromptFeedContextEntry[];
}

/** One line of secondary, de-emphasized agent activity/response shown as context
 * beneath an authored message. Carries no scoring. */
export interface PromptFeedContextEntry {
  /** 'agent_response' for the agent's reply, 'activity' for other session
   * activity (tool use, status). Purely for the view to label context. */
  kind: 'agent_response' | 'activity';
  /** A short textual summary of the context line. */
  summary: string;
}

/**
 * Response for `GET /api/v1/platform/analytics/prompt-feed?userId=…`: the
 * reviewed user's authored messages across all their sessions/tasks, plus the
 * per-org review policy that gates who may review whom. Only served on the
 * commercial deployment.
 */
export interface PromptFeedPayload {
  /** The user whose authored content the feed is scoped to. */
  userId: string;
  /** The authored messages (any order; the view sorts them). */
  items: PromptFeedItem[];
  /** The per-org review policy governing who may review this user. */
  reviewPolicy: PromptFeedReviewPolicy;
}

/**
 * Per-org policy for who may review a given user's prompt feed. Access is
 * granted to org/team admins or the user's direct manager, subject to this
 * policy. The WebUI evaluates it against the viewing user's identity/roles; the
 * server is the authoritative enforcer (the feed payload is only served to
 * authorized viewers).
 */
export interface PromptFeedReviewPolicy {
  /** The reviewed user's id (the subject of the policy). */
  reviewedUserId: string;
  /** Org roles permitted to review this user (e.g. `admin`, `owner`). A viewer
   * holding any of these roles is authorized. */
  allowedReviewerRoles: OrgRole[];
  /** Explicit reviewer user-ids permitted regardless of role — typically the
   * reviewed user's direct manager. */
  allowedReviewerUserIds: string[];
}

export interface CreateSessionMomentRequest {
  label?: string;
  description?: string;
  type?: string;
}

export interface SessionSeekRequest {
  ts?: number;
  fsSnapshotId?: string;
  snapshotId?: string;
  momentId?: string;
  mountReadonly?: boolean;
  pausePlayer?: boolean;
}

export interface SessionSeekResponse {
  seekTime: number;
  fsSnapshotId: string;
  snapshotId: string;
  mountPath: string;
  playerPaused: boolean;
  workspaceView: string;
  snapshot: SnapshotReference;
}

export interface SessionBranchFromMomentRequest {
  fromTs?: number;
  fsSnapshotId?: string;
  snapshotId?: string;
  momentId?: string;
  name?: string;
  injectedMessage?: string;
  autoSummarize?: boolean;
}

export interface SessionBranchFromMomentResponse extends SessionBranchResponse {
  branchFromTs?: number;
  fsSnapshotId?: string;
}

export interface SessionBranchSummary {
  id: string;
  name?: string;
  parentSessionId: string;
  parentSessionIds: string[];
  momentId?: string;
  snapshotId: string;
  branchId?: string;
  status: SessionStatus;
  workspaceMount: string;
}

export interface SessionBranchesResponse {
  branches: SessionBranchSummary[];
  total: number;
}

export interface SessionSummarizeRequest {
  prompt?: string;
  maxLength?: number;
  style?: string;
}

export interface SessionSummarizeResponse {
  summary: string;
  confidence: number;
  alternatives: string[];
}

export interface SessionRecordingQuery {
  startTime?: number;
  endTime?: number;
}

export interface SessionRecordingEvent {
  ts: number;
  stream: string;
  data: string;
}

export interface SessionRecordingResponse {
  format: string;
  width?: number;
  height?: number;
  events: SessionRecordingEvent[];
  moments: SessionMoment[];
}

export interface AgentHarborFsBranchReference {
  kind: 'branch';
  id: string;
}

export interface SessionReference {
  kind: 'session';
  id: string;
}

export interface AgentHarborFsBranchInfo {
  id: string;
  name?: string;
  workspacePath: string;
  sessionId?: string;
  baseSnapshot: SnapshotReference;
  headSnapshot: SnapshotReference;
  createdAt: string;
  updatedAt: string;
}

export interface ListAgentHarborFsBranchesResponse {
  branches: AgentHarborFsBranchInfo[];
}

export interface DeleteAgentHarborFsBranchResponse {
  id: string;
  deleted: boolean;
}

export interface AgentHarborFsBranchDiffResponse {
  subject: AgentHarborFsBranchReference;
  from: SnapshotReference;
  to: SnapshotReference;
  diff: string;
  stat: string;
  filesChanged: number;
  linesAdded: number;
  linesRemoved: number;
  files: SnapshotDiffFileStat[];
}

export interface SessionDiffResponse {
  subject: SessionReference;
  from: SnapshotReference;
  to: SnapshotReference;
  diff: string;
  stat: string;
  filesChanged: number;
  linesAdded: number;
  linesRemoved: number;
  files: SnapshotDiffFileStat[];
}

// =============================================================================
// Editor Support Types
// =============================================================================

export interface EditorWindowInfo {
  id: string;
  rootBranchPath: string;
  editor: string;
  label?: string;
  registeredAt: string;
  lastSeenAt: string;
}

export interface EditorWindowListResponse {
  windows: EditorWindowInfo[];
}

export interface RegisterEditorWindowRequest {
  rootBranchPath: string;
  editor: string;
  label?: string;
}

export interface EditorWindowFocusEvent {
  type: 'editor-window-focus';
  windowId: string;
  rootBranchPath: string;
  requestedAt: string;
}

export interface EditorWindowFocusResponse {
  targetWindowId: string;
  delivered: boolean;
}

export type EditorChangeKind = 'added' | 'modified' | 'deleted' | 'tree-replaced';

export interface EditorChangeManifestEntry {
  path: string;
  kind: EditorChangeKind;
}

export interface SandboxRetargetRequest {
  editor_pid: number;
  current_branch_id: string;
}

export type SandboxRetargetStatus = 'not-requested' | 'manifest-only' | 'blocked' | 'retargeted';

export interface SandboxRetargetResponse {
  from_branch: string;
  to_branch: string;
  retargeted: boolean;
  retarget_status: SandboxRetargetStatus;
  retarget_message?: string;
  changes: EditorChangeManifestEntry[];
}

export interface EditorStashResponse {
  task_id: string;
  editor_pid: number;
  basename: string;
  size_bytes: number;
  stored: boolean;
}

export interface EditorStashDocument {
  blob: Blob;
  status: number;
  contentType?: string;
  contentLength?: number;
  contentRange?: string;
  acceptRanges?: string;
  taskId?: string;
  editorPid?: string;
  basename?: string;
  headers: Headers;
}

export interface ListSessionFilesQuery {
  status?: string;
  path?: string;
  snapshotId?: string;
  page?: number;
  perPage?: number;
}

export interface SessionFileQuery {
  snapshotId?: string;
}

export interface SessionFileDiffQuery {
  snapshotId?: string;
  context?: number;
}

export interface SessionFileMetadata {
  path: string;
  oldPath?: string;
  status: 'added' | 'modified' | 'deleted' | 'renamed' | 'typeChanged' | string;
  linesAdded: number;
  linesRemoved: number;
  binary: boolean;
  sizeBytes?: number;
  contentType?: string;
  sessionId: string;
  baseSnapshot: SnapshotReference;
  snapshot: SnapshotReference;
}

export interface ListSessionFilesResponse {
  items: SessionFileMetadata[];
  total: number;
  page: number;
  perPage: number;
  nextPage?: number;
  baseSnapshot: SnapshotReference;
  snapshot: SnapshotReference;
}

export interface SessionFileDiffResponse {
  path: string;
  oldPath?: string;
  status: 'added' | 'modified' | 'deleted' | 'renamed' | 'typeChanged' | string;
  diff: string;
  linesAdded: number;
  linesRemoved: number;
  binary: boolean;
  contextLines: number;
  sessionId: string;
  baseSnapshot: SnapshotReference;
  snapshot: SnapshotReference;
}

export interface AgentHarborFsBranchFileDocument {
  blob: Blob;
  status: number;
  contentType?: string;
  contentLength?: number;
  contentRange?: string;
  acceptRanges?: string;
  branchId?: string;
  snapshotId?: string;
  path?: string;
  headers: Headers;
}

export interface AgentHarborFsBlobDocument {
  blob: Blob;
  status: number;
  contentType?: string;
  contentLength?: number;
  algorithm?: string;
  hash?: string;
  headers: Headers;
}

export type AgentHarborFsAhrIncludeSnapshot = 'full' | 'slim';

export interface AgentHarborFsAhrExportQuery {
  includeSnapshot?: AgentHarborFsAhrIncludeSnapshot;
  token?: string;
}

export interface AgentHarborFsAhrDocument {
  blob: Blob;
  status: number;
  contentType?: string;
  contentLength?: number;
  etag?: string;
  sourceKind?: string;
  sourceId?: string;
  snapshotId?: string;
  manifestHash?: string;
  includeSnapshot?: AgentHarborFsAhrIncludeSnapshot | string;
  carriedBlobs?: number;
  carriedBytes?: number;
  headers: Headers;
}

export interface BranchFsMoveRequest {
  from: string;
  to: string;
  overwrite?: boolean;
}

export interface BranchFsHeadMetadata {
  previousHeadSnapshotId: string;
  headSnapshotId: string;
  headContentId: string;
}

export interface BranchFsMutationResponse extends BranchFsHeadMetadata {
  branchId: string;
  operation: string;
  path: string;
  destinationPath?: string;
}

export interface BranchFsConflictMetadata {
  branchId: string;
  currentHeadSnapshotId: string;
  currentHeadContentId: string;
  expectedHead: string;
}

export interface AgentHarborFsManifestQuery {
  prefix?: string;
  limit?: number;
  cursor?: string;
  token?: string;
}

export type AgentHarborFsManifestEntryKind = 'file' | 'directory' | 'symlink';

export interface AgentHarborFsManifestEntry {
  path: string;
  kind: AgentHarborFsManifestEntryKind;
  hash: string;
  size: number;
  mode: number;
  uid?: number;
  gid?: number;
  mtimeNanos?: number;
}

export interface AgentHarborFsManifestResponse {
  version: number;
  sourceKind: string;
  sourceId: string;
  snapshotId: string;
  algorithm: string;
  manifestHash: string;
  entries: AgentHarborFsManifestEntry[];
  totalEntries: number;
  nextCursor?: string;
}

export interface AgentHarborFsMaterializationStatus {
  state: string;
  filesTotal: number;
  filesMaterialized: number;
  bytesTotal: number;
  bytesMaterialized: number;
}

export interface AgentHarborFsFetchStatus {
  state: string;
  blobsTotal: number;
  blobsFetched: number;
  bytesTotal: number;
  bytesFetched: number;
  missingBlobs: string[];
}

export interface AgentHarborFsVerifiedBlobEvidence {
  hash: string;
  size: number;
}

export interface AgentHarborFsImportErrorEvidence {
  kind: string;
  path?: string;
  expectedHash?: string;
  actualHash?: string;
  message: string;
}

export interface AgentHarborFsImportEvidence {
  importId: string;
  sourceBaseUrl: string;
  sourceBranchId: string;
  manifestHash: string;
  sourceBlobRequests: number;
  localBlobHits: number;
  snapshotIndexEntries?: number;
  snapshotIndexBlobReads?: number;
  verifiedBlobs: AgentHarborFsVerifiedBlobEvidence[];
  errors: AgentHarborFsImportErrorEvidence[];
}

export interface AgentHarborFsBranchStatusResponse {
  branchId: string;
  headSnapshotId: string;
  source: string;
  writable: boolean;
  mutationMode: string;
  forkedFrom?: string;
  materialization: AgentHarborFsMaterializationStatus;
  fetch: AgentHarborFsFetchStatus;
  import?: AgentHarborFsImportEvidence;
}

export interface AgentHarborFsPrefetchRequest {
  prefixes?: string[];
  globs?: string[];
  limit?: number;
}

export interface AgentHarborFsPrefetchResponse {
  branchId: string;
  requestedBlobs: number;
  fetchedBlobs: number;
  bytesFetched: number;
  alreadyLocalBlobs: number;
}

export type AgentHarborFsImportMaterializationMode = 'lazy' | 'full-ahr';

export interface CreateAgentHarborFsImportRequest {
  url: string;
  token?: string;
  materializationMode?: AgentHarborFsImportMaterializationMode;
}

export interface CreateAgentHarborFsImportResponse {
  importId: string;
  branchId: string;
  mountPath: string;
  sourceUrl: string;
}

export interface CreateAgentHarborFsShareRequest {
  identifier: string;
  scope: 'branch' | 'snapshot' | string;
  ttl: string;
}

export interface CreateAgentHarborFsShareResponse {
  tokenId: string;
  token: string;
  identifier: string;
  scope: string;
  expiresAt: string;
  url: string;
}

export interface DeleteAgentHarborFsShareResponse {
  tokenId: string;
  revoked: boolean;
}

export interface SessionFileDocument {
  blob: Blob;
  status: number;
  contentType?: string;
  contentLength?: number;
  contentRange?: string;
  acceptRanges?: string;
  sessionId?: string;
  snapshotId?: string;
  path?: string;
  headers: Headers;
}

// =============================================================================
// Session Sharing Types (Session-Sharing M6/M7)
// =============================================================================
// The capability-grant surface behind the Share Control (WebUI top bar). The
// share grant / mint / list / preview types use the camelCase JSON wire format
// of `ah_rest_api_contract::sharing`; the participant roster types use the
// snake_case wire format of `ah_rest_api_contract` (Multi-Participant-Sessions
// M0). See specs/Session-Sharing.md.

/** The capability mode a share grant confers (`view` < `suggest` < `drive`). */
export type ShareMode = 'view' | 'suggest' | 'drive';

/** The audience a share grant is gated to. */
export type ShareScope = 'org_members' | 'signed_in' | 'anyone_with_link';

/** Approval routing policy carried by a `suggest` grant. */
export type ApprovalPolicy = 'always_human' | 'auto_within_boundary' | 'auto_after_delay';

/** A `share_grant` record (`Session-Sharing.md` §"Token record"). */
export interface ShareGrant {
  id: string;
  sessionId: string;
  tenantId: string;
  createdBy?: string;
  mode: ShareMode;
  scope: ShareScope;
  /** Expiry (unix epoch seconds). Absent = no expiry. */
  expiresAt?: number;
  /** Revocation time (unix epoch seconds). Present = revoked. */
  revokedAt?: number;
  maxDrivers?: number;
  approvalPolicy?: ApprovalPolicy;
  createdAt: number;
}

/** The pre-mint / resolve-time visibility preview for a scope. */
export interface VisibilityPreview {
  scope: ShareScope;
  redactionForced: boolean;
  summary: string;
  redactedCategories: string[];
}

/** Request body for `POST /api/v1/sessions/{id}/shares` (mint). */
export interface MintShareRequest {
  mode: ShareMode;
  scope: ShareScope;
  /** Optional expiry (unix epoch seconds). */
  expiresAt?: number;
  maxDrivers?: number;
  approvalPolicy?: ApprovalPolicy;
}

/** Response body for a successful mint. */
export interface MintShareResponse {
  grant: ShareGrant;
  token: string;
  permalink: string;
  preview: VisibilityPreview;
}

/** Response body for `GET /api/v1/sessions/{id}/shares` (list). */
export interface ShareListResponse {
  shares: ShareGrant[];
}

/** A participant's trust posture in the roster. */
export type ParticipantTrust = 'trusted' | 'untrusted';

/** The kind of a roster participant. */
export type ParticipantKind =
  | 'owner'
  | 'collaborator'
  | 'manager'
  | 'channel_participant'
  | 'peer_agent'
  | 'system';

/** A participant's liveness within the session roster. */
export type ParticipantState = 'active' | 'idle' | 'left';

/** Origin provenance for a participant. */
export interface ParticipantOrigin {
  channel?: string;
  platform_handle?: string;
  peer_session_id?: string;
}

/** A roster participant (Multi-Participant-Sessions M0; snake_case wire form). */
export interface Participant {
  participant_id: string;
  kind: ParticipantKind;
  display_name: string;
  ah_user_id?: string;
  trust: ParticipantTrust;
  origin?: ParticipantOrigin;
}

/** One entry in the reconstructed session roster (Participant + state). */
export interface RosterEntry extends Participant {
  state: ParticipantState;
}

/** What a terminal attached to a session may do. */
export type AttachmentRole = 'viewer' | 'driver';

/** One terminal attached to a session right now (live presence, never recorded). */
export interface SessionAttachment {
  attachment_id: string;
  role: AttachmentRole;
  /** Relayed by a server the session's machine is connected to. */
  relayed: boolean;
  /** The terminal a foreground launch runs in: the owner's own. */
  launch_terminal: boolean;
  connected_at: string;
}

/** Response body for `GET /api/v1/sessions/{id}/participants`. */
export interface SessionParticipantsResponse {
  session_id: string;
  /** The roster; the Owner is always among them. */
  participants: RosterEntry[];
  /** The terminals attached while this was answered. */
  attachments?: SessionAttachment[];
}

/**
 * Request body for `PATCH /api/v1/sessions/{id}/participants/{participant_id}`
 * — downgrade a participant's authority (Session-Sharing M7).
 */
export interface DowngradeParticipantRequest {
  /** The mode the participant is downgraded to (`view` | `suggest`). */
  toMode?: ShareMode;
}

// =============================================================================
// Account picker items (specs/REST-Service/API.md § Account Picker Items;
// specs/Credentials-Management.md § Account picker, ACCP-AREQ1)
// Mirrors crates/ah-rest-api-contract/src/account_picker.rs (camelCase wire
// form). A client lists what the endpoint answers, in the order it answers,
// and states no reason or figure of its own.
// =============================================================================

/** Query of `GET /api/v1/account-picker`. */
export interface AccountPickerQuery {
  /** The agent type whose accounts are listed (`claude`, `codex`, ...). Required. */
  agent: string;
  /** The session being switched (its repository policy applies). */
  sessionId?: string;
  /** For a launch with no session yet: the repository whose LLM policy applies. */
  repo?: string;
}

/** One automatic-selection strategy the serving component offers. */
export interface AccountPickerStrategy {
  /** The name requests carry (`balanced`, `highest-limit`, `round-robin`). */
  name: string;
  /** The title the picker shows (`Balanced (default)`). */
  title: string;
  /** One line saying what the strategy does. */
  description: string;
  /** Whether this is the default strategy. */
  default: boolean;
}

/** The binding window of an account: the one with the least remaining share. */
export interface AccountPickerHeadroom {
  /** The window (`5h`, `weekly`, `daily`, `monthly`). */
  window: string;
  /** The remaining share of the window, 0 to 1. */
  remainingFraction: number;
}

/** Why an account is listed but cannot be chosen. */
export type AccountPickerDisabledReason = 'limited' | 'policy' | 'current' | 'unavailable';

/** The reason an account is listed but cannot be chosen. */
export interface AccountPickerDisabled {
  reason: AccountPickerDisabledReason;
  /** The reason in words, as a client shows it. */
  message: string;
  /** For `limited`: when the limit resets (Unix ms). */
  untilMs?: number;
}

/** One account of the agent, as the picker lists it. */
export interface AccountPickerAccount {
  /** The registry name. */
  account: string;
  plan: string | null;
  /** `subscription`, `api_key`, `issued_token`; `null` when the facts state none. */
  authMode: string | null;
  /** Whether it is the session's account now (`sessionId` only). */
  current: boolean;
  /** The binding window and its remaining share; `null` with no reading. */
  headroom: AccountPickerHeadroom | null;
  /** When the binding window resets (Unix ms); `null` when unknown. */
  resetsAtMs: number | null;
  /** `null` for an account the operator can choose. */
  disabled: AccountPickerDisabled | null;
}

/** The answer of `GET /api/v1/account-picker`. */
export interface AccountPickerItems {
  agent: string;
  /** Whether the session (`sessionId`) was launched with a named account. */
  pinned: boolean;
  /** The strategies on offer, the default first. */
  strategies: AccountPickerStrategy[];
  /** Every account of the agent the caller may see, in the account limits order. */
  accounts: AccountPickerAccount[];
}

// =============================================================================
// Switch Session Account (specs/REST-Service/API.md § Switch Session Account;
// milestone M12c of the status-row plan). Mirrors `AccountSwitch*` of
// crates/ah-rest-api-contract and public-repo/api/openapi.json (snake_case wire
// form; tests/account-switch.test.ts fails when a field is added to or removed
// from one side only).
// =============================================================================

/** Why a switch is refused with `409`. */
export type AccountSwitchRefusalReason = 'pinned' | 'no_alternate' | 'target_not_permitted';

/**
 * The body of `POST /api/v1/sessions/{id}/account-switch`: the account to
 * switch to, or the automatic strategy that chooses it; never both, and
 * neither means the default strategy `balanced`.
 */
export interface AccountSwitchRequest {
  /** `balanced` (the default), `highest-limit` or `round-robin`; `auto` is an alias of `balanced`. */
  strategy?: string | null;
  /** The account to move the session to (a bare registry name). */
  target_account?: string | null;
}

/** The `200` answer of a switch. */
export interface AccountSwitchResponse {
  /** The account the session was on. */
  previous_account: string;
  /** The account the session's next request uses. */
  account: string;
  /** The strategy that chose `account`, when the choice was automatic. */
  strategy?: string | null;
}

/** The `409` body of a refused switch. */
export interface AccountSwitchRefusal {
  reason: AccountSwitchRefusalReason;
  /** The reason in words, for a person (the session stays on its account). */
  message: string;
}

/**
 * A refused or failed switch as the client reads it: the HTTP status (`0` when
 * the request got no answer), the `409` body's `reason` and the body's `error`
 * code of the `400`, `429`, `503` and `504` answers (`unknown_strategy`,
 * `target_and_strategy`, `holder_unreachable`, `holder_timeout`, ...).
 */
export interface AccountSwitchFailure {
  status: number;
  reason?: AccountSwitchRefusalReason;
  code?: string;
}

// =============================================================================
// Account limits dashboard (specs/Account-Limits-Dashboard.md § REST API)
// Mirrors crates/ah-rest-api-contract/src/account_limits.rs (snake_case wire
// form). The enumerated values are strings in the store's spellings, so a
// client accepts the values later milestones add.
// =============================================================================

/** Order of `GET /api/v1/account-limits`. */
export type AccountLimitsSort = 'availability' | 'provider';

/** Query of `GET /api/v1/account-limits` and its event stream. */
export interface AccountLimitsQuery {
  /** Only accounts of this limit provider (`anthropic`, `openai-chatgpt`, …). */
  provider?: string;
  /** Only accounts of this agent (`claude`, `codex`, …). */
  agent?: string;
  /** `availability` (default) or `provider`. */
  sort?: AccountLimitsSort;
  /** Only accounts with rows written after this time (Unix ms); list only. */
  changed_since?: number;
}

/** Whether an account can be used now (spec § Availability). */
export interface AccountAvailability {
  /** `now`, `at` (see `available_at_ms`) or `unknown` (see `reason`). */
  state: 'now' | 'at' | 'unknown' | (string & {});
  available_at_ms: number | null;
  /** `signed_out`, `invalid`, `no_source`, `limited_reset_unknown` or `stale`. */
  reason: string | null;
  stale: boolean;
}

/** One limit window, as shown (a `rolled_over` window reads 0 % and `unknown`). */
export interface AccountLimitWindow {
  window_kind: string;
  /** `""` for the account-wide window. */
  scope: string;
  label: string | null;
  used_percent: number | null;
  used: number | null;
  limit_value: number | null;
  unit: string | null;
  /** `ok`, `warning`, `limited` or `unknown`. */
  status: string;
  reset_at_ms: number | null;
  window_seconds: number | null;
  observed_at_ms: number;
  /** `held`, `rolled_over`, `fresh` or `stale`. */
  freshness: 'held' | 'rolled_over' | 'fresh' | 'stale' | (string & {});
  source: string;
  source_detail: string | null;
  device_id: string;
}

/** One enrolled factor: never a seed, code or secret. */
export interface AccountCredentialFactor {
  kind: string;
  label: string;
  enrolled_at: number;
}

/** Credential expiry and health of an account on one device. */
export interface AccountCredentialFacts {
  device_id: string;
  signed_in: string;
  credential_kind: string | null;
  access_expires_at_ms: number | null;
  /** `null` reads as "not stated". */
  refresh_expires_at_ms: number | null;
  issued_token_expires_at_ms: number | null;
  session_expires_at_ms: number | null;
  plan_tier: string | null;
  last_verified_at_ms: number | null;
  last_verify_result: string | null;
  refresh_urgency: string | null;
  factors: AccountCredentialFactor[];
  observed_at_ms: number;
  source: string;
}

/** One collector's bookkeeping for an account. */
export interface AccountLimitCollector {
  collector: string;
  last_outcome: string | null;
  last_success_at_ms: number | null;
  next_due_at_ms: number | null;
  backoff_until_ms: number | null;
  /**
   * What the collector's last run refused locally (the agent-screen
   * collector's collection mode, milestone AL19), by host and path template.
   * Absent for every other collector.
   */
  refused_requests?: AccountLimitRefusedRequest[];
  /**
   * The id of the known variant the collector's last parsed answer matched
   * (a breakage-registry variant id such as `v1` or `claude_dom_meters_v1`),
   * or `unknown` when none did; `null` until a run parsed an answer
   * (milestone AL24). Optional for servers that predate it.
   */
  last_variant?: string | null;
  /**
   * The outcome of the collector's last fallback exercise, `agree` or
   * `disagree`; absent until an exercise read an answer (milestone AL23).
   */
  last_exercise_outcome?: string | null;
  /** When the collector was last exercised (Unix milliseconds). */
  last_exercise_at_ms?: number | null;
  /**
   * The primary collector this fallback disagreed with in its last three or
   * more exercises in a row; absent otherwise (milestone AL23).
   */
  disagrees_with?: string | null;
  /**
   * The device whose collector this row is (AL39): a daemon fills its own,
   * a hub serves every device's rows. Absent from an older server.
   */
  device_id?: string;
}

/** One request a collection refused locally instead of sending it upstream. */
export interface AccountLimitRefusedRequest {
  host: string;
  /** The path template: no query string, identifiers replaced by `{id}`. */
  path: string;
  count: number;
}

/** One account's limits. */
/**
 * An account's plan read by the subscription model (AL31). Mirrors the Rust
 * `AccountSubscriptionView`.
 */
export interface AccountSubscriptionView {
  /** The family (`grok`, `cursor`, `google`, `moonshot` (the Kimi API Platform), `zai`, `minimax`). */
  family: string;
  /** The tier's canonical id when the model knows it (`x.premium_plus`). */
  tier?: string;
  /** The tier exactly as the provider stated it, kept even when unknown. */
  raw_tier?: string;
  /** The surfaces one subscription entitles, when observed. */
  surfaces?: string[];
}

/**
 * One priced plan of an account, for one model class and speed mode (`GET
 * /api/v1/account-limits/plan-worth`, AL-AREQ12). `assumed_tier` is true for
 * a plan-tier mapping the operator has not confirmed (a bare `max` priced as
 * Claude Max, a label mapped by the provider's own naming of the plan); every
 * surface shows it. The optional fields are absent from a server that
 * predates milestone M6b.
 */
export interface PlanWorthRow {
  account_id: string;
  /** The account's registry name, which a usage record may name it by. */
  account_name?: string;
  /** The prior rows' provider (`anthropic`, `openai`). */
  provider?: string;
  plan: string;
  assumed_tier: boolean;
  /** The evidence the plan-tier mapping rests on. */
  mapping_source?: string;
  model_class: string;
  /** `standard` (the default) or `fast`. */
  mode?: string;
  window: string;
  plan_price_usd_month: number;
  k_usd: number;
  k_interval_90_usd: [number, number];
  state: 'prior' | 'blended' | 'measured';
  /** A `prior` row whose prior is not rescaled to the account's cache mix. */
  unrescaled?: boolean;
  /** The prior is derived from another series' row by the priors' weights. */
  prior_derived?: boolean;
  observations: number;
  worth_month_usd: number;
  worth_per_dollar: number | null;
}

/** The plan-worth listing with the time it was computed. */
export interface PlanWorthList {
  now_ms: number;
  rows: PlanWorthRow[];
}

export interface AccountLimits {
  /** `<agent>:<name>`. */
  account_id: string;
  agent: string;
  name: string;
  limit_provider: string;
  plan_tier: string | null;
  /** `plan_tier` read by the subscription model (AL31); absent from an older server. */
  subscription?: AccountSubscriptionView;
  signed_in: string;
  availability: AccountAvailability;
  windows: AccountLimitWindow[];
  credentials: AccountCredentialFacts[];
  collectors: AccountLimitCollector[];
  /** The provider exposes no limits ("no limit source"); not an error. */
  no_limit_source: boolean;
  /** AL4b; absent from servers that predate it. */
  credential_summary?: AccountCredentialSummary;
  /**
   * A refresh of the account in flight (AL25): the stored reading is served
   * at once and this says a newer one is being read. Absent when none runs.
   */
  refreshing?: AccountRefreshing;
  /**
   * The account's last refresh that called a path (AL26; spec § "The fallback
   * chain of an active refresh"): which path served it and what the paths
   * before it answered. Absent until one ran in this daemon, and on a server.
   */
  last_refresh?: AccountLastRefresh;
  /** The account's most recent refresh that fell back (AL26), when one did. */
  last_fallback?: AccountLastRefresh;
  /**
   * The rate-limit resets the provider holds banked for the account (AL27;
   * spec § "Banked resets"): the `credits` / `reset_credits` row of
   * `windows`. Absent for a provider or an account without the feature, and
   * from a server that predates it; a count of 0 is served as 0.
   */
  reset_credits?: AccountResetCredits;
  /**
   * The account's pacing as of the list's `now_ms` (AL28; spec § "Pacing and
   * the underutilization score"): the 5-hour underutilization score the
   * dashboard sorts by default, its inputs and the nearest reset. Absent from
   * a server that predates it; the view model evaluates the same rule over
   * `windows` either way, so the order follows time and `window_updated`.
   */
  pacing?: AccountPacing;
  /**
   * When the account-wide 5-hour and weekly windows run out at the current
   * burn rate, as of the list's `now_ms` (AL44; spec § "Pacing and the
   * underutilization score", "The ETA to a limit"). Absent from a server that
   * predates it; the view model evaluates the same rule over `windows`.
   */
  limit_eta?: AccountLimitEtas;
  /**
   * When the account was added to the credential registry (Unix ms; AL28,
   * the "account age" order). Absent for an account known only from stored
   * observations, and from a server that predates it.
   */
  created_at_ms?: number;
  /**
   * The account's 5-hour limit (AL48; spec § "Accounts with no 5-hour
   * limit"): `absent` for a verified Ultra account, whose superseded 5-hour
   * window is then left out of `windows`, `pacing` and `limit_eta`. Served
   * for `anthropic` accounts; absent for the others and from a server that
   * predates it, which reads as `unknown`.
   */
  five_hour_limit?: AccountFiveHourLimit;
  /**
   * The latest decision by which a new session was bound to the account, as
   * a proxy host reported it (EWS10; spec § REST API, "`latest_binding`").
   * Absent for an account never bound through a proxy and from a hub that
   * predates it: show nothing then.
   */
  latest_binding?: AccountLatestBinding;
  /** The plan tier after the 2026-10-30 rename (AL48): Pro, Max or Ultra; `anthropic` accounts only. */
  plan?: AccountPlan;
  /**
   * The credentials minted in the account, as the vault records them
   * (specs/Vault-Account-Credentials-Operations.md § CLI presentation, Q90).
   * Absent when the server reads no registry or the account has none.
   */
  vault_credentials?: AccountVaultCredential[];
  /** Where the one-account answer comes from (AL40); set on `GET /account-limits/{account_id}` only. */
  view?: AccountLimitsView;
  /**
   * How long until the account's windows need rotating at the rate the whole
   * fleet is using them now (AL-AREQ13, milestone M7 of the status-row plan):
   * computed by the server, so the status row's runway chip and the account
   * popup render it and hold no rate rule of their own. Absent from a server
   * that predates it, and for an account with neither window.
   */
  runway?: AccountRunways | null;
}

/**
 * One window's runway to rotation (AL-AREQ13): where the window stands if the
 * fleet keeps using the account at the rate of the last 30 minutes.
 */
export interface AccountRunway {
  /** `exhausts_at`, `not_before_reset`, `limited`, `idle` or `unknown`; a client reads another as `unknown`. */
  state: string;
  /** For `exhausts_at`, the projected exhaustion; for `limited`, the reset the limit holds until (Unix ms). */
  at_ms?: number | null;
  /** The fleet's burn rate of the window in percentage points per hour; `null` while it is not known. */
  rate_pct_per_hour?: number | null;
}

/** The runways of an account's account-wide 5-hour and weekly windows and the one that binds. */
export interface AccountRunways {
  /** `rolling_5h` or `weekly`: the window with the earliest `exhausts_at`; `null` when none exhausts before it resets. */
  binding?: string | null;
  rolling_5h?: AccountRunway | null;
  weekly?: AccountRunway | null;
}

/**
 * An account's 5-hour pacing (AL28; `ah_account_limits::pacing`): how its use
 * of the rolling 5-hour limit compares with linear pacing. Order: `paced` by
 * `score` ascending, then `unknown`, then `depleted`; ties by account id.
 */
export interface AccountPacing {
  /** `paced`, `unknown` or `depleted` (the +infinity of the order). */
  state: 'paced' | 'unknown' | 'depleted' | (string & {});
  /** `used_fraction / expected_fraction`, 0 when nothing is used; null unless `paced`. */
  score: number | null;
  /** The account-wide 5-hour window's used share, 0-1; null without one. */
  used_fraction: number | null;
  /** The elapsed share of the 5-hour window, floored at one minute, clamped to 1. */
  expected_fraction: number | null;
  /** `rolling_5h` or `weekly` for a depleted account; null otherwise. */
  depleted_window: string | null;
  /** The earliest reset still ahead among the windows (banked-reset row excluded), Unix ms. */
  nearest_reset_at_ms: number | null;
  /**
   * The window the score is computed on (AL48): `weekly` for an account with
   * no 5-hour limit; absent (or `rolling_5h`) otherwise and from a server that
   * predates it.
   */
  basis?: 'rolling_5h' | 'weekly' | (string & {});
}

/**
 * An account's 5-hour limit (AL48; `ah_account_limits::five_hour_limit_state`).
 * `absent` is not 0 %, not 100 % and not a stale reading: the weekly window is
 * the sole binding. A state a later server adds reads as `unknown`.
 */
export interface AccountFiveHourLimit {
  state: 'present' | 'absent' | 'unknown' | (string & {});
  /** For `unknown`: `no_evidence` or `signals_disagree` (never read as absent). */
  reason?: 'no_evidence' | 'signals_disagree' | (string & {});
  /** `true` when absent; `false` for an Ultra with a 5-hour limit (its temporary cap); null when unknown. */
  verified?: boolean | null;
  /** The evidence that decided the state, its provenance and as-of time. */
  evidence?: AccountFiveHourEvidence;
}

/** The evidence behind an {@link AccountFiveHourLimit} (AL48). */
export interface AccountFiveHourEvidence {
  /** `usage_api`, `usage_page` (the "Current session" bar) or `window` (a 5-hour reading). */
  signal: 'usage_api' | 'usage_page' | 'window' | (string & {});
  verdict: 'present' | 'absent' | (string & {});
  source: string;
  source_detail?: string;
  /** When it was observed (Unix ms). */
  observed_at_ms: number;
  device_id: string;
}

/** A Claude plan tier after the 2026-10-30 rename (AL48): Max 5x is Max, Max 20x is Ultra. */
export interface AccountPlan {
  tier: 'pro' | 'max' | 'ultra' | 'unknown' | (string & {});
  /** `Pro`, `Max`, `Ultra`, `Max or Ultra` (a bare `max`), the plan as stated, or null. */
  label: string | null;
  raw_tier?: string;
}

/**
 * One window's ETA to its limit (AL44; `ah_account_limits::limit_eta`): the
 * burn since the window opened (`reset_at - length`) reaches the limit at
 * `start + max(now - start, 1 min) / u`.
 */
export interface AccountLimitEta {
  /** A state a later server adds reads as `unknown`. */
  state: 'exhausts_at' | 'not_before_reset' | 'limited' | 'idle' | 'unknown' | (string & {});
  /** `exhausts_at`: the projected exhaustion; `limited`: the reset, when known. Unix ms. */
  at_ms: number | null;
}

/** The ETAs of the account-wide `rolling_5h` and `weekly` windows (AL44); absent without one. */
export interface AccountLimitEtas {
  rolling_5h?: AccountLimitEta;
  weekly?: AccountLimitEta;
}

/**
 * An account's bankable rate-limit resets (AL27), one form for every provider:
 * Codex's banked count, Claude's usable-now count and next availability. A
 * fact to show, never a claim.
 */
export interface AccountResetCredits {
  /** Resets usable now: Codex's banked count, Claude's usable grant(s). 0 is a reading. */
  available_count: number;
  /** When the next reset becomes available (Unix ms), when stated and none is usable now. */
  next_available_at_ms?: number | null;
  /** The windows a reset clears (`five_hour`, `five_hour,seven_day`), when stated. */
  window?: string | null;
  /** When it was last observed (Unix ms): its as-of time. */
  observed_at_ms: number;
  /** `fresh`, `stale`, or `rolled_over` once a stated next availability has passed unobserved. */
  freshness: string;
  /** `proxy_body`, `provider_api` or `browser_page`. */
  source: string;
  /** The device that observed it. */
  device_id: string;
  /** The provider's field mapping is confirmed (Codex); `false` while unconfirmed (U, Claude). */
  confirmed?: boolean;
  /** Every banked reset, usable now or not (Claude's grants; CLD-M10, AL-AREQ17). */
  banked_count?: number | null;
  /** When the soonest banked reset expires (Unix ms). */
  expires_at_ms?: number | null;
  /** The windows the soonest-expiring grant clears. */
  expiring_window?: string | null;
}

/** One credential minted in an account (Q90). Never a secret. */
export interface AccountVaultCredential {
  id: string;
  label: string;
  kind: 'non-reusable' | 'reusable' | (string & {});
  credential_kind?: string | null;
  state: 'active' | 'retired' | 'removed' | (string & {});
  minted_at?: string | null;
  minted_by?: string | null;
  holder?: {
    device: string;
    device_name?: string | null;
    this_device: boolean;
    serves: 'llm-proxy' | 'device' | (string & {});
    custody: 'held' | 'handover-pending' | (string & {});
    since: string;
    handover_from?: string | null;
  } | null;
  holder_state?: { state: string; since: string; reported_at: string } | null;
  secret_here: boolean;
  active_here: boolean;
  local_copy?: string | null;
  in_vault: boolean;
  /** `account_identity_mismatch` or `concurrent_creation` when the operator must act. */
  conflict?: string | null;
  /** A member of the account's pool (VAR-AREQ3): active, non-reusable, recorded. Absent from an older server. */
  pool_member?: boolean;
}

/** A refresh in flight (AL25; spec § "In-flight refreshes"). */
export interface AccountRefreshing {
  /** When it started (Unix ms). */
  started_at_ms: number;
  /** The collector it runs; absent while a manual refresh waits its turn. */
  collector?: string;
  /** `scheduled`, `stale` or `manual`. */
  trigger: 'scheduled' | 'stale' | 'manual' | (string & {});
  /** The device that runs it (AL39); absent from an older server. */
  device_id?: string;
}

/** One path an account's refresh tried (AL26). Identifiers and outcomes only. */
export interface AccountRefreshAttempt {
  /** The collector (`anthropic.oauth_usage`, `browser_page`, …). */
  collector: string;
  /** `provider_api`, `browser_page`, `agent_output`, or `proxy_header` (the setup-token probe). */
  source: string;
  /** `ok`, `error`, `drift`, `throttled`, `unsupported`, `signed_out` or `invalid`. */
  outcome: string;
  /** The failure's fixed code (`status_5xx`, `timeout`, …); never a message. */
  error_code?: string;
  /** False for a path passed over because its last run failed and it is backing off or stopped. */
  called: boolean;
}

/** The record of an account's refresh (AL26). */
export interface AccountLastRefresh {
  /** When it ended (Unix ms). */
  finished_at_ms: number;
  /** `scheduled`, `stale` or `manual`. */
  trigger: 'scheduled' | 'stale' | 'manual' | (string & {});
  /** The path that served the account; absent when none did. */
  served_by?: string;
  /** The source the serving path's readings carry. */
  source?: string;
  /** `ok` when a path served, otherwise the last path's outcome. */
  outcome: string;
  windows: number;
  /** A path ran after another path failed, could not serve, or was passed over. */
  fell_back: boolean;
  /** The paths passed over, then the paths called, in order. */
  attempts: AccountRefreshAttempt[];
  /** The device whose refresh this was (AL39); absent from an older server. */
  device_id?: string;
}

/**
 * An account's credentials at a glance (AL4b; spec § "Credential summary"):
 * the coding agent's credential, the soft browser session and the hard
 * factors. Optional: a server that predates it omits the field.
 */
export interface AccountCredentialSummary {
  agent_credential: {
    /** `api_key`, `setup_token`, `issued_token`, `oauth`, `oauth_reusable`, `browser_session`. */
    kind:
      | 'api_key'
      | 'setup_token'
      | 'issued_token'
      | 'oauth'
      | 'oauth_reusable'
      | 'browser_session'
      | (string & {})
      | null;
    /** `API key`, `setup token`, `issued token`, `OAuth`, `browser session`. */
    label: string | null;
    device_id: string | null;
  };
  soft: { present: boolean; expires_at_ms: number | null; device_id: string | null };
  /** `factor_kinds`: `totp`, `passkey`, `email`, then any other kind. */
  hard: { factor_kinds: string[]; factor_count: number };
  /** The `source` of the facts that supplied `plan_tier`. */
  plan_tier_source: string | null;
}

/** `GET /api/v1/account-limits` and the SSE `snapshot` event. */
export interface AccountLimitsList {
  /** The server time freshness and availability were computed at (Unix ms). */
  now_ms: number;
  accounts: AccountLimits[];
  /** The device daemon's server synchronization (AL16); omitted by a server and by older daemons. */
  sync_status?: AccountLimitsSyncStatus;
  /** Where the answer comes from (AL40); omitted by an older daemon. */
  view?: AccountLimitsView;
}

/**
 * Where an account limits answer comes from (AL40;
 * specs/Account-Limits-Dashboard.md § "The `view` object"): the hub's fleet
 * view, or a marked local copy. On every list, one-account answer, history
 * answer and SSE `snapshot`, and as the SSE `view` event when it changes (a
 * fresh `snapshot` follows). An answer without it (an older daemon) reads as
 * `local`.
 */
export interface AccountLimitsView {
  /** `hub`, `local_fallback` (the hub could not be read), `local` (asked for), `local_only` (no hub configured). */
  origin: 'hub' | 'local_fallback' | 'local' | 'local_only' | (string & {});
  /** The hub's `[servers.<name>]` catalog name, when one is configured; never its URL. */
  hub?: string;
  /** `hub`: the hub's `now_ms`; otherwise the local copy's last merge with the hub, or `null` when it never merged (Unix ms). */
  as_of_ms: number | null;
  /** `local_fallback`: the first failure of the current outage (Unix ms). */
  hub_unreachable_since_ms?: number;
  /** `unreachable`, `timeout`, `refused`, `unavailable`, `unsupported`, `forced_local`, `not_configured`, and (AL49, a hub named by several addresses) `all_addresses_unreachable`, `all_addresses_timeout`; never response text. A later value reads as "could not be read". */
  reason?: string;
  /** `fleet` (the merged copy) or `own_device` (this device's rows only: the copy is older than `fallback-max-age`). */
  scope?: 'fleet' | 'own_device' | (string & {});
}

/** Where a device daemon's merged view comes from (AL16; SSE `sync_status`). */
export interface AccountLimitsSyncStatus {
  /** `local`, `connecting`, `connected` or `unreachable`. */
  state: string;
  /** The `[servers.<name>]` catalog name; omitted for `local`. */
  server?: string;
  /** The last successful exchange (Unix ms). */
  last_sync_at_ms?: number;
  /** Since when the server has failed (Unix ms); `unreachable` only. */
  unreachable_since_ms?: number;
  /** `unreachable`, `refused`, `device_identity_required`, `not_configured`, `local_store`. */
  reason?: string;
}

/** One stored latest-window row for a pulling device (`GET /account-limits/sync/windows`, AL16). */
export interface AccountLimitSyncWindow {
  account_id: string;
  agent: string;
  limit_provider: string;
  window_kind: string;
  scope: string;
  label: string | null;
  used_percent: number | null;
  used: number | null;
  limit_value: number | null;
  unit: string | null;
  status: string;
  reset_at_ms: number | null;
  window_seconds: number | null;
  observed_at_ms: number;
  source: string;
  source_detail: string | null;
  device_id: string;
  observation_id: string;
  local_seq: number | null;
  updated_at_ms: number;
}

/** `GET /account-limits/sync/windows` (AL16). */
export interface AccountLimitsSyncWindows {
  now_ms: number;
  windows: AccountLimitSyncWindow[];
}

/** Query of `GET /account-limits/{account_id}/history` (AL18). */
export interface AccountLimitHistoryQuery {
  /** The window's period (`rolling_5h`, `weekly`, …). Required. */
  window_kind: string;
  /** The window's scope; the account-wide window (`''`) when omitted. */
  scope?: string;
  /** Only rows observed at or after this time (Unix ms). */
  since_ms?: number;
  /** Only rows observed before this time (Unix ms). */
  until_ms?: number;
  /** With `until_ms`: also the rows observed at `until_ms` whose `observation_id` sorts before this one (page with the first row's `observed_at_ms` and `observation_id`). */
  before_observation_id?: string;
  /** At most this many rows, the newest of the range, 1-5000 (default 1000). Larger is refused (`400`). */
  limit?: number;
}

/** One stored history row of a window (AL18): a reading at its observation time. */
export interface AccountLimitHistoryRow {
  observed_at_ms: number;
  label: string | null;
  used_percent: number | null;
  used: number | null;
  limit_value: number | null;
  unit: string | null;
  status: string;
  reset_at_ms: number | null;
  window_seconds: number | null;
  source: string;
  source_detail: string | null;
  device_id: string;
  observation_id: string;
  /** It lay in the future of the storing database and never became the latest row. */
  future_skew: boolean;
}

/** `GET /account-limits/{account_id}/history` (AL18). */
export interface AccountLimitHistory {
  now_ms: number;
  account_id: string;
  window_kind: string;
  scope: string;
  limit: number;
  /** Older rows of the range were left out; read them with `until_ms` and `before_observation_id` = the first row's `observed_at_ms` and `observation_id`. */
  truncated: boolean;
  /** Oldest first. */
  rows: AccountLimitHistoryRow[];
  /** Where the answer comes from (AL40); omitted by an older server. */
  view?: AccountLimitsView;
}

/** SSE `window_updated`. */
export interface AccountLimitWindowUpdated {
  account_id: string;
  availability: AccountAvailability;
  window: AccountLimitWindow;
  /** The account's 5-hour limit after the change (AL48); absent for other providers and from an older server. */
  five_hour_limit?: AccountFiveHourLimit;
  now_ms: number;
}

/** SSE `credentials_updated`. */
export interface AccountCredentialsUpdated {
  account_id: string;
  signed_in: string;
  plan_tier: string | null;
  /** The subscription view after the change (AL31); absent from an older server. */
  subscription?: AccountSubscriptionView;
  /** The plan tier after the change (AL48); absent for other providers and from an older server. */
  plan?: AccountPlan;
  availability: AccountAvailability;
  credentials: AccountCredentialFacts[];
  /** AL4b; absent from servers that predate it. */
  credential_summary?: AccountCredentialSummary;
  now_ms: number;
}

/**
 * Body of the manual-refresh POSTs (AL11). Every field is optional.
 * `allow_browser` is reserved until the browser collectors (AL13).
 */
export interface AccountLimitsRefreshRequest {
  collectors?: string[];
  allow_browser?: boolean;
}

/** An account a refresh of all accounts did not start, and why. */
export interface AccountLimitsRefreshSkipped {
  account_id: string;
  /** `backoff`, `host_cap`, `no_collector`, `credential_unavailable`, … */
  reason: string;
  until_ms?: number;
  detail?: string;
}

/** `202` reply to a refresh POST. */
export interface AccountLimitsRefreshAccepted {
  refresh_id: string;
  accounts: string[];
  skipped?: AccountLimitsRefreshSkipped[];
}

/** `409` reply to `POST /account-limits/{account_id}/refresh`. */
export interface AccountLimitsRefreshRefused {
  reason: string;
  until_ms: number | null;
  detail?: string;
}

/** What `refreshAccountLimits` resolves to: accepted (`202`) or refused (`409`). */
export type AccountLimitsRefreshResult =
  | { status: 'accepted'; accepted: AccountLimitsRefreshAccepted }
  | { status: 'refused'; refused: AccountLimitsRefreshRefused };

/** SSE `refresh_started` (AL11). */
export interface AccountLimitsRefreshStarted {
  refresh_id: string;
  account_id: string;
  now_ms: number;
  /** Set on an unattended refresh's events (AL25): `scheduled` or `stale`. */
  trigger?: string;
  /** The collector an unattended run calls (AL26); absent on a manual refresh's events. */
  collector?: string;
}

/** SSE `refresh_finished` (AL11). */
export interface AccountLimitsRefreshFinished {
  refresh_id: string;
  account_id: string;
  /** `ok`, or why no reading was made (the refusal reasons, `throttled`, `drift`, …). */
  outcome: string;
  collector?: string;
  windows: number;
  until_ms?: number;
  detail?: string;
  now_ms: number;
  /** Set on an unattended refresh's events (AL25): `scheduled` or `stale`. */
  trigger?: string;
}

/** SSE `refresh_recorded` (AL26): an account's refresh record changed. */
export interface AccountLimitsRefreshRecorded {
  account_id: string;
  last_refresh: AccountLastRefresh;
  last_fallback?: AccountLastRefresh;
  now_ms: number;
}

/** One event of `GET /api/v1/account-limits/events`. */
export type AccountLimitsEvent =
  | { type: 'snapshot'; data: AccountLimitsList }
  | { type: 'window_updated'; data: AccountLimitWindowUpdated }
  | { type: 'credentials_updated'; data: AccountCredentialsUpdated }
  | { type: 'refresh_started'; data: AccountLimitsRefreshStarted }
  | { type: 'refresh_finished'; data: AccountLimitsRefreshFinished }
  | { type: 'refresh_recorded'; data: AccountLimitsRefreshRecorded }
  | { type: 'sync_status'; data: AccountLimitsSyncStatus }
  | { type: 'device_status_updated'; data: AccountLimitsDeviceStatusUpdated }
  | { type: 'view'; data: AccountLimitsView }
  | { type: 'refresh_pushed'; data: AccountLimitsRefreshPushed };

/**
 * One window observation of `POST /api/v1/account-limits/observations:batch`
 * (AL15). It carries no `device_id`: the server takes the device from the
 * credential. Devices and proxies post it; no UI calls the route.
 */
export interface AccountLimitObservationUpload {
  observation_id: string;
  local_seq: number;
  account_id: string;
  agent: string;
  limit_provider: string;
  window_kind: string;
  scope?: string;
  label?: string;
  used_percent?: number;
  used?: number;
  limit_value?: number;
  unit?: string;
  status: string;
  reset_at_ms?: number;
  window_seconds?: number;
  observed_at_raw_ms: number;
  reset_basis: 'absolute' | 'relative' | (string & {});
  source: string;
  source_detail?: string;
}

/** `POST /api/v1/account-limits/observations:batch`: at most 500, in `local_seq` order. */
export interface AccountLimitObservationsBatch {
  sent_at_ms: number;
  observations: AccountLimitObservationUpload[];
  /**
   * A synchronizing device's own latest rows that a repeated reading
   * refreshed without a history row, on the server's clock (AL16 review).
   */
  refreshed?: AccountLimitObservationUpload[];
  /** The sender's own credential facts the hub has not acknowledged (AL39). */
  facts?: AccountCredentialFactsUpload[];
  /** A device daemon's registry accounts (AL39). */
  roster?: AccountLimitsRoster;
  /** A device daemon's collector state, in-flight refreshes and refresh records (AL39). */
  device_status?: AccountLimitsDeviceStatus;
  /**
   * A proxy host's latest binding per account since the hub last acknowledged
   * them (EWS10): accepted only from a proxy credential, at most one element
   * per account.
   */
  bindings?: AccountBindingUpload[];
}

/**
 * An account's latest binding (EWS10): the decision reason and whether the
 * weekly reset ordering decided it (`ah_rest_api_contract::AccountLatestBinding`).
 */
export interface AccountLatestBinding {
  /** `policy`, `load_fallback`, `only_account`, … */
  reason: string;
  reset_ordering_decided: boolean;
  /** When the binding was made, on the proxy host's clock (Unix ms). */
  at_ms: number;
}

/** One element of a batch's `bindings` (EWS10): the account and its latest binding. */
export interface AccountBindingUpload extends AccountLatestBinding {
  account_id: string;
}

/**
 * One credential-facts row of a batch (AL39): the facts without `device_id`,
 * which the hub takes from the credential. Never a token, cookie or seed.
 */
export interface AccountCredentialFactsUpload {
  account_id: string;
  observation_id: string;
  signed_in: string;
  credential_kind?: string;
  access_expires_at_ms?: number;
  refresh_expires_at_ms?: number;
  issued_token_expires_at_ms?: number;
  session_expires_at_ms?: number;
  plan_tier?: string;
  last_verified_at_ms?: number;
  last_verify_result?: string;
  refresh_urgency?: string;
  factors?: AccountCredentialFactor[];
  observed_at_ms: number;
  source: string;
}

/** A device daemon's registry accounts (AL39): names and agents only. */
export interface AccountLimitsRoster {
  accounts: AccountLimitsRosterAccount[];
}

/** One account of a roster (AL39). */
export interface AccountLimitsRosterAccount {
  account_id: string;
  agent: string;
  name: string;
  created_at_ms?: number;
}

/** A device daemon's collector state, in-flight refreshes and refresh records (AL39). */
export interface AccountLimitsDeviceStatus {
  collectors: AccountLimitsDeviceCollector[];
  refreshing: AccountLimitsDeviceRefreshing[];
  last_refresh: AccountLimitsDeviceRefreshRecord[];
}

/** One collector row of a device status (AL39). */
export interface AccountLimitsDeviceCollector extends AccountLimitCollector {
  account_id: string;
}

/** One in-flight refresh of a device status (AL39). */
export interface AccountLimitsDeviceRefreshing extends AccountRefreshing {
  account_id: string;
}

/** One account's refresh records in a device status (AL39). */
export interface AccountLimitsDeviceRefreshRecord {
  account_id: string;
  last_refresh: AccountLastRefresh;
  last_fallback?: AccountLastRefresh;
}

/**
 * SSE `device_status_updated` (AL39): a device's collector state, in-flight
 * refreshes or refresh records changed on the hub; re-read those accounts.
 */
export interface AccountLimitsDeviceStatusUpdated {
  device_id: string;
  accounts: string[];
  now_ms: number;
}

/**
 * SSE `refresh_pushed` (AL40): after a manual refresh, the daemon pushed its
 * rows to the hub; `acked` says whether the hub acknowledged them. Sent only
 * by a daemon with a hub; the reading then arrives as the hub's
 * `window_updated`.
 */
export interface AccountLimitsRefreshPushed {
  refresh_id: string;
  account_id: string;
  acked: boolean;
  now_ms: number;
}

/** The acknowledgement, sent after the whole batch is committed. */
export interface AccountLimitObservationsAck {
  acked_through_seq: number;
  clock_skew_ms: number;
  /**
   * The optional members the hub stored (`facts`, `roster`,
   * `device_status`; AL39). Absent for a batch that carried none, and from a
   * hub older than AL39.
   */
  accepted?: string[];
}

/**
 * `409` answer to `POST /api/v1/account-limits/observations:batch`: another
 * observation of the device is stored under one of the batch's `local_seq`
 * numbers (the device lost or restored its database). The device renumbers
 * its unacknowledged observations above `resume_after_seq` (AL16 review).
 */
export interface AccountLimitObservationsConflict {
  reason: 'local_seq_conflict';
  resume_after_seq: number;
}

// =============================================================================
// Org-Chart & Heartbeat projection (`GET /api/v1/workspaces/{id}/org-chart`)
// =============================================================================
//
// Mirrors `crates/ah-rest-api-contract/src/org.rs`. Every optional field is
// ABSENT (never zero-filled) when its live source was not consulted or knows
// nothing; `liveSources` says which sources were read.

/** How a workspace is operated (`OrgAutonomyMode`). */
export type OrgAutonomyMode = 'department-owner' | 'zero-human';

/** Who answers blocking questions (`QuestionAutomationMode`). */
export type OrgQuestionAutomationMode = 'manager' | 'oracle-consensus';

/** A role's or person's spend envelope (`SpendEnvelopeNode`). */
export interface SpendEnvelopeNode {
  /** `monthly-usd = "unlimited"`; `monthlyUsd` is then absent */
  unlimited: boolean;
  monthlyUsd?: number;
}

/** One role of the topology (`OrgRoleNode`). */
export interface OrgRoleNode {
  id: string;
  title?: string;
  department?: string;
  /** Dotted request categories (`task.create`) */
  grants: string[];
  /** The role grants every category (`"*"`) */
  grantsAll: boolean;
  spendEnvelope?: SpendEnvelopeNode;
  /** The role's spend this month; absent when the spend ledger was not read */
  periodSpend?: RoleSpendNode;
}

/**
 * A role's accumulated spend in the current calendar month (UTC), from the
 * spend ledger's `role` scope (`RoleSpendNode`). API-equivalent USD.
 */
export interface RoleSpendNode {
  /** `0` when the ledger was read and the role spent nothing */
  spentUsd: number;
  /** `spent / envelope * 100`; absent without a finite envelope */
  envelopeUsedPercent?: number;
  /** `100 - envelopeUsedPercent`, floored at zero; absent with it */
  envelopeRemainingPercent?: number;
}

/** One person of the topology (`OrgPersonNode`). */
export interface OrgPersonNode {
  id: string;
  name?: string;
  roles: string[];
  /** Channel names only (`slack`, `telegram`), never handles */
  channels: string[];
  spendEnvelope?: SpendEnvelopeNode;
}

/** One escalation chain (`EscalationChainProjection`). */
export interface EscalationChainProjection {
  /** A dotted request category, or `default` */
  category: string;
  source: 'category' | 'default';
  roles: string[];
  people: string[];
}

export type OracleSessionStatus = 'active' | 'idle' | 'compacting' | 'hibernated';

/** What a live session source reports about a persistent agent (`OracleLiveStatus`). */
export interface OracleLiveStatus {
  status: OracleSessionStatus;
  sessionId?: string;
  lastEventCursor?: string;
  forkCacheHitRate?: number;
}

/** A persistent agent the workspace declares (`OracleHeartbeatNode`). */
export interface OracleHeartbeatNode {
  name: string;
  kind: 'oracle' | 'manager';
  consensusVoter: boolean;
  declaredBy: string[];
  live?: OracleLiveStatus;
}

export type HeartbeatRunStatus =
  | 'succeeded'
  | 'running'
  | 'failed'
  | 'misfired'
  | 'skipped'
  | 'cancelled';

/** What the scheduler reports about a heartbeat (`HeartbeatLiveStatus`). */
export interface HeartbeatLiveStatus {
  paused: boolean;
  lastRunAt?: string;
  lastRunStatus?: HeartbeatRunStatus;
  nextRunAt?: string;
  latestSessionId?: string;
  latestTaskId?: string;
}

/** A declared schedule or trigger (`DepartmentScheduleHeartbeat`). */
export interface DepartmentScheduleHeartbeat {
  id: string;
  kind: 'schedule' | 'trigger';
  title?: string;
  department?: string;
  cron?: string;
  source?: string;
  mode?: string;
  target?: string;
  ownerRole?: string;
  enabled: boolean;
  live?: HeartbeatLiveStatus;
}

export type CircuitBreakerStateNode = 'unlimited' | 'armed' | 'tripped' | 'unobserved';

/** One spend window of the breaker (`BreakerWindowStatus`). */
export interface BreakerWindowStatus {
  ceilingUsd?: number;
  spentUsd?: number;
  remainingUsd?: number;
  usedPercent?: number;
  exhausted?: boolean;
}

/** The workspace's spend circuit-breaker (`CircuitBreakerStatus`). */
export interface CircuitBreakerStatus {
  state: CircuitBreakerStateNode;
  spentKnown: boolean;
  daily: BreakerWindowStatus;
  monthly: BreakerWindowStatus;
  trippedWindows: string[];
  invalidObservation: boolean;
  minConsensusVendors: number;
  escalationTargetRole?: string;
  escalationPeople: string[];
}

/** Which live sources the projection consulted (`OrgChartLiveSources`). */
export interface OrgChartLiveSources {
  scheduledTasks: boolean;
  oracleSessions: boolean;
  spendLedger: boolean;
}

/** `GET /api/v1/workspaces/{id}/org-chart` (`WorkspaceOrgChartResponse`). */
export interface WorkspaceOrgChartResponse {
  workspaceId?: string;
  orgName?: string;
  templateName?: string;
  templateTitle?: string;
  autonomyMode: OrgAutonomyMode;
  questionAutomation: OrgQuestionAutomationMode;
  roles: OrgRoleNode[];
  people: OrgPersonNode[];
  escalationChains: EscalationChainProjection[];
  oracles: OracleHeartbeatNode[];
  heartbeats: DepartmentScheduleHeartbeat[];
  circuitBreaker: CircuitBreakerStatus;
  liveSources: OrgChartLiveSources;
}

// =============================================================================
// Workspace index: the daemon's in-memory index of a hosted checkout's issues
// and AREQ cards (specs/Agentic-Issue-Tracking.md § The Daemon's In-Memory
// Index; `ah_rest_api_contract::workspace_index`)
// =============================================================================

/**
 * An issue file's status: the first token of its `:status:` property when it
 * is in the Issue-Files vocabulary, else `nonconforming`.
 */
export type WorkspaceIssueStatus =
  | 'filed'
  | 'provisional'
  | 'open'
  | 'in_progress'
  | 'nonconforming';

/** The statuses the selector counts as live issues, in lifecycle order. */
export const LIVE_ISSUE_STATUSES: readonly WorkspaceIssueStatus[] = [
  'filed',
  'provisional',
  'open',
  'in_progress',
];

/**
 * An AREQ card's status as one checkout computes it: the AREQ ledger's stage
 * names (FM-REQ42) up to `implemented`, from the card's status tag and the
 * milestones that cite it, and the terminal ones.
 */
export type WorkspaceAreqStatus =
  | 'proposed'
  | 'approved'
  | 'planned'
  | 'implemented'
  | 'rejected'
  | 'superseded'
  | 'withdrawn';

/** The statuses the selector counts as outstanding AREQs. */
export const OUTSTANDING_AREQ_STATUSES: readonly WorkspaceAreqStatus[] = [
  'proposed',
  'approved',
  'planned',
];

/** `GET /api/v1/workspaces/{id}/index`. */
export interface WorkspaceIndexSummary {
  workspaceId: string;
  /** Changes whenever any indexed file changed. */
  revision: string;
  computedAt: string;
  issues: {
    /** filed + provisional + open + in_progress. */
    live: number;
    /** Every `issues/*.org` file. */
    total: number;
    byStatus: Record<WorkspaceIssueStatus, number>;
    /** `issues/*.md` files from before the org migration; not listed. */
    legacyMarkdown: number;
  };
  areqs: {
    /** proposed + approved + planned. */
    outstanding: number;
    total: number;
    byStatus: Record<WorkspaceAreqStatus, number>;
    /** Headings naming an AREQ at a level other than `###` (not cards). */
    uncarded: number;
  };
}

/** One `issues/*.org` file: its title and the drawer's required properties (Issue-Files.md). */
export interface WorkspaceIssue {
  /** The file stem, used in URLs. */
  name: string;
  /** `issues/<name>.org`. */
  path: string;
  /** `#+TITLE:`, or the name. */
  title: string;
  status: WorkspaceIssueStatus;
  /** `:status:` as written; `null` when absent. */
  statusText: string | null;
  /** `:recorded:`, `YYYY-MM-DD`. */
  recorded: string | null;
  /** `:observed_in:`, `<repo> @ <short sha>`. */
  observedIn: string | null;
  /** `:area:`. */
  area: string | null;
}

/** `GET /api/v1/workspaces/{id}/issues`. */
export interface WorkspaceIssueList {
  revision: string;
  computedAt: string;
  items: WorkspaceIssue[];
  truncated: boolean;
}

/** `GET /api/v1/workspaces/{id}/issues/{name}`. */
export interface WorkspaceIssueDetail extends WorkspaceIssue {
  /** The file's org source; the client renders it. */
  text: string;
  truncated: boolean;
}

/** A milestone that cites an AREQ. */
export interface WorkspaceAreqMilestone {
  file: string;
  id: string;
  title: string;
  /** The milestone's `:status:` as written. */
  status: string;
}

/** One AREQ card: what its heading and body carry, and the milestones citing it. */
export interface WorkspaceAreq {
  id: string;
  /** The heading text after the id, without the status tag. */
  title: string;
  specPath: string;
  /** 1-based line of the card's heading. */
  line: number;
  status: WorkspaceAreqStatus;
  /** The heading's `[status:…]` tag as written, or `null`. */
  statusTag: string | null;
  outstanding: boolean;
  /** The card body, Markdown, without its heading; cards are short. */
  text: string;
  milestones: WorkspaceAreqMilestone[];
}

/** `GET /api/v1/workspaces/{id}/areqs`. */
export interface WorkspaceAreqList {
  revision: string;
  computedAt: string;
  items: WorkspaceAreq[];
  truncated: boolean;
}

/** `GET /api/v1/workspaces/{id}/areqs/{areqId}`. */
export interface WorkspaceAreqDetail extends WorkspaceAreq {
  /** The spec section the card sits in. */
  section: {
    heading: string;
    startLine: number;
    text: string;
    truncated: boolean;
  };
}

// =============================================================================
// Workspace Template catalog (`GET /api/v1/extensions?category=workspace-template`)
// =============================================================================

/** One declared `[[options]]` entry of a template (`TemplateOptionNode`). */
export interface TemplateOptionNode {
  key: string;
  /** `string`, `bool`, `int`, `enum`, `secret-ref` or `duration` */
  type: string;
  label?: string;
  description?: string;
  /** The default, spelled as `--set` takes it */
  default?: string;
  enumValues?: string[];
  required: boolean;
}

export interface TemplateDirectoryNode {
  path: string;
  hasReadme: boolean;
}

export interface TemplateRoleNode {
  id: string;
  title?: string;
  department?: string;
  grants: string[];
  /** As written in the manifest: a USD integer, `unlimited` or `${options.<key>}` */
  monthlySpendUsd?: string;
}

export interface TemplateScheduleNode {
  id: string;
  title?: string;
  department?: string;
  /** As written in the manifest (may hold `${options.<key>}`) */
  cron: string;
  target: string;
  ownerRole?: string;
}

export interface TemplateTriggerNode {
  id: string;
  title?: string;
  source: string;
  mode?: string;
  target?: string;
  ownerRole?: string;
}

export interface TemplateEscalationNode {
  category: string;
  roles: string[];
}

/** A Workspace Template Extension (`WorkspaceTemplateExtension`). */
export interface WorkspaceTemplateExtension {
  name: string;
  title?: string;
  version: string;
  description: string;
  categories: string[];
  source: 'built-in' | 'installed';
  autonomyMode: OrgAutonomyMode;
  enabledPractices: string[];
  recommendedConnectors: string[];
  options: TemplateOptionNode[];
  directories: TemplateDirectoryNode[];
  roles: TemplateRoleNode[];
  escalation: TemplateEscalationNode[];
  schedules: TemplateScheduleNode[];
  triggers: TemplateTriggerNode[];
}

/** `GET /api/v1/extensions?category=workspace-template`. */
export interface WorkspaceTemplateCatalogResponse {
  extensions: WorkspaceTemplateExtension[];
  /** One line per Extension whose manifest could not be read */
  problems: string[];
}

// =============================================================================
// Department Connector catalog
// (`GET /api/v1/extensions?category=saas-connector|department-preset`)
// =============================================================================

/** One `write_gated_tools` rule of a connector policy. */
export interface ConnectorWriteGatedToolNode {
  tool: string;
  /** `spend.approve`, `publication.approve` or `legal.approve` */
  approvalCategory: string;
  /** The argument path of the amount checked against spend envelopes */
  amountField?: string;
  /** The workspace-relative directory proposal artifacts are written to */
  artifactDir: string;
}

/** A `saas-connector` Extension's `[connector_policy]`, as written. */
export interface ConnectorPolicyNode {
  /** `finance`, `marketing`, `legal`, `ops`, … */
  department: string;
  allowedEgressHosts: string[];
  shieldPatterns: string[];
  readOnlyTools: string[];
  writeGatedTools: ConnectorWriteGatedToolNode[];
  /** `*` forbids every tool that is not read-only */
  forbiddenTools: string[];
}

/** The `--mode` the connector server is started with. */
export interface ConnectorAccessModeNode {
  /** `read-only` or `write-gated`; absent when the option has no default */
  default?: string;
  /** The option key when the mode is selectable; absent when fixed */
  option?: string;
  /** The selectable modes, or the one fixed mode */
  values: string[];
}

/**
 * One credential a connector declares (`[[credentials]]` or
 * `[[executor_credentials]]`), as written, with the command that seals it.
 * Manifest facts only: no state, and never a secret.
 */
export interface ConnectorDeclaredCredentialNode {
  /** `--credential` */
  name: string;
  /** `--service`, the vault service it is sealed under (operator decision H) */
  service?: string;
  /** `api_key`, `oauth_subscription` or `bearer_token` */
  kind: string;
  /** The scopes the manifest declares, in manifest order */
  scopes: string[];
  /** The `ah credentials add` command, the same text as the `ah workspace init --with` hint */
  addCommand: string;
}

/** A `saas-connector` or `department-preset` Extension. */
export interface ConnectorCatalogExtension {
  name: string;
  title?: string;
  version: string;
  description: string;
  categories: string[];
  source: 'built-in' | 'installed';
  /** A preset's members, in declaration order */
  dependsOn: string[];
  /** Present for a `saas-connector` */
  connectorPolicy?: ConnectorPolicyNode;
  accessMode?: ConnectorAccessModeNode;
  /** A connector's session credentials; omitted when none */
  credentials?: ConnectorDeclaredCredentialNode[];
  /** A connector's executor credentials (approved calls only, never a session); omitted when none */
  executorCredentials?: ConnectorDeclaredCredentialNode[];
}

/** `GET /api/v1/extensions?category=saas-connector|department-preset`. */
export interface ConnectorCatalogResponse {
  extensions: ConnectorCatalogExtension[];
  /** One line per Extension whose manifest could not be read */
  problems: string[];
}

// =============================================================================
// Extension credential status
// (`GET /api/v1/extensions/{name}/credential-status`, operator decision R).
// It never carries a secret or token.
// =============================================================================

/** Whether the server could read its device vault. */
export type CredentialVaultState = 'readable' | 'absent' | 'locked' | 'unreadable';

/** Where a declared credential stands in the vault. */
export type DeclaredCredentialState = 'sealed' | 'missing' | 'ambiguous' | 'unknown';

/** The secret-free facts of a sealed OAuth bundle. */
export interface CredentialOAuthStatus {
  /** Access-token expiry, Unix seconds; absent when the bundle records none */
  expiresAt?: number;
  /** Whether `expiresAt` is at or before the server's clock */
  expired: boolean;
  /** Whether a refresh token is sealed (whether, never which) */
  refreshTokenStored: boolean;
}

/**
 * Who uses a declared credential: `session` for a `[[credentials]]` entry,
 * `executor` for an `[[executor_credentials]]` entry, which only the server's
 * executor of an approved call binds.
 */
export type DeclaredCredentialRole = 'session' | 'executor';

/** One `[[credentials]]` or `[[executor_credentials]]` entry and its vault state. */
export interface DeclaredCredentialStatus {
  name: string;
  /**
   * Always sent by a current server. A server from before it omits it and
   * lists session credentials only, so a reader takes a missing `role` as
   * `session` (`specs/REST-Service/API.md` §"Extensions", "Versioning").
   */
  role?: DeclaredCredentialRole;
  /** `api_key`, `oauth_subscription` or `bearer_token` */
  kind: string;
  state: DeclaredCredentialState;
  /** The matched entry's vault service; present only when `sealed` */
  service?: string;
  /** Present when the matched entry is an OAuth bundle */
  oauth?: CredentialOAuthStatus;
  /** For a sealed connector credential: the hosts the broker would release it to */
  intersectedHosts?: string[];
}

/** `GET /api/v1/extensions/{name}/credential-status`. */
export interface ExtensionCredentialStatusResponse {
  name: string;
  vault: CredentialVaultState;
  /** Why the vault is `locked` or `unreadable` */
  vaultProblem?: string;
  /** The session credentials, then the executor credentials, each in manifest order */
  credentials: DeclaredCredentialStatus[];
}

// =============================================================================
// Write-gated connector tool proposals (`GET /api/v1/proposals[/{id}]`).
// The server's `Proposal` is snake_case on the wire.
// =============================================================================

/** A proposal's decision state. */
export type ConnectorProposalStatus = 'pending' | 'approved' | 'rejected';

/** One level of a proposal's approval route. */
export interface ConnectorProposalRoutedLevel {
  role: string;
  people: string[];
  /** Those whose spend envelope covers the amount */
  covering: string[];
  role_covers?: boolean;
}

/** Where a proposal was routed. */
export interface ConnectorProposalRouting {
  category: string;
  amount_usd?: number;
  chain: string[];
  levels: ConnectorProposalRoutedLevel[];
  /** Index into `levels` approvers were notified at */
  notify_level?: number;
  /** `unrestricted`, `routed`, `envelope_exhausted` or `no_approver` */
  outcome: string;
}

/** The decision, once made. */
export interface ConnectorProposalDecision {
  subject: string;
  person?: string;
  at: string;
  note?: string;
  /**
   * Which proof of the local owner decided: `approver_token`, `gui_token` or
   * `webui_session`. Absent for a signed-in principal and for decisions
   * recorded before it existed.
   */
  credential?: string;
}

/** The body of `POST /api/v1/proposals/{id}/approve` and `…/reject`. */
export interface ConnectorProposalDecideRequest {
  /** The approver's note; required (non-blank) to reject. */
  note?: string;
}

/** An over-envelope approval attempt that was escalated. */
export interface ConnectorProposalEscalation {
  from_subject: string;
  from_person?: string;
  to_role?: string;
  at: string;
}

/** The receipt of an ended execution. */
export interface ConnectorProposalReceipt {
  /** `effect_performed`, `execution_failed` or `dispatch_failed` */
  outcome: string;
  idempotency_key: string;
  status?: number;
  response: unknown;
  at: string;
  attempts: number;
}

/** Where an approved proposal's effect stands. */
export interface ConnectorProposalExecution {
  /** `not_started`, `executing`, `executed`, `failed` or `ambiguous` */
  state: string;
  receipt?: ConnectorProposalReceipt;
  retryable?: boolean;
  reason?: string;
}

/** A held write-gated tool call. */
export interface ConnectorProposal {
  /** `prop_<ULID>` */
  id: string;
  extension: string;
  department: string;
  tool: string;
  approval_category: string;
  /** The exact tool-call arguments that run on approval */
  arguments: unknown;
  amount_usd?: number;
  session_id?: string;
  artifact_path: string;
  summary: string;
  supporting_documents: string[];
  created_at: string;
  routing: ConnectorProposalRouting;
  status: ConnectorProposalStatus;
  decision?: ConnectorProposalDecision;
  escalations: ConnectorProposalEscalation[];
  execution: ConnectorProposalExecution;
}

/** `GET /api/v1/proposals`. */
export interface ConnectorProposalListResponse {
  /** Oldest first */
  proposals: ConnectorProposal[];
}

/** The filters of `GET /api/v1/proposals`. */
export interface ConnectorProposalListQuery {
  department?: string;
  status?: ConnectorProposalStatus;
}

/**
 * Body of `POST /api/v1/workspaces/{id}/template`: the server-side
 * `ah workspace init --template [--set k=v] [--with c] [--dry-run]`. It names
 * no path; the workspace is the one addressed in the URL.
 */
export interface ApplyWorkspaceTemplateRequest {
  /** The template Extension name */
  template: string;
  /** Option overrides by key; a key must not contain `=` */
  overrides?: Record<string, string>;
  /** Connector Extensions to enable, in order */
  connectors?: string[];
  /** Compute and return the plan and write nothing */
  dryRun?: boolean;
}

/**
 * Answer of `POST /api/v1/workspaces/{id}/template`: the documents
 * `ah workspace init --template ... --json` prints (snake_case keys), with
 * `plan.root` `.` and `plan.configuration.path` `.agents/workspace.toml`.
 */
export interface ApplyWorkspaceTemplateResponse {
  dryRun: boolean;
  plan: WorkspaceTemplatePlan;
  /** What the apply did; `null` for a dry run */
  applied: WorkspaceTemplateApplyReport | null;
}

/** One managed configuration key of a plan. */
export interface WorkspaceTemplateKeyChange {
  key: string;
  change: 'add' | 'update' | 'unchanged';
  old?: unknown;
  new: unknown;
}

/**
 * The `WorkspaceTemplatePlan` of `ah workspace init --json`: only the parts a
 * client reads are typed; the rest is carried as the server sent it.
 */
export interface WorkspaceTemplatePlan {
  root: string;
  configuration: {
    path: string;
    exists: boolean;
    changes: WorkspaceTemplateKeyChange[];
  };
  /** Actionable next steps for what could not be resolved */
  hints: string[];
  [key: string]: unknown;
}

/** The `ApplyReport` of `ah workspace init --json`. */
export interface WorkspaceTemplateApplyReport {
  marker_written: boolean;
  configuration_changed: boolean;
  directories_created: string[];
  readmes_created: string[];
}

// ---------------------------------------------------------------------------
// Approval requests (specs/Interactive-Login-Requests.md § Approval requests
// and session capabilities, APR-AREQ1/2/4). These mirror
// `crates/ah-rest-api-contract/src/approvals.rs`.
// ---------------------------------------------------------------------------

/** What kind of step an approval request asks a person to approve. */
export type ApprovalStepKind =
  | 'message'
  | 'offer'
  | 'transfer'
  | 'payment'
  | 'contract'
  | 'captcha'
  | 'site_pack'
  | 'site_pack_promotion'
  | 'site_pack_publication';

/** One labelled fact the person needs to judge the step. */
export interface ApprovalDetail {
  label: string;
  value: string;
}

/** The step's exact content: what will happen if it is approved. */
export interface ApprovalStep {
  kind: ApprovalStepKind;
  /** One line saying what will happen. */
  summary: string;
  /** Who it is addressed to or concerns. */
  counterparty?: string;
  template?: string;
  templateFields?: Record<string, string>;
  renderedFromTemplate?: boolean;
  /** The exact text of a message; only a step with text can be edited. */
  text?: string;
  details?: ApprovalDetail[];
  site?: string;
  /** Amount in minor units of `currency`. */
  amountMinor?: number;
  currency?: string;
}

/** One piece of what the agent gathered. */
export interface ApprovalEvidence {
  kind: string;
  label: string;
  reference?: string;
  excerpt?: string;
}

export type ApprovalActorKind = 'person' | 'agent' | 'system';

/** One append-only audit entry of an approval request. */
export interface ApprovalAuditEntry {
  at: string;
  event: string;
  actor?: string;
  actorKind: ApprovalActorKind;
  grant?: string;
  detail?: string;
  /** For a `policy_changed` entry: what changed (APR-AREQ10). */
  policyChange?: PolicyChangeRecord;
}

/** How a request was answered. */
export interface ApprovalDecisionRecord {
  outcome: 'approved' | 'rejected';
  decidedBy: string;
  decidedAt: string;
  approvedText?: string;
  edited: boolean;
  reason?: string;
  /** Who settled it (APR-AREQ9): a person, a grant or the workspace policy. */
  kind?: DecisionKind;
  /** For a policy settlement, `policy:<policy id>@<revision>`. */
  subject?: string;
  /** For a policy settlement, the entry that decided. */
  policy?: PolicySettlement;
}

/** Who settled a request (APR-AREQ9). */
export type DecisionKind = 'person' | 'grant' | 'policy';

/** The entry of the workspace policy that settled a step (APR-AREQ9). */
export interface PolicySettlement {
  scope: 'org' | 'workspace';
  /** The workspace whose policy it was; absent for the tenant default. */
  workspace?: string;
  revision: number;
  key: string;
  context: PolicyContext;
  effect: PolicyEffect;
}

/** A step the workspace policy settled, waiting out its cancel window (APR-AREQ9). */
export interface ApprovalPendingPolicy {
  policyId: string;
  settlement: PolicySettlement;
  capabilities: string[];
  /** The entries a use was recorded on; omitted when there are none. */
  uses?: string[];
  /** When it runs unless cancelled (ISO 8601). */
  runsAt: string;
}

/** A granted step waiting out its cancel window. */
export interface ApprovalPendingGrant {
  grantId: string;
  capability: string;
  /** When the step runs unless cancelled (ISO 8601). */
  runsAt: string;
  /**
   * The grants that cover the further categories the request requires (the
   * `sign` grant of a lease); omitted when there are none.
   */
  alsoGrantIds?: string[];
}

/**
 * How the person's step on a request's surface is known to be done: their
 * confirmation (approving the request), or a confirmation page Agent Harbor
 * verifies by reading the surface's address.
 */
export type ApprovalCompletion =
  | { kind: 'person_confirms' }
  | { kind: 'page_url_starts_with'; url: string };

/** The live page an approval request carries, prepared up to the person's step. It is not recorded. */
export interface ApprovalSurface {
  /** The page the surface opens on (http or https). */
  url: string;
  completion: ApprovalCompletion;
  /** The id of the vault payment method Agent Harbor fills the payment from; never its details. */
  paymentMethod?: string;
}

/** An approval request as `GET /api/v1/approval-requests` serves it. */
export interface ApprovalRequest {
  id: string;
  status: LoginStatus;
  /** The Organizational-Context category a decider must hold. */
  category: string;
  step: ApprovalStep;
  evidence?: ApprovalEvidence[];
  taskId?: string;
  sessionId?: string;
  requestedBy?: string;
  surface?: ApprovalSurface;
  createdAt: string;
  completedAt?: string;
  expiresAt?: string;
  decision?: ApprovalDecisionRecord;
  coveredBy?: string;
  /**
   * The grants that covered the further categories the request required (the
   * `sign` grant of a lease), when no person had to; omitted when there are none.
   */
  alsoCoveredBy?: string[];
  pendingGrant?: ApprovalPendingGrant;
  /** A step the workspace policy settled, waiting out its cancel window. */
  pendingPolicy?: ApprovalPendingPolicy;
  /** Who settled it: `person`, `grant:<id>` or `policy:<id>@<revision>`. */
  settledBy?: string;
  /** The current revision of the policy the step's workspace reads (answers to an agent). */
  policyRevision?: number;
  audit: ApprovalAuditEntry[];
  links: { self: string; decision: string; withdraw: string };
}

/** Response of `GET /api/v1/approval-requests`. */
export interface ApprovalRequestListResponse {
  items: ApprovalRequest[];
  total: number;
}

// ---------------------------------------------------------------------------
// The capability policy (specs/Interactive-Login-Requests.md APR-AREQ7 to
// APR-AREQ11). These mirror `crates/ah-rest-api-contract/src/capability_policy.rs`
// and the policy types of `approvals.rs`.
// ---------------------------------------------------------------------------

/** What the policy does with an operation, loosest first. */
export type PolicyEffect = 'unattended' | 'approval' | 'denied';

/** Who asks for a step: an agent session, or the server for a trigger. */
export type PolicyContext = 'session' | 'trigger';

/** How consequential a capability's step is, least to most. */
export type CapabilityClass =
  | 'read'
  | 'local'
  | 'draft'
  | 'record'
  | 'outward'
  | 'spend'
  | 'binding';

/** The presets Agent Harbor owns (APR-AREQ8), strictest first. */
export type PolicyPreset =
  | 'approve-all'
  | 'standard'
  | 'unattended-reads'
  | 'unattended-drafts'
  | 'unattended-internal'
  | 'unattended-all';

/** The limits of a grant or of an unattended policy entry; amounts in minor units. */
export interface CapabilityLimits {
  maxPerStepMinor?: number;
  periodCap?: { maxMinor: number; windowSeconds: number };
  currency?: string;
  counterparties?: string[];
  sites?: string[];
  templates?: string[];
}

/** One entry of a workspace policy: an effect for both contexts or for each. */
export interface PolicyEntry {
  effect?: PolicyEffect;
  session?: PolicyEffect;
  trigger?: PolicyEffect;
  limits?: CapabilityLimits;
  cancelWindowSeconds?: number;
}

/** One entry of an organization cap: the loosest effect a workspace may set. */
export interface PolicyCapEntry {
  effect?: PolicyEffect;
  session?: PolicyEffect;
  trigger?: PolicyEffect;
  limits?: CapabilityLimits;
  minCancelWindowSeconds?: number;
}

/** Where an effect came from. */
export type EffectSource =
  | { kind: 'entry'; key: string }
  | { kind: 'preset'; preset: PolicyPreset; key: string }
  | { kind: 'default' }
  | { kind: 'refines'; capability: string; from: EffectSource }
  | { kind: 'sessionDeny'; by: string }
  | { kind: 'cap'; layer: string; key: string };

/** The effect of one operation in one context, and why. */
export interface ContextEffect {
  effect: PolicyEffect;
  source: EffectSource;
}

/** The effective effects of one operation (a capability, and its tier for a connector tool). */
export interface OperationEffect {
  capability: string;
  tier?: string;
  class: CapabilityClass;
  session: ContextEffect;
  trigger?: ContextEffect;
}

/** One capability of the registry, and with `?workspace=` its effects. */
export interface CapabilitySummary {
  name: string;
  family: string;
  class: CapabilityClass;
  bundle: string;
  refines?: string;
  defaultCancelWindowSeconds: number;
  limitFields: Array<'amount' | 'counterparties' | 'sites' | 'templates'>;
  tiers?: string[];
  hasTriggerOperation: boolean;
  effects?: OperationEffect[];
}

/** One entry a policy change touched, with its old and new values. */
export interface PolicyEntryChange {
  key: string;
  before?: unknown;
  after?: unknown;
}

/** A capability whose effective effect a change changed, in one context. */
export interface EffectChange {
  capability: string;
  tier?: string;
  context: PolicyContext;
  before: PolicyEffect;
  after: PolicyEffect;
}

/** What a `policy_changed` audit entry records (APR-AREQ10). */
export interface PolicyChangeRecord {
  credential: string;
  revisionBefore: number;
  revisionAfter: number;
  presetBefore?: PolicyPreset;
  presetAfter?: PolicyPreset;
  entries: PolicyEntryChange[];
  fields: string[];
  effective: EffectChange[];
}

/** A capability policy as `GET /api/v1/capability-policy` serves it. */
export interface CapabilityPolicy {
  scope: 'org' | 'workspace';
  workspace?: string;
  /** The workspace asked for has no policy of its own; this is the tenant default. */
  inherited: boolean;
  revision: number;
  ceiling: unknown[];
  defaults: Array<{ capability: string; deny?: boolean } & Record<string, unknown>>;
  profiles: Record<string, unknown[]>;
  templates: Record<string, unknown>;
  preset: PolicyPreset;
  effects: Record<string, PolicyEntry>;
  cap: Record<string, PolicyCapEntry>;
  audit: ApprovalAuditEntry[];
}

/** Body of `PUT /api/v1/capability-policy/{scope}`: a field left out keeps its value. */
export interface CapabilityPolicyUpdate {
  ceiling?: unknown[];
  defaults?: unknown[];
  profiles?: Record<string, unknown[]>;
  templates?: Record<string, unknown>;
  preset?: PolicyPreset;
  effects?: Record<string, PolicyEntry>;
  cap?: Record<string, PolicyCapEntry>;
}

/** A preset and its entries (`GET /api/v1/capability-policy/presets`). */
export interface PresetDescription {
  name: PolicyPreset;
  description: string;
  effects: Record<string, PolicyEntry>;
}

/** What a policy change would do (`POST /api/v1/capability-policy/{scope}/preview`). */
export interface PolicyPreview {
  /** The change as it would be audited, with every effective change. */
  change: PolicyChangeRecord;
  /** How saving it confirms the person: the server asks the OS, or a passkey. */
  confirmation?: 'os' | 'passkey';
  /** The keys of unattended entries with no limits. */
  uncapped: string[];
}

/** One pending request a loosening would let the policy settle (APR-AREQ10). */
export interface PendingSettlement {
  requestId: string;
  summary: string;
  capabilities: string[];
  approvable: boolean;
  whyNot?: string;
}

/** The pending requests the policy would settle, and those settled after a POST. */
export interface PendingSettlements {
  revision: number;
  items: PendingSettlement[];
  settled?: string[];
}

/** Body of `POST /api/v1/approval-requests/{id}/decision`. */
export interface ApprovalDecisionRequest {
  decision: 'approve' | 'reject';
  /** The text to send instead of the agent's (edit-and-approve; text steps only). */
  editedText?: string;
  /** Required for a rejection. */
  reason?: string;
}

// ---------------------------------------------------------------------------
// The hosted person credential (specs/Interactive-Login-Requests.md APR-AREQ6,
// the hosted passkey). These mirror
// `crates/ah-rest-api-contract/src/person_passkeys.rs`. On a hosted deployment
// a person confirms an approval request, its surface, or a payment-capability
// grant with a WebAuthn passkey assertion with user verification. Binary
// WebAuthn fields are base64url without padding, as
// `PublicKeyCredential.toJSON()` spells them.
// ---------------------------------------------------------------------------

/** What a passkey assertion confirms. */
export type PersonPasskeyPurpose =
  | 'approval_request'
  | 'payment_capability'
  | 'passkey_registration';

/**
 * The options of a ceremony: pass `publicKey` (after decoding its base64url
 * fields, or through `PublicKeyCredential.parseCreationOptionsFromJSON` /
 * `parseRequestOptionsFromJSON`) to `navigator.credentials.create()` or `.get()`.
 */
export interface PersonPasskeyOptions {
  publicKey: Record<string, unknown>;
  /** When the challenge stops being accepted (RFC 3339). */
  expiresAt: string;
}

/** The `response` of a registration (`AuthenticatorAttestationResponseJSON`). */
export interface PersonPasskeyAttestationResponse {
  clientDataJSON: string;
  attestationObject: string;
}

/** The credential `navigator.credentials.create()` returned. */
export interface PersonPasskeyAttestationCredential {
  id: string;
  type: 'public-key';
  response: PersonPasskeyAttestationResponse;
}

/** Body of `POST /api/v1/person-passkeys/registration`. */
export interface RegisterPersonPasskey {
  nickname?: string;
  credential: PersonPasskeyAttestationCredential;
}

/** Response of `POST /api/v1/person-passkeys/registration`. */
export interface PersonPasskeyRegistered {
  credentialId: string;
  nickname: string;
}

/** Body of `POST /api/v1/person-passkeys/assertion/options`. */
export interface PersonPasskeyAssertionOptionsRequest {
  purpose: PersonPasskeyPurpose;
  /** The approval request, for `approval_request` only. */
  requestId?: string;
}

/** The `response` of an assertion (`AuthenticatorAssertionResponseJSON`). */
export interface PersonPasskeyAssertionResponse {
  clientDataJSON: string;
  authenticatorData: string;
  signature: string;
  userHandle?: string;
}

/** The credential `navigator.credentials.get()` returned. */
export interface PersonPasskeyAssertionCredential {
  id: string;
  type: 'public-key';
  response: PersonPasskeyAssertionResponse;
}

/** Body of `POST /api/v1/person-passkeys/assertion`. */
export interface PersonPasskeyAssertion {
  credential: PersonPasskeyAssertionCredential;
}

/** The confirmation the server holds after an accepted assertion. */
export interface PersonPasskeyConfirmation {
  purpose: PersonPasskeyPurpose;
  requestId?: string;
  expiresAt: string;
}

// ---------------------------------------------------------------------------
// Prepared compute orders (specs/Fleet-Balance/Compute-Remedies.md § 7,
// FBAL-AREQ9). These mirror `crates/ah-rest-api-contract/src/compute_orders.rs`.
// An order is raised as an approval request needing `spend.approve`, and
// `legal.approve` too for a contract, a lease or a colocation.
// ---------------------------------------------------------------------------

/** How a recommendation adds compute. Every kind but `buy` is a contract. */
export type AcquisitionKind = 'buy' | 'colocate' | 'lease';

/** Who the order is placed with. */
export interface Vendor {
  name: string;
  /** The vendor's site (a host name, e.g. `shop.vendor.example.test`). */
  site: string;
}

/** What an executor bought by an order line reports when it enrolls. */
export interface ExecutorExpectation {
  os?: string;
  arch?: string;
  minCpuCores?: number;
  minMemoryGib?: number;
}

/** One line an acquisition review recommends. */
export interface RecommendedLine {
  description: string;
  quantity: number;
  /** Unit price in minor units of the recommendation's currency. */
  unitPriceMinor: number;
  /** Where the price was read. */
  priceSource: string;
  /** When the price was read (`YYYY-MM-DD`). */
  priceAsOf: string;
  /** The machine the line adds, when it adds one. */
  expect?: ExecutorExpectation;
}

/** An acquisition review's recommendation to buy, colocate or lease compute. */
export interface AcquisitionRecommendation {
  reviewId: string;
  kind: AcquisitionKind;
  vendor: Vendor;
  /** ISO 4217 code in capitals. */
  currency: string;
  lines: RecommendedLine[];
  /** A purchase that also signs a contract (needs `legal.approve`). */
  contract?: boolean;
  /** The checkout page prepared up to the payment. */
  checkoutUrl?: string;
  /** The vault payment method id the payment is filled from. */
  paymentMethod?: string;
  /** The order-confirmation page; spend-only orders with a checkout page only. */
  confirmationUrl?: string;
}

/** One line of a prepared order. */
export interface OrderLine {
  description: string;
  quantity: number;
  unitPriceMinor: number;
  lineTotalMinor: number;
  priceSource: string;
  priceAsOf: string;
  expect?: ExecutorExpectation;
}

/** An executor that enrolled for a line of an order. */
export interface EnrollmentMatch {
  executorId: string;
  /** The zero-based index of the order line it counts for. */
  line: number;
  at: string;
}

/** Whether the machines an order bought have enrolled. */
export interface OrderVerification {
  matches?: EnrollmentMatch[];
  /** Set once every machine line has all its executors. */
  verifiedAt?: string;
}

/** The order an approval request carries. */
export interface PreparedOrder {
  reviewId: string;
  kind: AcquisitionKind;
  vendor: Vendor;
  currency: string;
  lines: OrderLine[];
  totalMinor: number;
  /** Delivery details from the organization's acquisition document. */
  delivery?: ApprovalDetail[];
  /** Hosting details from the organization's acquisition document. */
  hosting?: ApprovalDetail[];
  /** The acquisition document's file name. */
  document: string;
  expiresAt: string;
  /** The categories a person needs (`spend.approve`, and `legal.approve`). */
  requires: string[];
  verification?: OrderVerification;
}

/** Body of `POST /api/v1/compute-orders`. */
export interface CreateComputeOrder {
  recommendation: AcquisitionRecommendation;
  /** When the order lapses (ISO 8601, in the future). */
  expiresAt: string;
  sessionId?: string;
  taskId?: string;
}

/** A compute order as `POST /api/v1/compute-orders` and `GET /api/v1/compute-orders/{id}` serve it. */
export interface ComputeOrder {
  request: ApprovalRequest;
  order: PreparedOrder;
}

// =============================================================================
// Session usage summary (specs/REST-Service/API.md § Session Usage Summary and
// § The usage-summary stream; specs/WebUI-PRD.md WPAR-AREQ1, WPAR-AREQ2)
// Mirrors crates/ah-rest-api-contract/src/usage_summary.rs and the
// `SessionUsage*` schemas of public-repo/api/openapi.json (camelCase wire form;
// `tests/usage-summary-types.test.ts` fails when a field is added to or removed
// from one side only). Dollars are integer millionths of a dollar. The server
// computes every figure; a client renders what the summary carries.
// =============================================================================

/**
 * The compact cost of a session list item (`cost` of each item of
 * `GET /api/v1/sessions`; REST-Service/API.md § List Sessions, § Session watch
 * streams). Mirrors `ah_rest_api_contract::SessionListCost`: the same three
 * fields as the summary's `cost`, with their names, units and meaning.
 */
export interface SessionListCost {
  apiEquivalentMicroUsd: number;
  realMicroUsd: number;
  realApproximate: boolean;
}

/** One row of a cost breakdown (by model, role or account). */
export interface SessionUsageCostRow {
  /** The model, role or account the row groups by. */
  key: string;
  /** The group's API-equivalent cost, millionths of a dollar. */
  apiEquivalentMicroUsd: number;
  /** The group's real cost, millionths of a dollar. */
  realMicroUsd: number;
  /** The group's requests. */
  requests: number;
}

/** The cost of the earlier sessions a resumed conversation continues, with this session's. */
export interface SessionUsageLineage {
  apiEquivalentMicroUsd: number;
  realMicroUsd: number;
  /** How many earlier sessions it covers. */
  sessions: number;
  /** Some earlier session's cost could not be read: the total is at least this. */
  partial: boolean;
}

/** The API-equivalent cost by token kind, millionths of a dollar. */
export interface SessionUsageCostByKind {
  uncachedInput: number;
  cacheRead: number;
  cacheWrite5m: number;
  cacheWrite1h: number;
  cacheWriteDefault: number;
  output: number;
  webSearch: number;
}

/** How many requests have each real-cost basis. */
export interface SessionUsageCostByBasis {
  apiKey: number;
  planWithoutEstimate: number;
  unknown: number;
  /**
   * Subscription requests whose real cost is their account's plan-cost
   * estimate (the real figure's `≈`); absent from a server that predates it.
   */
  planEstimate?: number;
}

/** The session's cost in both figures, and the cost popup's breakdowns. */
export interface SessionUsageCost {
  apiEquivalentMicroUsd: number;
  realMicroUsd: number;
  /** The `~` mark: the real figure is the API-equivalent one for some requests. */
  realApproximate: boolean;
  requestsWithoutReal: number;
  providerReportedMicroUsd: number;
  lineage?: SessionUsageLineage;
  byModel: SessionUsageCostRow[];
  byRole: SessionUsageCostRow[];
  byAccount: SessionUsageCostRow[];
  byKind: SessionUsageCostByKind;
  byBasis: SessionUsageCostByBasis;
}

/** The rate over the session's life, one bucket per minute, oldest first. */
export interface SessionUsageRateHistory {
  apiEquivalentMicroUsdPerHour: number[];
  realMicroUsdPerHour: number[];
}

/** The spending rate at `asOfMs`. */
export interface SessionUsageRate {
  /** The trailing window the rate is the cost of, minutes. */
  windowMinutes: number;
  apiEquivalentMicroUsdPerHour: number;
  realMicroUsdPerHour: number;
  history: SessionUsageRateHistory;
}

/** A model's context window and where it came from. */
export interface SessionUsageContextWindow {
  tokens: number;
  /** `record`, `catalog`, `one-million-variant` or `default`. */
  source: string;
}

/** One compaction with the occupancy before and after it. */
export interface SessionUsageCompaction {
  requestId: string;
  completedAtMs: number;
  /** Omitted when no main request completed before it. */
  beforePercent?: number;
  /** Omitted until a main request has completed after it. */
  afterPercent?: number;
}

/** The context occupancy of the last measurable main request. */
export interface SessionUsageContext {
  requestId: string;
  model: string;
  /** Whole percent of the window, at most 100: the `N` of `N% ctx`. */
  percent: number;
  tokens: number;
  window: SessionUsageContextWindow;
  estimated: boolean;
  uncachedInputTokens: number;
  cacheReadTokens: number;
  cacheWrite5mTokens: number;
  cacheWrite1hTokens: number;
  cacheWriteDefaultTokens: number;
  outputTokens: number;
  /** The cache-read share of `tokens`, whole percent (the TUI's `Cached` row). */
  cacheReadPercent: number;
  /** The cache-write share over all three lifetimes, whole percent (the TUI's `Written` row). */
  cacheWritePercent: number;
  /** The uncached input share of `tokens`, whole percent (the TUI's `Uncached` row). */
  uncachedInputPercent: number;
  /** The output share of `tokens`, whole percent (the TUI's `Output` row). */
  outputPercent: number;
  compactions: SessionUsageCompaction[];
}

/**
 * A session's cost, spending rate and context occupancy
 * (`GET /api/v1/sessions/{id}/usage-summary`, and each `summary` frame of its
 * `/stream`).
 */
export interface SessionUsageSummary {
  sessionId: string;
  /** When the summary was computed, Unix milliseconds. */
  asOfMs: number;
  /** `false` means a client shows no cost or context chip. */
  usageSource: boolean;
  requests: number;
  partial: boolean;
  estimated: boolean;
  unpricedRequests: number;
  priceTableVersion: string;
  cost: SessionUsageCost;
  rate: SessionUsageRate;
  /** Absent before the first measurable main request. */
  context?: SessionUsageContext;
}

// =============================================================================
// Session watch streams (specs/REST-Service/API.md § Session watch streams,
// approved 2026-11-17; specs/WebUI-PRD.md WDASH-AREQ1, WPAR-AREQ1)
// `GET /api/v1/sessions/{id}/watch?level=card|detail` (SSE). The frames are
// `snapshot` (first, whole) and `change`; every frame carries `sessionId` and
// `level`. No `id` and no `end`: a reconnect starts with a new snapshot.
// =============================================================================

/** The two levels a watch stream asks for. */
export type SessionWatchLevel = 'card' | 'detail';

/** The SSE event name of the first frame of a watch stream. */
export const SESSION_WATCH_SNAPSHOT_EVENT = 'snapshot';

/** The SSE event name of a later frame of a watch stream. */
export const SESSION_WATCH_CHANGE_EVENT = 'change';

/**
 * The card object of a `card` frame: the status, the awaits-input state and the
 * cost the card displays, the figures of the session's list item. `cost` is
 * absent when the caller may not read the usage records or there is no usage
 * source, and then the card shows no chip.
 */
export interface SessionWatchCard {
  status: string;
  awaitsInput: boolean;
  cost?: SessionListCost;
}

/**
 * A `card` frame's `data`. A `change` is the complete card object (it replaces
 * the state whole).
 */
export interface SessionWatchCardFrame extends SessionWatchCard {
  sessionId: string;
  level: 'card';
}

/**
 * A `detail` frame's `data`: the card object and the session's summary. The
 * snapshot carries `summary` whole. A `change` carries `summary` holding only
 * the summary's top-level fields that changed (`asOfMs` always), each
 * replacing that field whole, and the card fields when they changed.
 */
export interface SessionWatchDetailFrame extends Partial<SessionWatchCard> {
  sessionId: string;
  level: 'detail';
  summary?: Partial<SessionUsageSummary>;
}

/** What a watch stream reports to its consumer. */
export interface SessionWatchHandlers {
  /** The `snapshot` frame: the complete state at the requested level. */
  onSnapshot: (frame: SessionWatchCardFrame | SessionWatchDetailFrame) => void;
  /** A `change` frame: the card object, or the changed summary fields. */
  onChange: (frame: SessionWatchCardFrame | SessionWatchDetailFrame) => void;
  /** The connection broke; the browser reconnects by itself unless the stream is closed. */
  onError?: (closed: boolean) => void;
}

// =============================================================================
// Session lifecycle feed (specs/REST-Service/API.md § Session Lifecycle Feed,
// Federated-Remote-Daemon M2; mirrors crates/ah-rest-api-contract/src/
// session_lifecycle.rs). `GET /api/v1/session-lifecycle/events[?after=<cursor>]`
// (SSE): `lifecycle` frames with the cursor as their `id`, `resync` when the
// cursor cannot be replayed (rebuild from `GET /api/v1/sessions`, keep reading),
// `caught_up` after the replay. A server with no journal answers 501.
// =============================================================================

/** The SSE event name of a lifecycle change. */
export const SESSION_LIFECYCLE_EVENT = 'lifecycle';
/** The SSE event name of a resync request. */
export const SESSION_LIFECYCLE_RESYNC_EVENT = 'resync';
/** The SSE event name of the end of a replay. */
export const SESSION_LIFECYCLE_CAUGHT_UP_EVENT = 'caught_up';

/** What happened to a session. `session_completed` covers every terminal status. */
export type SessionLifecycleKind =
  | 'session_created'
  | 'session_status_changed'
  | 'session_completed'
  | 'session_removed';

/**
 * A `lifecycle` frame's `data`: the session's coarse state after the change.
 * A `session_status_changed` whose `previousStatus` equals `status` is an
 * executor change, not a status change.
 */
export interface SessionLifecycleEvent {
  kind: SessionLifecycleKind;
  sessionId: string;
  /** The status after the change (for a removal, the last one known). */
  status: SessionStatus;
  /** Absent for a new session. */
  previousStatus?: SessionStatus;
  /** The agent software (`claude`, `codex`, ...). */
  agent?: string;
  /** The repository URL, without credentials. */
  repo?: string;
  createdAt?: string;
  updatedAt?: string;
  endedAt?: string;
  /** The enrolled executor the session runs on; absent when server-resident, unplaced or removed. */
  executor?: string;
  /** The front-end the session was started from; a server that predates it omits it (`unknown`). */
  originFrontEnd?: OriginFrontEnd;
  /** The machine the session runs on (FES-M2), when known. */
  host?: string;
  /** The prompt's first line, at most 160 characters (FES-M2); absent when withheld or empty. */
  title?: string;
  description?: string;
  handle?: SessionHandle;
  branch?: string;
  /** The fields the session's machine withholds. */
  withheld?: string[];
  /** When the server recorded the change. */
  at: string;
}

/** Why the server asks the follower to rebuild its view from the session list. */
export type SessionLifecycleResyncReason =
  | 'no_cursor'
  | 'invalid_cursor'
  | 'unknown_epoch'
  | 'cursor_expired'
  | 'lagged';

/** `resync`: list the sessions, then continue with the changes after `cursor`. */
export interface SessionLifecycleResync {
  cursor: string;
  reason: SessionLifecycleResyncReason;
}

/** `caught_up`: the replay after the follower's cursor is complete. */
export interface SessionLifecycleCaughtUp {
  cursor: string;
  replayed: number;
}

/**
 * Why a lifecycle subscription ended. The subscription is closed when it is
 * reported; the caller reopens it with `after: subscription.cursor()`.
 * - `unavailable`: the server keeps no journal (501); polling is the fallback.
 * - `refused`: another non-2xx answer (401, 403, 404, 5xx).
 * - `network`: the connection could not be made and no status could be read.
 * - `closed`: an open stream dropped.
 */
export type SessionLifecycleFailure =
  | { kind: 'unavailable'; status: 501 }
  | { kind: 'refused'; status: number }
  | { kind: 'network' }
  | { kind: 'closed' };

/** What a lifecycle subscription reports. */
export interface SessionLifecycleHandlers {
  /** The stream is open. */
  onOpen?: () => void;
  /** A change, with its cursor (the frame's `id`). */
  onLifecycle: (event: SessionLifecycleEvent, cursor: string) => void;
  /** The cursor could not be replayed: rebuild from `GET /api/v1/sessions`. */
  onResync: (frame: SessionLifecycleResync) => void;
  /** The replay is over; later frames are live. */
  onCaughtUp?: (frame: SessionLifecycleCaughtUp) => void;
  /** The subscription ended (it is closed); reported once. */
  onError: (failure: SessionLifecycleFailure) => void;
}

/** An open lifecycle subscription. */
export interface SessionLifecycleSubscription {
  /** Stop reading; nothing is reported after it. */
  close(): void;
  /** The cursor to resume from: the last frame's id, or the last `resync`/`caught_up` cursor. */
  cursor(): string | undefined;
}

// =============================================================================
// Context breakdown (specs/REST-Service/API.md § Context Breakdown;
// specs/LLM-Request-Capture.md LRC-AREQ4; specs/WebUI-PRD.md WPAR-AREQ2)
// Mirrors crates/ah-rest-api-contract/src/context_breakdown.rs and the
// `ContextBreakdown*` schemas of public-repo/api/openapi.json (camelCase wire
// form; `tests/context-breakdown.test.ts` fails when a field is added to or
// removed from one side only). The component that holds the request's plaintext
// computes every count; a client renders what the answer carries and never
// counts, scales or prices anything itself.
// =============================================================================

/** The effective context window of the answer. */
export interface ContextBreakdownWindow {
  tokens: number;
  /** `record`, `catalog` or `default`. */
  source: string;
}

/** A token count. */
export interface ContextBreakdownTokens {
  tokens: number;
}

/** The tokenizer that produced the counts. */
export type ContextBreakdownCountingMethod = 'tiktoken' | 'claude-legacy-bpe' | 'estimated';

/** Why counts are estimates. */
export type ContextBreakdownCountingReason =
  | 'ok'
  | 'proportional'
  | 'no_tokenizer'
  | 'unsupported_model'
  | 'budget';

/** How the counts were made. */
export interface ContextBreakdownCounting {
  method: ContextBreakdownCountingMethod;
  /** Whether the counts are estimates (true for every method but `tiktoken`). */
  estimated: boolean;
  reason: ContextBreakdownCountingReason;
  scale: number;
}

/** The four kinds of part of a prompt, in the order the answer lists them. */
export type ContextBreakdownPartKind = 'system' | 'tools' | 'memory' | 'messages';

/** One part of the prompt. */
export interface ContextBreakdownPart {
  kind: ContextBreakdownPartKind;
  tokens: number;
  estimated: boolean;
}

/** The tools part divided by source (`built-in`, or `mcp__<server>`). */
export interface ContextBreakdownToolSet {
  label: string;
  tokens: number;
  tools: number;
}

/** A one-based, inclusive range of lines. */
export interface ContextBreakdownLineRange {
  start: number;
  end: number;
}

/** A file still in the context. */
export interface ContextBreakdownFile {
  path: string;
  tokens: number;
  /** Sorted, merged ranges; `null` or absent when the lines are unknown. */
  ranges?: ContextBreakdownLineRange[] | null;
  /** Whether more ranges existed than are listed. */
  rangesTruncated?: boolean;
  /** `read`, `edit`, `write`, `search`, `list`, `patch`, `mention`, `memory`. */
  access: string[];
  calls: number;
  estimated: boolean;
}

/** The files the 200-entry or size bound left out. */
export interface ContextBreakdownFilesOmitted {
  count: number;
  tokens: number;
}

/** The tool results no extractor attributes to a file. */
export interface ContextBreakdownOtherToolResults {
  tokens: number;
  count: number;
}

/** One of the largest tool results or attachments, named by what it is and where, never by content. */
export type ContextBreakdownLargestItem =
  | { kind: 'toolResult'; tool: string; turn: number; tokens: number; estimated: boolean }
  | { kind: 'attachment'; mediaType: string; turn: number; tokens: number; estimated: boolean };

/** The cache lifetime in use. */
export type ContextBreakdownCacheLifetime = '5m' | '1h' | 'default' | 'unknown';

/** The request's cache shares and the state of its cache entry at the moment of the answer. */
export interface ContextBreakdownCache {
  readTokens: number;
  write5mTokens: number;
  write1hTokens: number;
  writeDefaultTokens: number;
  uncachedTokens: number;
  lifetime: ContextBreakdownCacheLifetime;
  /** The time left at `answeredAtMs`, a duration; absent when the lifetime is unknown. */
  expiresInMs?: number;
  expired: boolean;
}

/** What the cost was priced against. */
export interface ContextBreakdownPriceBasis {
  tableVersion: string;
  model: string;
}

/** The context breakdown of one request (`GET /api/v1/sessions/{id}/context-breakdown`). */
export interface ContextBreakdown {
  sessionId: string;
  requestId: string;
  model: string;
  /** When this answer was made, Unix ms, the holder's clock. */
  answeredAtMs: number;
  /** When the parts were counted. */
  computedAtMs: number;
  window: ContextBreakdownWindow;
  prompt: ContextBreakdownTokens;
  output: ContextBreakdownTokens;
  counting: ContextBreakdownCounting;
  parts: ContextBreakdownPart[];
  toolSets: ContextBreakdownToolSet[];
  /** At most 200, by descending tokens. */
  files: ContextBreakdownFile[];
  filesOmitted: ContextBreakdownFilesOmitted;
  otherToolResults: ContextBreakdownOtherToolResults;
  /** At most 10. */
  largestItems: ContextBreakdownLargestItem[];
  cache: ContextBreakdownCache;
  /** Millionths of a dollar; absent, never 0, for an unpriced model. */
  costIfColdMicroUsd?: number;
  priceBasis?: ContextBreakdownPriceBasis;
}

/** The `code` of a context-breakdown error. */
export type ContextBreakdownErrorCode =
  | 'invalid_request_id'
  | 'unauthorized'
  | 'session_not_found'
  | 'request_superseded'
  | 'body_unavailable'
  | 'unparseable_body'
  | 'too_many_requests'
  | 'holder_error'
  | 'holder_unreachable'
  | 'holder_timeout';

/** Why a holder no longer has the body (`reason` of a `410`). */
export type ContextBodyUnavailableReason =
  | 'session_ended'
  | 'evicted'
  | 'too_large'
  | 'not_captured';

/** The fields of a context-breakdown Problem+JSON body beyond the standard ones. */
export interface ContextBreakdownProblem {
  code: ContextBreakdownErrorCode;
  /** Why the body is unavailable (`410`). */
  reason?: ContextBodyUnavailableReason | null;
  /** The request the holder keeps (`409`). */
  latestRequestId?: string | null;
}

/** The query of `GET /api/v1/sessions/{id}/context-breakdown`. */
export interface ContextBreakdownQuery {
  /** The request the caller wants: the latest `main` usage record's id. */
  requestId?: string;
  /** Recompute instead of answering from the holder's cache (at most once a minute per session). */
  refresh?: boolean;
}

/** A refusal of the context-breakdown endpoint, read from an `ApiClientError`. */
export interface ContextBreakdownRefusal {
  /** The HTTP status; `0` when the request never got an answer. */
  status: number;
  code?: ContextBreakdownErrorCode;
  reason?: ContextBodyUnavailableReason;
  latestRequestId?: string;
  /** Seconds until a `429` may be asked again, when the server said. */
  retryAfterSeconds?: number;
}

// =============================================================================
// New Conversation Capacity Dashboard & Task Resource Metrics (HOME-50..53)
// Mirrors `crates/ah-rest-api-contract/src/home_capacity.rs`.
// =============================================================================

export const TASK_EXECUTION_TARGET_LABEL = 'agentHarbor.executionTarget';

export type InferenceBillingMode = 'rolling_window' | 'unlimited' | 'mixed';

export interface AccountTypeCapacity {
  providerType: string;
  displayName: string;
  usableAccounts: number;
  totalAccounts: number;
  rolling5hAccounts: number;
  unlimitedAccounts: number;
  limitedAccounts: number;
  avgHeadroomPercent?: number;
  advisableMaxConcurrent: number;
  soonestResetAtMs?: number;
  billingMode: InferenceBillingMode;
}

export type ExecutionTargetKind = 'local_fleet' | 'upstream_cloud' | 'agent_harbor_cloud';

export interface ExecutionTarget {
  id: string;
  kind: ExecutionTargetKind;
  label: string;
  provider?: string;
  vcpus: number;
  ramGib: number;
  diskGib: number;
  storageKind: string;
}

export type CloudFitVerdict = 'fits' | 'fits_tight' | 'does_not_fit' | 'unknown';

export interface CloudFitAssessment {
  target: ExecutionTarget;
  verdict: CloudFitVerdict;
  selectable: boolean;
  reason?: string;
  bottleneckDimension?: string;
  estimatedMoreSessions?: number;
  onlineNodes?: number;
  totalNodes?: number;
  cpuUtilPercent?: number;
  ramUsedGib?: number;
  ramTotalGib?: number;
}

export interface WorkspaceFootprint {
  workspaceName: string;
  diskNeededGib: number;
  peakRamGib: number;
  baseWorkspaceBytes: number;
  source: string;
}

export interface HomeCapacitySnapshot {
  asOfMs: number;
  workspaceFootprint: WorkspaceFootprint;
  inferenceByType: AccountTypeCapacity[];
  totalAdvisableConcurrent: number;
  localFleetMoreSessions: number;
  executionTargets: CloudFitAssessment[];
  recommendedTargetId: string;
}

export type BurstinessKind = 'steady' | 'moderate' | 'spiky';

export interface ResourceWeightShape {
  unit: string;
  mean: number;
  p50: number;
  p95: number;
  peak: number;
  capacityReference: number;
  burstiness: BurstinessKind;
  sampleCount: number;
}

export interface TaskResourceMetrics {
  sessionId: string;
  cowDeltaBytes: number;
  baseWorkspaceBytes: number;
  totalCpuMs: number;
  peakMemoryBytes: number;
  cpuWeightShape: ResourceWeightShape;
  memoryWeightShape: ResourceWeightShape;
  liveActivity?: string;
  measuredAtMs: number;
}
