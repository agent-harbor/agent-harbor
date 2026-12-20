/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fake task details page services over fixtures (specs/WebUI-Testing-
 * Architecture.md, WTA-AREQ5 and WTA-AREQ8). Storybook page stories and tests
 * render the production `TaskDetailsPageView` through
 * `createTaskDetailsPageVM(createMockTaskDetailsServices(fixture))`: "StoryBook
 * is supposed to mock only services used by the ViewModels" (operator,
 * 2026-11-05), and this module is that mock, the only one.
 *
 * Three rules keep it honest:
 *  - every read the fixture answers returns the same shape the server does;
 *  - a call the fixture does not answer REJECTS with a message naming the call,
 *    so a page that starts reading something new fails loudly instead of
 *    showing an empty panel;
 *  - nothing touches the network, the browser storage or the router.
 *
 * The session event stream replays the fixture's events once, asynchronously,
 * to each subscriber, as the SSE manager would deliver them.
 */

import {
  createStandInComposerAutocomplete,
  type StandInComposerAutocompleteOptions,
} from './composer-autocomplete';
import { createStandInSessionSearch } from './session-search';
import {
  keyframesFromFrames,
  type FetchKeyframes,
  type RecordedKeyframes,
} from '@agent-harbor/webui-shared/lib/terminal-keyframes';
import type { AgentSoftware, SessionModelsService } from '../pages/task-details/session-models';
import type { WorkspaceSwitcherServices } from '../viewmodel/workspace-switcher-services';
import { createFakeWorkspaceSwitcher } from './workspaces';
import { createStandInAccountServices, type StandInAccountFixture } from './task-details-account';
import {
  createBranchSessionFixture,
  createMockChangesApi,
  type MockChangesFixture,
} from './changes';
import type {
  AgentHarborFsBranchDiffResponse,
  AgentHarborFsBranchInfo,
  ContextBreakdown,
  LlmTrafficExchangeDetail,
  LlmTrafficList,
  FeedbackResponseItem,
  MilestoneProgressResponse,
  Session,
  SessionEvent,
  SessionFileDocument,
  SessionFileMetadata,
  SessionFsSnapshot,
  SessionTimelineResponse,
  SessionUsageSummary,
  ShareGrant,
  TaskSessionsResponse,
} from '@agent-harbor/rest-client';
import { ApiClientError } from '@agent-harbor/rest-client';
import { planSessionSummary } from '@agent-harbor/webui-shared/viewmodel/__fixtures__/usage-summary';
import type { StatusChipsServices } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';

import { createStandInWorkspaceSidebarServices } from './sidebar';
import type { VoiceRecorder } from '../pages/task-details/composer-attachments';
import { createSessionLinkDirectoryStore } from '../state/session-link-directory-store';
import type { CenterView } from '../viewmodel/center-view-vm';
import type {
  RecordingEventSource,
  TerminalSocket,
} from '../components/task-details/TerminalPanel';
import type { SubprocessTerminalActions } from '../components/task-details/SubprocessTerminalEmbed';
import {
  DEFAULT_RECORDING,
  recordedAgent,
  recordedEventsWithFileEdits,
  recordedFileDiffs,
  recordedTerminalLines,
  type RecordedFixture,
  type RecordedPtyFrame,
} from '../stories/fixtures/recorded';
import type { LlmTrafficServices } from '../components/llm-traffic/llm-traffic-services';
import type { PlatformCapabilities } from '../contexts/PlatformContext';
import type {
  SessionEvents,
  TaskDetailsApi,
  TaskDetailsServices,
} from '../pages/task-details/services';
import {
  mockBranchMaintenanceStatus,
  mockFileDiffs,
  mockSession,
  mockStartingPointImageGcStatus,
} from '../stories/fixtures/task-details';

/** Everything a story varies: the task, its sessions, its events and its neighbours. */
export interface TaskDetailsFixture {
  /** The route's id (a task or a session). */
  taskId: string;
  /** The composer's completion (WAC-AREQ6); default: the stand-in workspace. */
  autocomplete?: StandInComposerAutocompleteOptions;
  /** The session the page focuses. */
  session: Session;
  /** The task's session graph. */
  sessions: TaskSessionsResponse;
  /** Events replayed to every subscriber, in order. */
  events: SessionEvent[];
  /** The unified diff of each modified file, by path. */
  fileDiffs: Record<string, string>;
  /** Which centre view opens. */
  centerView: CenterView;
  /** Capabilities of the deployment. */
  capabilities: PlatformCapabilities;
  /**
   * The `summary` frames of the session's usage-summary stream, delivered once in order
   * on connect; none (the default) is a session with no usage source, which shows no chip.
   */
  usageSummaries?: SessionUsageSummary[];
  /** The answer of the context popup's ask; none (the default) refuses it as `not available`. */
  contextBreakdown?: ContextBreakdown;
  /** The stored `show_real_cost` preference; unset reads as on. */
  showRealCost?: boolean;
  /** The recorded timeline (the activity strip under the top bar); none draws no strip. */
  timeline?: SessionTimelineResponse;
  /** The task's milestone plan (the breadcrumb's "2/5" progress); none hides it. */
  milestones?: MilestoneProgressResponse;
  /**
   * The AgentHarborFS branches listed for the focused session (the status
   * bar's Fork selector; a fork's own branch names it in its title); none by
   * default.
   */
  branches?: AgentHarborFsBranchInfo[];
  /** The terminal's text as the recording replays it (the Terminal view's .txt download). */
  terminalLines?: string[];
  /**
   * Each file's full text at the session's head (the Files view's Load Full
   * File); a file without one is rebuilt from its diff's context and added lines.
   */
  fileContents?: Record<string, string>;
  /** Files that are binary at the head: their type and bytes (the binary preview). */
  binaryFiles?: Record<string, { contentType: string; bytes: Uint8Array }>;
  /** The right sidebar's data (the changes sidebar); none: the OAuth2 branch's. */
  changes?: MockChangesFixture;
  /**
   * The task's feedback requests (`GET /api/v1/tasks/{id}/feedback`); the
   * pending ones show as rows above the instructions card, and answering one
   * (`respondToFeedback`) marks it answered. Absent: none.
   */
  feedback?: FeedbackResponseItem[];
  /**
   * The session's recorded changes (`GET /api/v1/sessions/{id}/fs-snapshots`):
   * its snapshots, and whether it runs with snapshots disabled. The footprint
   * is their count and bytes. Absent: none yet, snapshots on (the instructions
   * card's "0 snapshots recorded", as the TUI shows it).
   */
  recordedChanges?: { snapshots: SessionFsSnapshot[]; snapshotsDisabled?: boolean };
  /** The clipboard refuses every copy (the pie popup's "Copy failed"). */
  clipboardRefuses?: boolean;
  /** Answering a feedback request fails with this message (the form says so). */
  feedbackRespondFails?: string;
  /** How many answers fail before one is recorded (the row's Retry). Absent: every one. */
  feedbackRespondFailsTimes?: number;
  /**
   * The agent keeps working: a new thinking event every `streamMs` (the
   * centre's follow-the-bottom, the operator 2026-11-19). Absent: no stream.
   */
  streamMs?: number;
  /**
   * The model service: a switch that fails, the spend of several models, or a
   * server that does not list the models (the model is plain text).
   */
  models?: { switchFails?: string; multiModelSpend?: boolean; unavailable?: boolean };
  /**
   * The terminal recording (`GET …/pty`'s frames) the TUI view receives for
   * an ended session, all at once as the server's backlog. Absent: the browser's own
   * `EventSource` (which a story has no server for).
   */
  ptyFrames?: RecordedPtyFrame[];
  /** The terminal's keyframes over `ptyFrames`, built when it was recorded (the TUI's seek). */
  keyframes?: RecordedKeyframes;
  /**
   * The session's LLM traffic (the LLM view): `GET …/llm-traffic` and
   * each exchange's detail by id. Absent: no traffic recorded.
   */
  llmTraffic?: StandInLlmTraffic;
  /** The breadcrumb's workspace switcher; absent: `createFakeWorkspaceSwitcher()`. */
  workspaceSwitcher?: WorkspaceSwitcherServices;
  /** The runway chip's and the account popup's answers; absent: the page has no account service. */
  account?: StandInAccountFixture;
  /** Interactive subprocess terminal actions (Anti-Halting UI). */
  subprocesses?: SubprocessTerminalActions;
}

/** The head snapshot every file read of the fixture names. */
export const FIXTURE_HEAD_SNAPSHOT = {
  kind: 'snapshot',
  id: 'snap-head',
  contentId: 'content-head',
} as const;

const FIXTURE_BASE_SNAPSHOT = {
  kind: 'snapshot',
  id: 'snap-base',
  contentId: 'content-base',
} as const;

/** A file's text at the head, rebuilt from a unified diff: its context and added lines. */
export function textFromDiff(diff: string): string {
  return diff
    .split('\n')
    .filter(line => !line.startsWith('@@') && !line.startsWith('-') && !line.startsWith('+++'))
    .filter(line => !line.startsWith('diff --git') && !line.startsWith('index '))
    .map(line => (line.startsWith('+') || line.startsWith(' ') ? line.slice(1) : line))
    .join('\n');
}

/** A 1x1 PNG, the fixture's binary file. */
export const FIXTURE_PNG = Uint8Array.from(
  atob(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==',
  ),
  c => c.charCodeAt(0),
);

/** The text type of a path, by its extension. */
function textContentType(path: string): string {
  if (/\.(ts|tsx)$/.test(path)) return 'text/typescript';
  if (/\.(js|mjs)$/.test(path)) return 'text/javascript';
  if (/\.md$/.test(path)) return 'text/markdown';
  return 'text/plain';
}

/** What the fixture says about one file at the head, as `GET /sessions/{id}/files/{path}`. */
function fileMetadata(fixture: TaskDetailsFixture, path: string): SessionFileMetadata {
  const binary = fixture.binaryFiles?.[path];
  const text = fixture.fileContents?.[path] ?? textFromDiff(fixture.fileDiffs[path] ?? '');
  const diff = fixture.fileDiffs[path] ?? '';
  const lines = diff.split('\n');
  return {
    path,
    status: /^@@ -0,0 /.test(diff) || binary ? 'added' : 'modified',
    linesAdded: lines.filter(line => line.startsWith('+') && !line.startsWith('+++')).length,
    linesRemoved: lines.filter(line => line.startsWith('-') && !line.startsWith('---')).length,
    binary: binary !== undefined,
    sizeBytes: binary ? binary.bytes.byteLength : new TextEncoder().encode(text).byteLength,
    contentType: binary ? binary.contentType : textContentType(path),
    sessionId: fixture.session.id,
    baseSnapshot: { ...FIXTURE_BASE_SNAPSHOT },
    snapshot: { ...FIXTURE_HEAD_SNAPSHOT },
  };
}

/** One file's bytes at the head, honouring a `bytes=a-b` range, as `readSessionFile` returns them. */
function fileDocument(
  fixture: TaskDetailsFixture,
  path: string,
  range: string | undefined,
): SessionFileDocument {
  const metadata = fileMetadata(fixture, path);
  const bytes =
    fixture.binaryFiles?.[path]?.bytes ??
    new TextEncoder().encode(
      fixture.fileContents?.[path] ?? textFromDiff(fixture.fileDiffs[path] ?? ''),
    );
  const match = range ? /^bytes=(\d+)-(\d*)$/.exec(range) : null;
  const start = match ? Number(match[1]) : 0;
  const end =
    match && match[2] ? Math.min(Number(match[2]), bytes.byteLength - 1) : bytes.byteLength - 1;
  const slice = bytes.slice(start, end + 1);
  const partial = start > 0 || end < bytes.byteLength - 1;
  const contentType = metadata.contentType ?? 'application/octet-stream';
  return {
    blob: new Blob([slice], { type: contentType }),
    status: partial ? 206 : 200,
    contentType,
    contentLength: slice.byteLength,
    ...(partial ? { contentRange: `bytes ${start}-${end}/${bytes.byteLength}` } : {}),
    acceptRanges: 'bytes',
    sessionId: fixture.session.id,
    snapshotId: FIXTURE_HEAD_SNAPSHOT.id,
    path,
    headers: new Headers({ 'content-type': contentType }),
  };
}

const MIN_MS = 60_000;

/**
 * A recorded timeline over the last 95 minutes: a start, a commit, a question
 * the operator answered after a wait, a snapshot moment (a branch point), a
 * compaction, a sub-agent and a turn end. Relative to now so the running
 * session's strip reaches the present.
 */
export function recentTimeline(
  sessionId: string,
  nowMs: number = Date.now(),
): SessionTimelineResponse {
  const at = (minutesAgo: number) => nowMs - minutesAgo * MIN_MS;
  const moment = (
    id: string,
    minutesAgo: number,
    label: string,
    extra: Partial<SessionTimelineResponse['moments'][number]> = {},
  ): SessionTimelineResponse['moments'][number] => ({
    id,
    ts: at(minutesAgo),
    label,
    kind: 'event',
    type: 'event',
    ...extra,
  });
  return {
    sessionId,
    durationSec: 95 * 60,
    currentTime: 95 * 60,
    moments: [
      moment('m-start', 95, 'Session started', { fsSnapshotId: 'snap-start' }),
      moment('m-commit-1', 78, 'Orchestration commit', {
        description: 'Commit 3f9a2c1: OAuth2 client scaffolding',
      }),
      moment('m-question', 64, 'Orchestration agent_question', {
        description: 'Which token store should refresh tokens use?',
      }),
      moment('m-resumed', 52, 'Orchestration session_resumed'),
      moment('m-before-refresh', 41, 'Before the refresh-token rewrite', {
        fsSnapshotId: 'snap-41',
      }),
      moment('m-compaction', 30, 'Orchestration compaction'),
      moment('m-sub-agent', 22, 'Orchestration sub_agent_started', {
        description: 'security reviewer',
      }),
      moment('m-commit-2', 12, 'Orchestration commit', {
        description: 'Commit 9b07d4e: refresh tokens with rotation',
      }),
      moment('m-tests', 5, 'Tests pass', { fsSnapshotId: 'snap-5' }),
    ],
    fsSnapshots: [],
  };
}

/** The OAuth2 task's plan: two of five milestones done, the third under way. */
export const oauth2Milestones: MilestoneProgressResponse = {
  taskId: 'task-oauth2',
  pendingFeedback: [],
  files: [
    {
      path: 'specs/OAuth2.milestones.org',
      title: 'OAuth2 authentication',
      status: 'in_progress',
      currentMilestone: 'M2',
      milestones: [
        {
          id: 'M0',
          title: 'Environment setup',
          status: 'completed',
          deliverables: { done: 3, total: 3 },
          verifications: { passing: 2, failing: 0, pending: 0 },
        },
        {
          id: 'M1',
          title: 'OAuth2 client and token exchange',
          status: 'completed',
          deliverables: { done: 4, total: 4 },
          verifications: { passing: 5, failing: 0, pending: 0 },
        },
        {
          id: 'M2',
          title: 'Refresh tokens with rotation',
          status: 'in_progress',
          deliverables: { done: 2, total: 5 },
          verifications: { passing: 3, failing: 1, pending: 2 },
        },
        {
          id: 'M3',
          title: 'Session revocation',
          status: 'planned',
          deliverables: { done: 0, total: 3 },
          verifications: { passing: 0, failing: 0, pending: 3 },
        },
        {
          id: 'M4',
          title: 'Security review',
          status: 'planned',
          deliverables: { done: 0, total: 2 },
          verifications: { passing: 0, failing: 0, pending: 1 },
        },
      ],
      summary: {
        totalMilestones: 5,
        completedMilestones: 2,
        progressPercent: 40,
        currentMilestoneTitle: 'Refresh tokens with rotation',
      },
    },
  ],
};

export { LOCAL_CAPABILITIES } from './capabilities';
import { LOCAL_CAPABILITIES } from './capabilities';
import { HALTS_POPUP_FIXTURE, STAND_IN_LEAF_TABLE } from './halts-popup';

/** The default fixture's binary file: the flow diagram the agent added. */
export const BINARY_FIXTURE_PATH = 'docs/oauth2-flow.png';
const BINARY_FIXTURE_DIFF = `Binary files /dev/null and b/${BINARY_FIXTURE_PATH} differ`;

/**
 * The events with two prevented halts appended (the halts the proxy absorbed),
 * each followed by the host's publication of the running count — the shape a
 * real session's stream has (`specs/Prevented-Halts-Metric.md` PHM-AREQ1).
 * The chip reads the publications; the source events are there so the stand-in
 * timeline shows what was prevented.
 */
function withPreventedHalts(events: SessionEvent[], sessionId: string): SessionEvent[] {
  return [
    ...events,
    {
      type: 'proxy_rate_limit_absorbed',
      sessionId,
      upstreamRequestId: 'req-ratelimit-1',
      ts: '2026-01-26T10:24:10Z',
    } as unknown as SessionEvent,
    {
      type: 'prevented_halts',
      count: 1,
      leaves: [{ leaf: 'proxy.rate_limit', count: 1 }],
      timestamp: Date.parse('2026-01-26T10:24:10Z'),
    } as unknown as SessionEvent,
    {
      type: 'proxy_credential_rotated',
      sessionId,
      upstreamRequestId: 'req-rotate-1',
      accountRotatedTo: 'acct-2',
      triggerStatus: 429,
      ts: '2026-01-26T10:24:20Z',
    } as unknown as SessionEvent,
    {
      type: 'prevented_halts',
      count: 2,
      leaves: [
        { leaf: 'proxy.rate_limit', count: 1 },
        { leaf: 'proxy.rotation_limit', count: 1 },
      ],
      timestamp: Date.parse('2026-01-26T10:24:20Z'),
    } as unknown as SessionEvent,
  ];
}

/**
 * The recorded changes behind a timeline's snapshot moments: one snapshot per
 * moment that names one, `bytesEach` on disk.
 */
export function snapshotsOfTimeline(
  timeline: SessionTimelineResponse,
  bytesEach: number,
): SessionFsSnapshot[] {
  return timeline.moments.flatMap(moment => {
    const id = moment.fsSnapshotId ?? moment.snapshotId;
    if (!id) return [];
    return [
      {
        id,
        ts: moment.ts,
        label: moment.label,
        provider: 'agentharborfs',
        snapshot: {
          id,
          contentId: id,
          sizeBytes: bytesEach,
          createdAt: new Date(moment.ts).toISOString(),
        },
        nominalBytes: bytesEach,
        reclaimableBytes: bytesEach,
        reportability: 'exact',
        branchable: true,
        usedInBranches: [],
        momentId: moment.id,
      },
    ];
  });
}

/** The default fixture: the OAuth2 task of the Storybook design, running. */
export function defaultTaskDetailsFixture(
  overrides: Partial<TaskDetailsFixture> = {},
  recording: RecordedFixture = DEFAULT_RECORDING,
): TaskDetailsFixture {
  const sessionId = mockSession.id;
  const timeline = recentTimeline(sessionId);
  return {
    taskId: 'task-oauth2',
    // The checkout's path: the search (Ctrl+K) and Open in IDE need it.
    // Its recent events carry two prevented halts (a rate limit absorbed, a
    // credential rotated): the instructions card's "2 halts prevented"
    // (specs/Prevented-Halts-Metric.md).
    session: {
      ...mockSession,
      // The session's agent and model are the replayed run's (its meta.json).
      agent: recordedAgent(recording),
      workspace: { snapshotProvider: 'agentharborfs', mountPath: '/workspaces/core' },
      recent_events: withPreventedHalts(
        ((mockSession as { recent_events?: SessionEvent[] }).recent_events ?? []) as SessionEvent[],
        sessionId,
      ),
    } as Session,
    sessions: {
      task_id: 'task-oauth2',
      total: 1,
      sessions: [
        {
          id: sessionId,
          role: 'implementation',
          status: 'running',
          started_at: mockSession.createdAt,
          prompt: mockSession.prompt,
        },
      ],
    } as TaskSessionsResponse,
    // The centre's three views serve a recorded run (WTA-AREQ13): its wire
    // events (GUI), its terminal (TUI, replayed over the live socket while the
    // session runs) and its LLM traffic (LLM). No hand-written events.
    // The host's prevented-halts publications ride the same stream, as they do
    // in a real session: the header chip reads them (PHM-AREQ1), it does not
    // count the source events.
    events: withPreventedHalts(recordedEventsWithFileEdits(recording), sessionId),
    ptyFrames: recording.ptyFrames,
    keyframes: recording.keyframes,
    terminalLines: recordedTerminalLines(recording),
    llmTraffic: { list: recording.trafficList, exchanges: recording.trafficExchanges },
    // The OAuth2 branch's diffs (its review categories), and the recorded
    // run's own, so the Code category agrees with the feed.
    fileDiffs: {
      ...mockFileDiffs,
      [BINARY_FIXTURE_PATH]: BINARY_FIXTURE_DIFF,
      ...recordedFileDiffs(recording),
    },
    binaryFiles: { [BINARY_FIXTURE_PATH]: { contentType: 'image/png', bytes: FIXTURE_PNG } },
    centerView: 'activity',
    capabilities: LOCAL_CAPABILITIES,
    timeline,
    // The snapshots of its timeline's snapshot moments: the instructions
    // card's "3 changes recorded".
    recordedChanges: { snapshots: snapshotsOfTimeline(timeline, 48 * 1024 * 1024) },
    milestones: oauth2Milestones,
    feedback: oauth2FeedbackRequests(sessionId),
    // The spend and context indicators of the instructions card's bottom row.
    usageSummaries: [planSessionSummary()],
    ...overrides,
  };
}

/**
 * The default fixture whose stream ends with the halts popup fixture's
 * publication (`stand-ins/halts-popup.ts`): the parity session's level, which
 * the TUI popup's rows in that fixture were drawn from. The `HaltsPopup` story
 * and `webui_halts_chip_opens_popup` open the chip over it.
 */
export function haltsPopupTaskDetailsFixture(): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  const publication = HALTS_POPUP_FIXTURE.publication as unknown as SessionEvent;
  return {
    ...base,
    session: {
      ...base.session,
      recent_events: [
        ...((base.session as { recent_events?: SessionEvent[] }).recent_events ?? []),
        publication,
      ],
    } as Session,
    events: [...base.events, publication],
  };
}

import { createInteractiveSubprocessSocket } from './subprocess-terminal';
export { createInteractiveSubprocessSocket };

/**
 * A realistic running Task Details fixture whose session feed mixes normal
 * tool-use rows with Anti-Halting Monitor interventions:
 * 1. Progress-aware timeout extension on a silent release build
 * 2. L2 deadlock diagnosis + evidence bundle + process termination + recovery
 * 3. Live interactive prompt backgrounded to an attachable subprocess PTY
 */
export function antiHaltingTaskDetailsFixture(): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  const t0 = Date.UTC(2026, 11, 17, 10, 14, 0);
  const events: SessionEvent[] = [
    {
      type: 'user_input',
      content: 'Run the migration test suite, fix any pool contention, and deploy staging v2.4.1.',
      timestamp: t0,
    } as unknown as SessionEvent,
    {
      type: 'thought',
      thought:
        'Inspecting the database pool configuration and running the full workspace test suite.',
      timestamp: t0 + 2_000,
    } as unknown as SessionEvent,
    {
      type: 'tool_use',
      tool_name: 'Read',
      tool_args: { file_path: 'crates/storage/src/pool.rs' },
      tool_execution_id: 'call-read-1',
      timestamp: t0 + 3_000,
    } as unknown as SessionEvent,
    {
      type: 'tool_result',
      tool_name: 'Read',
      tool_output:
        '1\tpub struct PoolConfig {\n2\t    pub max_connections: u32,\n3\t    pub acquire_timeout_ms: u64,\n4\t}\n',
      tool_execution_id: 'call-read-1',
      status: 'completed',
      timestamp: t0 + 3_400,
    } as unknown as SessionEvent,
    {
      type: 'tool_use',
      tool_name: 'Bash',
      tool_args: { command: 'cargo build --release -p storage' },
      tool_execution_id: 'call-build-1',
      timestamp: t0 + 5_000,
    } as unknown as SessionEvent,
    {
      type: 'anti_halting',
      kind: 'timeout_extended',
      commandId: 'cmd-build-1',
      pid: 18402,
      command: 'cargo build --release -p storage',
      classification: 'legitimate_progress',
      confidenceBps: 0,
      diagnosticLevel: 'L1',
      summary:
        'Extended timeout (#1): rustc descendants actively consuming CPU and writing target artifacts',
      evidenceJson: JSON.stringify({
        extensionCount: 1,
        blockedState:
          'Tree progress score 0.86 (CPU +4.2s, file I/O +18.4 MB across 6 rustc workers)',
        levels: ['L0: completed (18ms)', 'L1: progressing — deadline extended by 120s (412ms)'],
      }),
      recoveryAction: 'timeout_extended',
      ptyAttachable: false,
      timestamp: t0 + 36_000,
    } as unknown as SessionEvent,
    {
      type: 'tool_result',
      tool_name: 'Bash',
      tool_output:
        '   Compiling storage v0.8.2\n    Finished `release` profile [optimized] target(s) in 41.2s',
      tool_execution_id: 'call-build-1',
      status: 'completed',
      exit_code: 0,
      timestamp: t0 + 46_200,
    } as unknown as SessionEvent,
    {
      type: 'tool_use',
      tool_name: 'Bash',
      tool_args: { command: 'cargo test -p storage --test pool_contention' },
      tool_execution_id: 'call-test-deadlock',
      timestamp: t0 + 48_000,
    } as unknown as SessionEvent,
    {
      type: 'anti_halting',
      kind: 'stall_concluded',
      commandId: 'cmd-deadlock-4',
      pid: 19284,
      command: 'cargo test -p storage --test pool_contention',
      classification: 'deadlock',
      confidenceBps: 9400,
      diagnosticLevel: 'L2',
      summary:
        'Concluded deadlock stall after 45s (L2): 2 worker threads parked in mutex contention with quiescent tree',
      evidenceJson: JSON.stringify({
        diagnosisId: 'diag-deadlock-19284',
        bundlePath: '/var/lib/agent-harbor/evidence/diag-deadlock-19284.json',
        stalledForSecs: 45,
        degraded: false,
        blockedState:
          '2 threads blocked in futex_wait_queue (pool_mutex <-> tx_registry_lock), 0 ms CPU delta over 400 ms window',
        levels: [
          'L0: DeadlockOrContention (0.62, 14ms)',
          'L1: DeadlockOrContention (0.78, 410ms)',
          'L2: DeadlockOrContention (0.94, 1280ms — stack samples matched cycle)',
        ],
        stdoutTail: [
          'running 4 tests',
          'test pool::acquire_single ... ok',
          'test pool::concurrent_upgrade ... ',
        ],
        processTree: [
          'PID 19284 (ppid 18100): Sleeping — cargo test -p storage --test pool_contention',
          'PID 19311 (ppid 19284): Sleeping — target/debug/deps/pool_contention-a91f4c',
          '  TID 19312: futex_wait_queue @ storage::pool::Pool::upgrade_lock',
          '  TID 19313: futex_wait_queue @ storage::tx::Registry::acquire_conn',
        ],
      }),
      recoveryAction: 'process_terminated',
      feedback:
        '[AH-ANTI-HALT] Deadlock detected between Pool::upgrade_lock and Registry::acquire_conn. Acquire pool_mutex before tx_registry_lock consistently.',
      ptyAttachable: false,
      timestamp: t0 + 93_000,
    } as unknown as SessionEvent,
    {
      type: 'tool_result',
      tool_name: 'Bash',
      tool_output: 'Exit code 119\n[AH-ANTI-HALT] Terminated deadlocked test process (PID 19284).',
      tool_execution_id: 'call-test-deadlock',
      status: 'failed',
      exit_code: 119,
      timestamp: t0 + 93_500,
    } as unknown as SessionEvent,
    {
      type: 'tool_use',
      tool_name: 'Edit',
      tool_args: { file_path: 'crates/storage/src/pool.rs' },
      tool_execution_id: 'call-edit-1',
      timestamp: t0 + 96_000,
    } as unknown as SessionEvent,
    {
      type: 'tool_result',
      tool_name: 'Edit',
      tool_output: 'Updated crates/storage/src/pool.rs (+4 -2)',
      tool_execution_id: 'call-edit-1',
      status: 'completed',
      timestamp: t0 + 96_600,
    } as unknown as SessionEvent,
    {
      type: 'anti_halting',
      kind: 'resume_confirmed',
      commandId: 'cmd-deadlock-4',
      command: 'cargo test -p storage --test pool_contention',
      classification: 'deadlock',
      summary:
        'Forward progress resumed after deadlock intervention (pool.rs updated and tests passing)',
      recoveryAction: 'resumed',
      ptyAttachable: false,
      timestamp: t0 + 101_000,
    } as unknown as SessionEvent,
    {
      type: 'anti_halting_resume_confirmed',
      interventionId: 'iv-deadlock-4',
      stallType: 'deadlock',
      timestamp: Math.floor((t0 + 101_000) / 1000),
    } as unknown as SessionEvent,
    {
      type: 'prevented_halts',
      count: 1,
      leaves: [{ key: 'stall.deadlock', count: 1 }],
      timestamp: t0 + 101_000,
    } as unknown as SessionEvent,
    {
      type: 'tool_use',
      tool_name: 'Bash',
      tool_args: { command: 'npm run deploy:staging -- --release v2.4.1' },
      tool_execution_id: 'call-deploy-7',
      timestamp: t0 + 105_000,
    } as unknown as SessionEvent,
    {
      type: 'anti_halting',
      kind: 'interactive_backgrounded',
      commandId: 'cmd-deploy-7',
      pid: 20419,
      command: 'npm run deploy:staging -- --release v2.4.1',
      classification: 'interactive',
      confidenceBps: 9600,
      diagnosticLevel: 'L2',
      summary:
        'Waiting on interactive confirmation prompt on /dev/pts/4 — moved to live interactive subprocess PTY',
      evidenceJson: JSON.stringify({
        diagnosisId: 'diag-interactive-20419',
        stalledForSecs: 20,
        blockedState: 'Blocked in read(fd=0, /dev/pts/4) matching confirmation prompt pattern',
        stdoutTail: [
          'Staging release v2.4.1 (target: staging-eu-west)',
          'Pending schema migrations: 20261217_pool_lock_order.sql',
          'Deploy v2.4.1 to staging-eu-west? [y/N]: ',
        ],
        processTree: [
          'PID 20419 (ppid 18100): Sleeping — npm run deploy:staging -- --release v2.4.1',
          'PID 20442 (ppid 20419): Sleeping — node scripts/deploy-staging.mjs --release v2.4.1',
        ],
      }),
      recoveryAction: 'backgrounded_interactive_pty',
      feedback:
        'Process detached into interactive PTY `cmd-deploy-7`. Operator can answer directly in the embedded terminal or hand control back to the agent.',
      ptyAttachable: true,
      timestamp: t0 + 125_000,
    } as unknown as SessionEvent,
  ];

  const initialPtyScreen =
    '\x1b[1;36m▸ Staging Release v2.4.1\x1b[0m  target=\x1b[33mstaging-eu-west\x1b[0m\r\n' +
    '  Migrations: 20261217_pool_lock_order.sql (safe online DDL)\r\n' +
    '  Health check: https://staging-eu-west.internal/healthz\r\n\r\n' +
    '\x1b[1;33m?\x1b[0m Deploy v2.4.1 to staging-eu-west? [y/N]: ';

  return {
    ...base,
    session: {
      ...base.session,
      status: 'running',
      prompt: 'Fix pool contention deadlock and deploy staging v2.4.1',
      recent_events: events,
    } as Session,
    events,
    subprocesses: {
      wsUrl: (sessionId, commandId) =>
        `ws://localhost/api/v1/sessions/${encodeURIComponent(sessionId)}/subprocesses/${encodeURIComponent(commandId)}/terminal?mode=auto`,
      createSocket: () =>
        createInteractiveSubprocessSocket(initialPtyScreen, line => {
          if (/^y(es)?$/i.test(line)) {
            return {
              output:
                '\x1b[32m✓\x1b[0m Applied migration 20261217_pool_lock_order.sql (142ms)\r\n' +
                '\x1b[32m✓\x1b[0m Rolled out v2.4.1 to staging-eu-west (3/3 pods healthy)\r\n' +
                '\x1b[2mProcess exited with status 0 — returning control to agent.\x1b[0m\r\n',
              exitCode: 0,
            };
          }
          return {
            output: '\x1b[31m✖\x1b[0m Deployment aborted by operator.\r\n',
            exitCode: 1,
          };
        }),
      interrupt: async () => undefined,
      handBack: async () => undefined,
      kill: async () => undefined,
    },
  };
}

/** The OAuth2 session's open feedback requests: a choice and a question. */
export function oauth2FeedbackRequests(sessionId: string): FeedbackResponseItem[] {
  return [
    {
      id: 'fb-token-store',
      taskId: 'task-oauth2',
      sessionId,
      type: 'options',
      question: 'Where should the refresh tokens be stored?',
      options: [
        { id: 'redis', label: 'Redis, with a TTL per token' },
        { id: 'postgres', label: 'Postgres, in the sessions table' },
      ],
      status: 'pending',
    },
    {
      id: 'fb-rotation-window',
      taskId: 'task-oauth2',
      sessionId,
      type: 'question',
      question: 'How long may a rotated refresh token still be accepted?',
      status: 'pending',
    },
  ] as FeedbackResponseItem[];
}

/** A promise that rejects with a message naming the call the fixture does not answer. */
function notProvided(name: string): () => Promise<never> {
  return () =>
    Promise.reject(
      new Error(`mock services: ${name} is not provided by this fixture; add it to the fixture`),
    );
}

/**
 * The fake REST client. Every method the page or its hooks call is answered
 * from the fixture; any other method rejects (see the module comment).
 */
function createMockApi(fixture: TaskDetailsFixture, bus: MockEventBus): TaskDetailsApi {
  const sessionId = fixture.session.id;
  // What the page's own actions change: the session's status, the sessions a
  // branch adds, the shares minted, the feedback answered, the reclaimed snapshots.
  // The fixture's records are read on every call (a test may change them);
  // what the page's own actions did is laid over them.
  let stopped = false;
  const added: TaskSessionsResponse['sessions'] = [];
  const currentSession = (): Session =>
    stopped ? ({ ...fixture.session, status: 'cancelled' } as Session) : fixture.session;
  const currentSessions = (): TaskSessionsResponse =>
    added.length === 0
      ? fixture.sessions
      : ({
          ...fixture.sessions,
          total: fixture.sessions.total + added.length,
          sessions: [...fixture.sessions.sessions, ...added],
        } as TaskSessionsResponse);
  let branchCount = 0;
  let shareCount = 0;
  const shares: ShareGrant[] = [];
  // The feedback requests answered here, and the answers that failed so far.
  const answered = new Map<string, unknown>();
  let feedbackFailures = 0;
  const feedback = (): FeedbackResponseItem[] =>
    (fixture.feedback ?? []).map(item =>
      answered.has(item.id)
        ? { ...item, status: 'answered', response: answered.get(item.id) }
        : item,
    );
  const now = () => new Date().toISOString();
  const momentSnapshot = (momentId: string | undefined) =>
    fixture.timeline?.moments.find(moment => moment.id === momentId)?.snapshotId ??
    `snap-${momentId ?? 'head'}`;
  const snapshotRef = (id: string) => ({
    kind: 'snapshot' as const,
    id,
    contentId: `content-${id}`,
  });
  const answers: Record<string, (...args: never[]) => unknown> = {
    getTaskSessions: async () => currentSessions(),
    getSession: async () => currentSession(),
    listSessions: async () => ({ items: [currentSession()], total: 1 }),
    listAgentHarborFsBranches: async () => ({ branches: fixture.branches ?? [] }),
    getSessionTimeline: async () =>
      fixture.timeline ?? {
        sessionId,
        moments: [],
        durationSec: 0,
        currentTime: 0,
        fsSnapshots: [],
      },
    // The Terminal view's .txt download replays the recording to now.
    getTerminalAt: async () => ({
      anchorByte: 0,
      cols: 80,
      rows: 24,
      grid: fixture.terminalLines ?? [],
    }),
    // The leaf names as the server serves them, generated from the Rust
    // table (stand-ins/halts-popup.ts): the halts popup names its rows with them.
    getPreventedHaltLeaves: async () => STAND_IN_LEAF_TABLE,
    listSessionFsSnapshots: async () => {
      const recorded = fixture.recordedChanges ?? { snapshots: [] };
      const bytes = (pick: (snapshot: SessionFsSnapshot) => number) =>
        recorded.snapshots.reduce((sum, snapshot) => sum + pick(snapshot), 0);
      return {
        snapshots: recorded.snapshots,
        total: recorded.snapshots.length,
        footprint: {
          snapshotCount: recorded.snapshots.length,
          totalNominalBytes: bytes(snapshot => snapshot.nominalBytes),
          totalReclaimableBytes: bytes(snapshot => snapshot.reclaimableBytes ?? 0),
          reclaimableReportable: true,
        },
        ...(recorded.snapshotsDisabled ? { snapshotsDisabled: true } : {}),
      };
    },
    getTaskMilestones: async () => fixture.milestones ?? { files: [] },
    listFeedback: async (_taskId: string, query?: { status?: string }) => {
      const items = feedback().filter(item => !query?.status || item.status === query.status);
      return { items, total: items.length };
    },
    listSessionFiles: async () => ({ items: [] }),
    diffSessionFile: async (_id: string, path: string) => ({
      diff: fixture.fileDiffs[path] ?? '',
    }),
    // Smart links' `resolve-path` (TLINK-AREQ2): a token names the fixture's
    // files whose path ends with it, so a path the fixture does not hold
    // resolves to nothing and stays plain text.
    resolveSessionPath: async (_id: string, request: { token: string }) => {
      const token = request.token.replace(/^\.\//, '');
      const paths = [
        ...new Set([...Object.keys(fixture.fileDiffs), ...Object.keys(fixture.fileContents ?? {})]),
      ].filter(path => path === token || path.endsWith(`/${token}`));
      return {
        candidates: paths.map(path => ({
          path,
          exists: true,
          is_dir: false,
          modified_in_session: path in fixture.fileDiffs,
        })),
        resolution: paths.length === 0 ? 'none' : paths.length === 1 ? 'unique' : 'ambiguous',
      };
    },
    // The Files view's Load Full File: the head's metadata, then its first bytes.
    getSessionFileMetadata: async (_id: string, path: string) => fileMetadata(fixture, path),
    readSessionFile: async (_id: string, path: string, options?: { range?: string }) =>
      fileDocument(fixture, path, options?.range),
    diffAgentHarborFsBranch: async () =>
      ({ diff: '', files: [], stat: '' }) as unknown as AgentHarborFsBranchDiffResponse,
    // The search (Ctrl+K): an index over the fixture's files, matched by their words.
    getSemanticSearchStatus: async () => ({
      exists: true,
      documentCount: Object.keys(fixture.fileDiffs).length,
      dbPath: '/workspaces/core/.ah/semantic.db',
    }),
    semanticSearch: async (request: { query: string; limit?: number }) => {
      const words = request.query.toLowerCase().split(/\s+/).filter(Boolean);
      const results = Object.keys(fixture.fileDiffs)
        .filter(path => !fixture.binaryFiles?.[path])
        .map(path => {
          const text = fixture.fileContents?.[path] ?? textFromDiff(fixture.fileDiffs[path] ?? '');
          const haystack = `${path}\n${text}`.toLowerCase();
          const hits = words.filter(word => haystack.includes(word)).length;
          const line =
            text.split('\n').find(l => words.some(word => l.toLowerCase().includes(word))) ?? '';
          return {
            document: {
              id: path,
              sourcePath: path,
              docType: path.includes('test') ? 'test' : 'code',
              title: path.split('/').pop() ?? path,
              lastModified: fixture.session.updatedAt,
              tags: [],
            },
            score: words.length > 0 ? hits / words.length : 0,
            snippet: line.trim(),
            matchType: 'keyword',
          };
        })
        .filter(result => result.score > 0)
        .sort((a, b) => b.score - a.score)
        .slice(0, request.limit ?? 10);
      return {
        results,
        query: request.query,
        documentCount: Object.keys(fixture.fileDiffs).length,
      };
    },
    getStartingPointBranchMaintenanceStatus: async () => mockBranchMaintenanceStatus,
    getStartingPointImageGcStatus: async () => mockStartingPointImageGcStatus,
    // The recorded sessions were not admitted under an execution contract:
    // no contraction panel (as the server's 404 for such a session).
    getSessionExecutionContract: async (id: string) => {
      throw new Error(`no execution contract recorded for session ${id}`);
    },
    getUserPreferences: async () => ({}),
    updateUserPreferences: async (preferences: unknown) => preferences,
    // The hooks the page composes.
    listSudoApprovals: async () => ({ items: [] }),
    listDomainApprovals: async () => ({ items: [] }),
    listSuggestions: async () => ({ items: [] }),
    listLoginRequests: async () => ({ items: [] }),
    listApprovalRequests: async () => ({ items: [], total: 0 }),
    // URLs are built, not fetched.
    getSessionTerminalWsUrl: (id: string) => `ws://mock.invalid/api/v1/sessions/${id}/terminal`,
    getSessionEventsUrl: (id: string) => `/api/v1/sessions/${id}/events`,
    // An instruction appears in the timeline, and the agent acknowledges it.
    promptSession: async (id: string, text: string) => {
      bus.emit({
        type: 'user_input',
        sessionId: id,
        content: text,
        input_type: 'text',
        user_name: 'You',
        ts: now(),
      } as SessionEvent);
      setTimeout(
        () =>
          bus.emit({
            type: 'thinking',
            sessionId: id,
            thought: `Picking up the new instruction: ${text.slice(0, 120)}`,
            ts: now(),
          } as SessionEvent),
        600,
      );
      return { sessionId: id, accepted: true };
    },
    // Stop: the session stops, then ends, as the server reports it.
    stopSession: async (id: string) => {
      bus.emit({ type: 'status', sessionId: id, status: 'stopping', ts: now() } as SessionEvent);
      setTimeout(() => {
        stopped = true;
        bus.emit({ type: 'status', sessionId: id, status: 'cancelled', ts: now() } as SessionEvent);
      }, 800);
      return { status: 'stopping' };
    },
    // A timeline moment: seeking mounts its snapshot read-only.
    seekSession: async (id: string, request: { momentId?: string }) => {
      const snapshotId = momentSnapshot(request.momentId);
      return {
        seekTime: 0,
        fsSnapshotId: snapshotId,
        snapshotId,
        mountPath: `/mnt/ah/${id}/${snapshotId}`,
        playerPaused: true,
        workspaceView: 'readonly',
        snapshot: snapshotRef(snapshotId),
      };
    },
    // Fork here: a new session from the moment, added to the task's sessions.
    branchSessionFromMoment: async (id: string, request: { momentId?: string; name?: string }) => {
      branchCount += 1;
      const snapshotId = momentSnapshot(request.momentId);
      const branchSessionId = `${id}-branch-${branchCount}`;
      added.push({
        id: branchSessionId,
        role: 'implementation',
        status: 'running',
        started_at: now(),
        prompt: request.name ?? `Branch ${branchCount}`,
      } as TaskSessionsResponse['sessions'][number]);
      return {
        id: branchSessionId,
        name: request.name,
        parentSessionId: id,
        parentSessionIds: [id],
        ...(request.momentId ? { momentId: request.momentId } : {}),
        snapshotId,
        branchId: `branch-${branchCount}`,
        baseSnapshot: snapshotRef(snapshotId),
        headSnapshot: snapshotRef(snapshotId),
        workspaceMount: `/mnt/ah/${branchSessionId}`,
        status: 'running',
      };
    },
    // The downloads: the conversation as the format asked, built from the fixture.
    exportConversationDocument: async (id: string, format: string) => {
      const lines = [...fixture.events]
        .filter(event => event.type === 'user_input' || event.type === 'thinking')
        .map(event =>
          event.type === 'user_input'
            ? `**${(event as { user_name?: string }).user_name ?? 'Operator'}:** ${(event as { content: string }).content}`
            : `_${(event as { thought: string }).thought}_`,
        );
      const markdown = `# ${currentSession().prompt ?? id}\n\n${lines.join('\n\n')}\n`;
      const html = `<!doctype html><title>${id}</title><pre>${markdown.replace(/</g, '&lt;')}</pre>`;
      const contentType =
        format === 'html' ? 'text/html' : format === 'pdf' ? 'application/pdf' : 'text/markdown';
      return {
        blob: new Blob([format === 'html' ? html : markdown], { type: contentType }),
        contentType,
        filename: `${id}.${format === 'markdown' ? 'md' : format}`,
        sessionId: id,
        format,
      };
    },
    // An agent question answered: the answer appears in the timeline.
    answerQuestion: async (id: string, _request: string, answer: unknown) => {
      bus.emit({
        type: 'user_input',
        sessionId: id,
        content: typeof answer === 'string' ? answer : JSON.stringify(answer),
        input_type: 'text',
        user_name: 'You',
        ts: now(),
      } as SessionEvent);
    },
    respondToFeedback: async (taskId: string, feedbackId: string, body: { response: unknown }) => {
      if (
        fixture.feedbackRespondFails &&
        (fixture.feedbackRespondFailsTimes === undefined ||
          feedbackFailures < fixture.feedbackRespondFailsTimes)
      ) {
        feedbackFailures += 1;
        throw new Error(fixture.feedbackRespondFails);
      }
      answered.set(feedbackId, body.response);
      return { id: feedbackId, taskId, status: 'answered', response: body.response };
    },
    reclaimSessionFsSnapshots: async (_id: string, request: { snapshotIds: string[] }) => ({
      deleted: request.snapshotIds,
      rejected: [],
      footprint: { snapshotCount: 0, totalNominalBytes: 0 },
    }),
    // Share: minted links are listed until revoked; the roster is the owner.
    listShares: async () => ({ shares: shares.filter(share => share.revokedAt === undefined) }),
    mintShare: async (id: string, request: Pick<ShareGrant, 'mode' | 'scope' | 'expiresAt'>) => {
      shareCount += 1;
      const grant: ShareGrant = {
        id: `grant-${shareCount}`,
        sessionId: id,
        tenantId: 'tenant-story',
        createdBy: 'you',
        mode: request.mode,
        scope: request.scope,
        ...(request.expiresAt !== undefined ? { expiresAt: request.expiresAt } : {}),
        createdAt: Math.floor(Date.now() / 1000),
      };
      shares.push(grant);
      return {
        grant,
        token: `tok-${shareCount}`,
        permalink: `https://harbor.example/s/${id}?grant=${grant.id}`,
        preview: {
          scope: request.scope,
          redactionForced: false,
          summary: 'Viewers see the conversation and the files; secrets stay redacted.',
          redactedCategories: ['secrets'],
        },
      };
    },
    revokeShare: async (_id: string, grantId: string) => {
      const grant = shares.find(share => share.id === grantId);
      if (grant) grant.revokedAt = Math.floor(Date.now() / 1000);
    },
    listParticipants: async (id: string) => ({
      session_id: id,
      participants: [
        {
          participant_id: 'owner',
          kind: 'owner',
          display_name: 'You',
          trust: 'trusted',
          state: 'active',
        },
      ],
    }),
    removeParticipant: async () => undefined,
    downgradeParticipant: async (_id: string, participantId: string) => ({
      participant_id: participantId,
      display_name: participantId,
      kind: 'collaborator',
      trust: 'untrusted',
      state: 'active',
    }),
    createAgentHarborFsShare: async (request: { branchId?: string; snapshotId?: string }) => ({
      tokenId: `fs-token-${shareCount + 1}`,
      token: 'fs-token',
      identifier: request.branchId ?? 'branch',
      scope: 'branch',
      expiresAt: new Date(Date.now() + 86_400_000).toISOString(),
      url: `agent-harbor://fs/${request.branchId ?? 'branch'}/${request.snapshotId ?? 'head'}`,
    }),
  };
  return new Proxy({} as TaskDetailsApi, {
    get(_target, property) {
      if (typeof property !== 'string') return undefined;
      // `then` is probed by `await`; a fake client is not a promise.
      if (property === 'then') return undefined;
      return answers[property] ?? notProvided(`api.${property}`);
    },
  });
}

/** The fake event subscription: replays the fixture's events once, asynchronously. */
/**
 * The session's live event stream: the fixture's events replayed to each
 * subscriber, then whatever the page's own actions cause (an instruction sent,
 * a stop), delivered to every subscriber and replayed to later ones, as the
 * server's stream would.
 */
interface MockEventBus {
  subscribe: SessionEvents;
  emit: (event: SessionEvent) => void;
}

function createMockEventBus(fixture: TaskDetailsFixture): MockEventBus {
  const emitted: SessionEvent[] = [];
  const listeners = new Set<(event: SessionEvent) => void>();
  const subscribe: SessionEvents = (_sessionId, callback) => {
    let active = true;
    const deliver = (event: SessionEvent) => {
      if (active) callback(event);
    };
    const timer = setTimeout(() => {
      for (const event of [...fixture.events, ...emitted]) deliver(event);
      listeners.add(deliver);
    }, 0);
    // A streaming stand-in: the agent thinks aloud, one event per tick.
    let tick = 0;
    const stream = fixture.streamMs
      ? setInterval(() => {
          tick += 1;
          deliver({
            type: 'thinking',
            sessionId: _sessionId,
            thought: `Step ${tick}: checking the refresh-token rotation against the reuse window, then the revocation list (${tick * 3} of the tests pass).`,
            ts: new Date(Date.UTC(2026, 0, 26, 10, 30, tick)).toISOString(),
          } as unknown as SessionEvent);
        }, fixture.streamMs)
      : undefined;
    return () => {
      active = false;
      listeners.delete(deliver);
      clearTimeout(timer);
      if (stream) clearInterval(stream);
    };
  };
  return {
    subscribe,
    emit: event => {
      emitted.push(event);
      for (const listener of listeners) listener(event);
    },
  };
}

/** The fake status-row chips' services: the stored preference and the fixture's frames. */
function createMockStatusChips(fixture: TaskDetailsFixture): StatusChipsServices {
  return {
    readShowRealCost: async () => fixture.showRealCost,
    writeShowRealCost: async () => undefined,
    openStream: (_sessionId, handlers) => {
      let active = true;
      const timer = setTimeout(() => {
        for (const summary of fixture.usageSummaries ?? []) {
          if (!active) return;
          handlers.onSnapshot(summary);
        }
      }, 0);
      return () => {
        active = false;
        clearTimeout(timer);
      };
    },
  };
}

/** The session's agent and model, as the stand-in model service's current choice. */
function sessionModelOf(session: Session): { current?: { agentId: string; modelId: string } } {
  const model = session.agent?.settings?.['model'];
  return typeof model === 'string' && model
    ? { current: { agentId: session.agent.type, modelId: model } }
    : {};
}

/** The stand-in model service of the instructions card's centre group. */
export function createStandInSessionModels(
  options: {
    switchFails?: string;
    multiModelSpend?: boolean;
    unavailable?: boolean;
    /** What the session runs: the recording's agent and model (`recordedAgent`). */
    current?: { agentId: string; modelId: string };
  } = {},
  delayMs = 300,
): SessionModelsService & { switches: string[] } {
  const switches: string[] = [];
  const wait = () => new Promise(resolve => setTimeout(resolve, delayMs));
  // Model ids only: the views name them through the one mapping (modelLabel).
  const agents: AgentSoftware[] = [
    {
      id: 'claude-code',
      name: 'Claude Code',
      models: [{ id: 'claude-opus-4-7' }, { id: 'claude-sonnet-4-6' }, { id: 'claude-haiku-4-5' }],
    },
    {
      id: 'codex',
      name: 'Codex',
      models: [{ id: 'gpt-5.2-codex' }, { id: 'gpt-5.2' }],
    },
    {
      id: 'gemini-cli',
      name: 'Gemini CLI',
      models: [{ id: 'gemini-3-pro' }],
    },
  ];
  // The session's own model is in its agent's list, whatever the recording served.
  let current = options.current ?? { agentId: agents[0]!.id, modelId: agents[0]!.models[0]!.id };
  const own = agents.find(agent => agent.id === current.agentId);
  if (own && !own.models.some(model => model.id === current.modelId)) {
    own.models.unshift({ id: current.modelId });
  }
  return {
    switches,
    available: () => !options.unavailable,
    catalog: async () => ({ current, agents }),
    switchModel: async (_id, modelId) => {
      await wait();
      if (options.switchFails) throw new Error(options.switchFails);
      switches.push(`model:${modelId}`);
      current = { ...current, modelId };
    },
    switchAgent: async (_id, agentId, modelId) => {
      await wait();
      if (options.switchFails) throw new Error(options.switchFails);
      switches.push(`agent:${agentId}/${modelId}`);
      current = { agentId, modelId };
    },
    spendByModel: async () =>
      options.multiModelSpend
        ? [
            {
              model: current.modelId,
              total: '$0.32',
              parts: [{ who: 'Main session', subAgent: false, cost: '$0.32' }],
            },
            {
              model: 'claude-haiku-4-5-20251001',
              total: '$0.06',
              parts: [
                { who: 'Explore: token storage', subAgent: true, cost: '$0.04' },
                { who: 'Explore: revocation lists', subAgent: true, cost: '$0.02' },
              ],
            },
            {
              model: 'claude-sonnet-4-6',
              total: '$0.03',
              parts: [{ who: 'Review: rotation tests', subAgent: true, cost: '$0.03' }],
            },
          ]
        : [
            {
              model: current.modelId,
              total: '$0.41',
              parts: [{ who: 'Main session', subAgent: false, cost: '$0.41' }],
            },
          ],
  };
}

/** A session's recorded LLM traffic: the list and each exchange's detail by id. */
export interface StandInLlmTraffic {
  list: LlmTrafficList;
  exchanges: Record<string, LlmTrafficExchangeDetail>;
}

/**
 * The LLM view's stand-in services: the recorded list and details; the
 * body search matches an exchange whose request or response holds the words;
 * the stream sends the list as one snapshot and ends (the session is over).
 * Without a recording: an empty list whose availability says none was read.
 */
export function createStandInLlmTraffic(
  traffic: StandInLlmTraffic | undefined,
  terminalLines: string[] = [],
): LlmTrafficServices {
  const empty = (sessionId: string): LlmTrafficList => ({
    sessionId,
    captured: false,
    exchanges: [],
    threads: [],
    links: {},
    availability: {
      state: 'unknown',
      reason: 'mock_services',
      detail: 'The stand-in services have no traffic recording.',
      sources: [],
    },
  });
  const list = (sessionId: string) => traffic?.list ?? empty(sessionId);
  return {
    getLlmTrafficAvailability: async sessionId =>
      list(sessionId).availability ?? empty(sessionId).availability!,
    getLlmTraffic: async (sessionId, filter) => {
      const all = list(sessionId);
      const q = filter?.q?.trim().toLowerCase();
      if (!q) return all;
      return {
        ...all,
        exchanges: all.exchanges.filter(summary =>
          JSON.stringify(traffic?.exchanges[summary.id] ?? {})
            .toLowerCase()
            .includes(q),
        ),
      };
    },
    getLlmTrafficExchange: async (_sessionId, exchangeId) => {
      const detail = traffic?.exchanges[exchangeId];
      if (!detail) throw new ApiClientError(`no exchange ${exchangeId}`, 404);
      return detail;
    },
    // The download links: the summaries, as the export's lines.
    exportUrl: (sessionId, format) =>
      `data:${format === 'har' ? 'application/json' : 'application/x-ndjson'},${encodeURIComponent(
        list(sessionId)
          .exchanges.map(summary => JSON.stringify(summary))
          .join('\n'),
      )}`,
    openStream: (sessionId, handlers) => {
      const timer = setTimeout(() => {
        handlers.onSnapshot(list(sessionId));
        handlers.onEnd();
      }, 0);
      return () => clearTimeout(timer);
    },
    getTerminalAt: async () => ({ anchorByte: 0, cols: 80, rows: 24, grid: terminalLines }),
  };
}

/**
 * How the stand-in delivers a recording. By default as the real server sends
 * a backlog: every frame at once (the TUI view opens on the latest state,
 * TDP-AREQ7, operator amendment 2026-11-21). `liveTyping` is for a story that
 * wants a live-typing demo: each frame after the pause the recording had
 * before it, capped at `maxGapMs`.
 */
export interface RecordedReplayOptions {
  liveTyping?: { maxGapMs: number };
}

/**
 * Delivers `frames` to `emit` (all at once, or paced as `liveTyping` asks),
 * starting once the panel has added its listeners, then calls `done`.
 * Returns the cancel.
 */
function deliverFrames(
  frames: readonly RecordedPtyFrame[],
  emit: (frame: RecordedPtyFrame) => void,
  done: () => void,
  options: RecordedReplayOptions,
  start: () => void = () => undefined,
): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let closed = false;
  const maxGapMs = options.liveTyping?.maxGapMs;
  const step = (index: number) => {
    if (closed) return;
    if (maxGapMs === undefined) {
      for (const frame of frames) {
        if (closed) return;
        emit(frame);
      }
      if (!closed) done();
      return;
    }
    if (index >= frames.length) {
      done();
      return;
    }
    const frame = frames[index]!;
    emit(frame);
    const next = frames[index + 1];
    const gap = next ? Math.min(maxGapMs, Math.max(0, next.timestamp - frame.timestamp)) : 0;
    timer = setTimeout(() => step(index + 1), gap);
  };
  // Start once the panel has added its listeners.
  timer = setTimeout(() => {
    start();
    step(0);
  }, 0);
  return () => {
    closed = true;
    if (timer) clearTimeout(timer);
  };
}

/**
 * The `/pty` stream of an ended session over recorded frames: every frame as
 * a `pty` event, at once (the server's backlog), and then the stream ends
 * (`error`, as an `EventSource` reports the server closing it), so the panel
 * prints "[end of recording]".
 */
export function createRecordedPtySource(
  frames: readonly RecordedPtyFrame[],
  options: RecordedReplayOptions = {},
): RecordingEventSource {
  const ptyHandlers: Array<(event: { data: string }) => void> = [];
  const errorHandlers: Array<() => void> = [];
  const cancel = deliverFrames(
    frames,
    frame => {
      for (const handler of ptyHandlers) handler({ data: JSON.stringify(frame) });
    },
    () => {
      for (const handler of errorHandlers) handler();
    },
    options,
  );
  return {
    close: cancel,
    addEventListener: (type: 'pty' | 'error', handler: never) => {
      if (type === 'pty') ptyHandlers.push(handler);
      else errorHandlers.push(handler);
    },
  } as RecordingEventSource;
}

/**
 * The live terminal socket of a running session over recorded frames: it
 * opens, then sends every frame as the server's `pty` (or `resize`) message,
 * at once (the backlog), and stays open, as a session that keeps running.
 * What the viewer types goes nowhere.
 */
export function createRecordedTerminalSocket(
  frames: readonly RecordedPtyFrame[],
  options: RecordedReplayOptions = {},
): TerminalSocket {
  const handlers = {
    message: [] as Array<(event: { data: string }) => void>,
    open: [] as Array<() => void>,
  };
  const cancel = deliverFrames(
    frames,
    frame => {
      const message =
        frame.type === 'terminal'
          ? { type: 'pty', data: frame.data }
          : { type: 'resize', cols: frame.cols, rows: frame.rows };
      for (const handler of handlers.message) handler({ data: JSON.stringify(message) });
    },
    () => undefined,
    options,
    () => {
      for (const handler of handlers.open) handler();
    },
  );
  return {
    send: () => undefined,
    close: cancel,
    addEventListener: ((type: string, handler: never) => {
      if (type === 'message') handlers.message.push(handler);
      else if (type === 'open') handlers.open.push(handler);
    }) as TerminalSocket['addEventListener'],
  };
}

/** A stand-in clipboard: keeps the copied texts, or refuses each copy. */
export function createStandInClipboard(refuses = false): {
  writeText: (text: string) => Promise<void>;
  copied: string[];
} {
  const copied: string[] = [];
  return {
    copied,
    writeText: async text => {
      if (refuses) throw new Error('The stand-in clipboard refuses');
      copied.push(text);
    },
  };
}

/**
 * A task with `count` live agents (the live-agents pill): the implementation
 * agent, then a Manager, then reviewers, a researcher and a planner.
 */
export function agentsTaskDetailsFixture(count: number): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  const session = (id: string, role: string, status: string) => ({
    id,
    role,
    status,
    started_at: '2026-01-26T10:22:00Z',
    prompt: base.session.prompt,
  });
  const all = [
    session(base.session.id, 'implementation', 'running'),
    session('mgr-1', 'manager', 'running'),
    session('rev-sec', 'reviewer', 'running'),
    session('rev-perf', 'reviewer', 'paused'),
    session('research-1', 'research', 'running'),
    session('plan-1', 'planning', 'running'),
  ].slice(0, count);
  return {
    ...base,
    sessions: {
      task_id: base.taskId,
      total: all.length,
      sessions: all,
    } as TaskDetailsFixture['sessions'],
  };
}

/** Fake services for `createTaskDetailsPageVM`. `navigated` records the page's navigations. */
export function createMockTaskDetailsServices(
  fixture: TaskDetailsFixture = defaultTaskDetailsFixture(),
  navigated: string[] = [],
): TaskDetailsServices {
  const bus = createMockEventBus(fixture);
  return {
    api: createMockApi(fixture, bus),
    events: bus.subscribe,
    history: {
      detail: async () => ({ detail: null, stepUp: null }),
    },
    // The left sidebar's stand-in, the very one the home page's stories inject.
    sidebar: createStandInWorkspaceSidebarServices({
      navigate: path => {
        navigated.push(path);
      },
    }),
    // The composer's microphone: a clip as long as the recording lasted.
    voice: createStandInVoiceRecorder(),
    // The composer's completion: the stand-in session workspace (WAC-AREQ2).
    autocomplete: createStandInComposerAutocomplete(fixture.autocomplete),
    // The top bar search box: the stand-in session index (HSS4).
    search: createStandInSessionSearch(),
    // The main session's model: a catalog of three agent programs, switches
    // that succeed (or fail, `models.switchFails`) after a short wait, and the
    // spend per model (several, with sub-agents, `models.multiModelSpend`).
    models: createStandInSessionModels({ ...sessionModelOf(fixture.session), ...fixture.models }),
    // The clipboard: records what was copied (`copied`), or refuses.
    clipboard: createStandInClipboard(fixture.clipboardRefuses ?? false),
    // The sessions terminal links may name; the fixture lists this task's own.
    terminalLinkDirectory: createSessionLinkDirectoryStore({
      listSessions: async () => [fixture.session],
    }),
    preferences: {
      readCenterView: () => fixture.centerView,
      writeCenterView: () => undefined,
    },
    statusChips: createMockStatusChips(fixture),
    contextBreakdown: {
      // The stories have no hub: an ask gets the fixture's answer, or is refused as a session the
      // caller may not read.
      fetchBreakdown: () =>
        fixture.contextBreakdown
          ? Promise.resolve(fixture.contextBreakdown)
          : Promise.reject(new ApiClientError('not available', 404)),
      now: () => Date.now(),
    },
    router: {
      routeId: () => fixture.taskId,
      navigate: path => {
        navigated.push(path);
      },
      searchParams: () => ({}),
      setSearchParams: () => undefined,
    },
    platform: { capabilities: () => fixture.capabilities },
    // The LLM view: the recorded traffic, or none.
    llmTraffic: createStandInLlmTraffic(fixture.llmTraffic, fixture.terminalLines ?? []),
    // The TUI view's backlog of an ended session: the recorded frames, at once,
    // and the live socket of a running one, over the same recorded frames.
    ...(fixture.ptyFrames
      ? {
          terminal: {
            createEventSource: () => createRecordedPtySource(fixture.ptyFrames ?? []),
            createSocket: () => createRecordedTerminalSocket(fixture.ptyFrames ?? []),
            // The TUI's seek (TDP-AREQ7): the route over the recorded keyframes.
            ...(fixture.keyframes
              ? { keyframes: standInKeyframes(fixture.ptyFrames ?? [], fixture.keyframes) }
              : {}),
          },
        }
      : {}),
    // The breadcrumb's workspace switcher: three workspaces and the template picker.
    workspaceSwitcher: fixture.workspaceSwitcher ?? createFakeWorkspaceSwitcher(),
    // The runway chip's and the account popup's stand-in, only for a fixture that has accounts.
    ...(fixture.account ? { account: createStandInAccountServices(fixture.account) } : {}),
    ...(fixture.subprocesses ? { subprocesses: fixture.subprocesses } : {}),
    // The right sidebar's stand-in: the task's branch, its AREQs and milestones, stateful
    // (approve, reword, reject and comments change what later reads return).
    changes: createMockChangesApi({
      fixture:
        fixture.changes ??
        createBranchSessionFixture({ sessionId: fixture.session.id, fileDiffs: fixture.fileDiffs }),
    }),
  };
}

/**
 * `GET …/recording/keyframes` over a recording: the frames' byte offsets are
 * counted once, here, and each request is a lookup (the plugin built the
 * keyframes when it recorded; nothing is computed while a story renders).
 */
function standInKeyframes(
  frames: RecordedPtyFrame[],
  keyframes: RecordedKeyframes,
): (sessionId: string) => FetchKeyframes {
  const bySession = new Map<string, FetchKeyframes>();
  return sessionId => {
    let fetchKeyframes = bySession.get(sessionId);
    if (!fetchKeyframes) {
      fetchKeyframes = keyframesFromFrames(sessionId, frames, keyframes);
      bySession.set(sessionId, fetchKeyframes);
    }
    return fetchKeyframes;
  };
}

/**
 * The composer's voice recorder stand-in: no microphone; a recording yields a
 * clip as long as it lasted (at least a second), 16 kHz mono PCM16 sized.
 */
export function createStandInVoiceRecorder(now: () => number = Date.now): VoiceRecorder {
  let clips = 0;
  return {
    start: async () => {
      const started = now();
      return {
        stop: async () => {
          const durationMs = Math.max(1000, now() - started);
          return {
            name: `voice-${++clips}.wav`,
            sizeBytes: 44 + Math.round((durationMs / 1000) * 16_000) * 2,
            durationMs,
          };
        },
      };
    },
  };
}
