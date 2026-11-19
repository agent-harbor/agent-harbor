/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mock API response data for task details stories.
 *
 * Uses REST client types (SessionEvent, Session, etc.) so the story data flow
 * mirrors the real app: API response → events → card components.
 */

import type {
  Session,
  SessionEvent,
  BranchMaintenanceStatusResponse,
  StartingPointImageGcStatusResponse,
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionFileReadEvent,
  SessionUserInputEvent,
  PipelineStage as ApiPipelineStage,
} from '@agent-harbor/rest-client';
import type { ModifiedFile } from '../../components/task-details/file-types';

// =============================================================================
// Session fixture
// =============================================================================

const SESSION_ID = 'session-detail';

export const mockSession: Session = {
  id: SESSION_ID,
  status: 'running',
  prompt: 'Implement OAuth2 authentication with refresh token rotation',
  createdAt: '2026-01-26T10:22:00Z',
  updatedAt: '2026-01-26T10:22:00Z',
  baseSnapshot: {
    kind: 'starting-point-image',
    id: 'sp-oauth2-layer4-clean',
    contentId: 'sha256:oauth2-layer4-selected',
  } as unknown as NonNullable<Session['baseSnapshot']>,
  startingPointSelection: {
    kind: 'image-backed',
    startingPointId: 'sp-oauth2-layer4-clean',
    selectedArtifactIdentity: 'sha256:oauth2-layer4-selected',
    fallbackReason: 'clean request reused the nearest compatible Layer-4 artifact',
  } as NonNullable<Session['startingPointSelection']>,
  startingPointFallbackReason: 'clean request reused the nearest compatible Layer-4 artifact',
  vcs: {
    repo_url: 'https://github.com/agent-harbor/core.git',
    branch: 'feature/oauth2',
  },
  runtime: { type: 'local' },
  agent: {
    type: 'claude-code',
    version: 'latest',
    // The feed's sender of the agent's rows: "Opus 4.7" (the April design).
    settings: { model: 'claude-opus-4-7' },
  },
  links: {
    self: `/api/v1/sessions/${SESSION_ID}`,
    events: `/api/v1/sessions/${SESSION_ID}/events`,
    logs: `/api/v1/sessions/${SESSION_ID}/logs`,
  },
};

export const mockBranchMaintenanceStatus: BranchMaintenanceStatusResponse = {
  configuredTrackedRefs: [
    {
      project: 'agent-harbor-core',
      'repo-url': 'https://github.com/agent-harbor/core.git',
      ref: 'refs/heads/feature/oauth2',
      'execution-environments': [
        {
          kind: 'devcontainer',
          name: 'default',
          os: 'linux',
          arch: 'x86_64',
          'artifact-kind': 'oci-image',
        },
      ],
      'refresh-cadence': '15m',
      'stale-after': '1h',
    },
  ],
  statuses: [
    {
      key: {
        project: 'agent-harbor-core',
        repo_url: 'https://github.com/agent-harbor/core.git',
        ref_name: 'refs/heads/feature/oauth2',
        environment: { kind: 'devcontainer', name: 'default' },
        architecture: { os: 'linux', arch: 'x86_64', variant: null },
        artifact_kind: 'oci-image',
      },
      in_flight: null,
      last_result: {
        outcome: 'built',
        trigger: 'manual',
        resolved_source_commit: 'oauth2-build-commit',
        artifact: {
          artifact_identity: 'sha256:oauth2-layer4-current',
          resolved_source_commit: 'oauth2-build-commit',
          source_ref: 'refs/heads/feature/oauth2',
          created_at: '2026-01-26T10:20:00Z',
        },
        previous_valid_artifact: {
          artifact_identity: 'sha256:oauth2-layer4-previous',
          resolved_source_commit: 'oauth2-previous-commit',
          source_ref: 'refs/heads/feature/oauth2',
          created_at: '2026-01-25T09:20:00Z',
        },
        message: 'Layer-4 artifact built',
        completed_at: '2026-01-26T10:21:00Z',
      },
      previous_valid_artifact: {
        artifact_identity: 'sha256:oauth2-layer4-current',
        resolved_source_commit: 'oauth2-build-commit',
        source_ref: 'refs/heads/feature/oauth2',
        created_at: '2026-01-26T10:20:00Z',
      },
      next_retry_at: null,
      consecutive_failures: 0,
    },
  ],
  count: 1,
};

export const mockStartingPointImageGcStatus: StartingPointImageGcStatusResponse = {
  activeImageArtifactCount: 2,
  activeProviderNativeReferenceCount: 2,
  missingProviderNativeReferenceCount: 0,
  groups: [
    {
      artifactKind: 'oci-image',
      provider: 'oci',
      count: 2,
      providerNativeReferenceCount: 2,
      missingProviderNativeReferenceCount: 0,
      totalSizeBytes: 10485760,
      totalActualSizeBytes: 7340032,
      totalLogicalSizeBytes: 20971520,
      totalCloudStorageCostMicros: 0,
      artifacts: [
        {
          startingPointId: 'sp-oauth2-layer4-clean',
          repoUrl: 'https://github.com/agent-harbor/core.git',
          recordKind: 'clean-build',
          artifactKind: 'oci-image',
          artifactIdentity: 'sha256:oauth2-layer4-current',
          parentArtifactIdentity: 'sha256:oauth2-layer3',
          provider: 'oci',
          providerReference: 'registry.example/agent-harbor/oauth2:current',
          providerMetadata: { layer: '4', mode: 'clean' },
          resolvedSourceCommit: 'oauth2-build-commit',
          sourceRef: 'refs/heads/feature/oauth2',
          recipeCacheKey: 'oauth2-layer4-clean',
          retentionClass: 'cache',
          sizeBytes: 5242880,
          actualSizeBytes: 3670016,
          logicalSizeBytes: 10485760,
          cloudStorageCostMicros: null,
          artifactCreatedAt: '2026-01-26T10:20:00Z',
          artifactLastUsedAt: null,
          artifactUseCount: 1,
        },
        {
          startingPointId: 'sp-oauth2-layer4-previous',
          repoUrl: 'https://github.com/agent-harbor/core.git',
          recordKind: 'clean-build',
          artifactKind: 'oci-image',
          artifactIdentity: 'sha256:oauth2-layer4-previous',
          parentArtifactIdentity: 'sha256:oauth2-layer3',
          provider: 'oci',
          providerReference: 'registry.example/agent-harbor/oauth2:previous',
          providerMetadata: { layer: '4', mode: 'clean' },
          resolvedSourceCommit: 'oauth2-previous-commit',
          sourceRef: 'refs/heads/feature/oauth2',
          recipeCacheKey: 'oauth2-layer4-previous',
          retentionClass: 'cache',
          sizeBytes: 5242880,
          actualSizeBytes: 3670016,
          logicalSizeBytes: 10485760,
          cloudStorageCostMicros: null,
          artifactCreatedAt: '2026-01-25T09:20:00Z',
          artifactLastUsedAt: null,
          artifactUseCount: 0,
        },
      ],
    },
  ],
  intentTracking: {
    status: 'available',
    unfinishedCount: 1,
    malformedCount: 0,
    unfinishedByProvider: [
      {
        provider: 'aws-ec2',
        count: 1,
        statuses: [{ status: 'remote-create-in-flight', count: 1 }],
      },
    ],
    message: null,
  },
  lastReconciliation: {
    status: 'not-run',
    message: 'startup image reconciliation has not run for this tenant yet',
  },
};

// =============================================================================
// Event fixtures
// =============================================================================

export const mockEvents: SessionEvent[] = [
  {
    type: 'user_input',
    sessionId: SESSION_ID,
    content: 'Implement OAuth2 authentication with refresh tokens',
    input_type: 'text',
    ts: '2026-01-26T10:22:00Z',
  } satisfies SessionUserInputEvent,

  {
    type: 'thinking',
    sessionId: SESSION_ID,
    thought:
      "I'll analyze the existing auth module and implement OAuth2 with PKCE flow and refresh token rotation...",
    ts: '2026-01-26T10:23:15Z',
  } satisfies ThinkingEvent,

  {
    type: 'file_read',
    sessionId: SESSION_ID,
    file_path: 'src/auth/index.ts',
    start_line: 1,
    end_line: 45,
    ts: '2026-01-26T10:23:28Z',
  } satisfies SessionFileReadEvent,

  {
    type: 'file_read',
    sessionId: SESSION_ID,
    file_path: 'src/auth/token.ts',
    start_line: 12,
    end_line: 38,
    ts: '2026-01-26T10:23:30Z',
  } satisfies SessionFileReadEvent,

  {
    type: 'thinking',
    sessionId: SESSION_ID,
    thought:
      'The existing token module handles basic JWT creation. I need to extend it with refresh token support and add a TokenStore for persistent storage.',
    ts: '2026-01-26T10:23:45Z',
  } satisfies ThinkingEvent,

  {
    type: 'user_input',
    sessionId: SESSION_ID,
    content:
      'Make sure to use PKCE flow instead of plain client credentials — we need it for the mobile app too',
    input_type: 'text',
    user_name: 'Alice',
    ts: '2026-01-26T10:23:50Z',
  } satisfies SessionUserInputEvent,

  {
    type: 'file_edit',
    sessionId: SESSION_ID,
    file_path: 'src/auth/oauth2.ts',
    lines_added: 25,
    lines_removed: 3,
    ts: '2026-01-26T10:24:00Z',
  } satisfies FileEditEvent,

  {
    type: 'file_edit',
    sessionId: SESSION_ID,
    file_path: 'src/config.ts',
    lines_added: 5,
    lines_removed: 1,
    ts: '2026-01-26T10:24:01Z',
  } satisfies FileEditEvent,

  {
    type: 'file_edit',
    sessionId: SESSION_ID,
    file_path: 'tests/auth.test.ts',
    lines_added: 120,
    lines_removed: 0,
    ts: '2026-01-26T10:24:02Z',
  } satisfies FileEditEvent,

  {
    type: 'tool_execution',
    sessionId: SESSION_ID,
    tool_name: 'bash',
    tool_args: { command: "cat src/auth/oauth2.ts | grep -n 'async' | head -5" },
    tool_output: `4:export async function authenticate(config: AuthConfig): Promise<Token> {\n14:      const refreshed = await refreshToken(existing.refreshToken, config);\n22:  const response = await fetch(config.tokenUrl, {\n32:  const token = await createToken(response);\n33:  await tokenStore.save(token);`,
    exit_code: 0,
    pipeline_stages: [
      { command: 'cat', exit_code: 0, output_bytes: 1240, skipped: false },
      { command: 'grep', exit_code: 0, output_bytes: 186, skipped: false },
      { command: 'head', exit_code: 0, output_bytes: 186, skipped: false },
    ] satisfies ApiPipelineStage[],
    ts: '2026-01-26T10:24:10Z',
  } satisfies ToolExecutionEvent,

  {
    type: 'tool_execution',
    sessionId: SESSION_ID,
    tool_name: 'bash',
    tool_args: { command: 'npx tsc --noEmit' },
    exit_code: 0,
    ts: '2026-01-26T10:24:15Z',
  } satisfies ToolExecutionEvent,
];

/** The currently running command (shown as hero card). */
export const mockActiveEvent: ToolExecutionEvent = {
  type: 'tool_execution',
  sessionId: SESSION_ID,
  tool_name: 'bash',
  tool_args: { command: 'npx vitest run tests/auth.test.ts' },
  exit_code: 0,
  ts: '2026-01-26T10:24:30Z',
};

// =============================================================================
// File fixtures (for diff panel)
// =============================================================================

export const mockModifiedFiles: ModifiedFile[] = [
  { id: '1', path: 'src/auth/oauth2.ts', status: 'modified', linesAdded: 25, linesRemoved: 3 },
  { id: '2', path: 'src/config.ts', status: 'modified', linesAdded: 5, linesRemoved: 1 },
  { id: '3', path: 'tests/auth.test.ts', status: 'added', linesAdded: 120, linesRemoved: 0 },
];

export const mockFileDiffs: Record<string, string> = {
  'src/auth/oauth2.ts': `@@ -1,10 +1,32 @@
 import { AuthConfig } from './config';
-import { createToken } from './token';
+import { createToken, refreshToken } from './token';
+import { TokenStore } from './store';

-export function authenticate(config: AuthConfig) {
-  const token = createToken(config.clientId, config.secret);
-  return token;
+export async function authenticate(config: AuthConfig): Promise<Token> {
+  const tokenStore = new TokenStore(config.storePath);
+  const existing = await tokenStore.load();
+
+  if (existing && !existing.isExpired()) {
+    return existing;
+  }
+
+  if (existing?.refreshToken) {
+    try {
+      const refreshed = await refreshToken(existing.refreshToken, config);
+      await tokenStore.save(refreshed);
+      return refreshed;
+    } catch {
+      // Refresh failed, fall through to full auth
+    }
+  }
+
+  const response = await fetch(config.tokenUrl, {
+    method: 'POST',
+    headers: { 'Content-Type': 'application/json' },
+    body: JSON.stringify({
+      grant_type: 'client_credentials',
+      client_id: config.clientId,
+      client_secret: config.secret,
+    }),
+  });
+
+  const token = await createToken(response);
+  await tokenStore.save(token);
+  return token;
 }`,

  'src/config.ts': `@@ -5,7 +5,11 @@
 export interface AuthConfig {
   clientId: string;
   secret: string;
-  tokenUrl: string;
+  tokenUrl: string;
+  /** Path to persistent token storage */
+  storePath: string;
+  /** Token refresh window in seconds (default: 300) */
+  refreshWindow?: number;
 }`,

  'tests/auth.test.ts': `@@ -0,0 +1,120 @@
+import { describe, it, expect, vi } from 'vitest';
+import { authenticate } from '../src/auth/oauth2';
+import { TokenStore } from '../src/auth/store';
+
+describe('OAuth2 Authentication', () => {
+  const baseConfig = {
+    clientId: 'test-client',
+    secret: 'test-secret',
+    tokenUrl: 'https://auth.example.com/token',
+    storePath: '/tmp/test-tokens',
+  };
+
+  it('should authenticate with client credentials', async () => {
+    global.fetch = vi.fn().mockResolvedValue({
+      ok: true,
+      json: () => Promise.resolve({
+        access_token: 'new-token',
+        expires_in: 3600,
+        refresh_token: 'refresh-123',
+      }),
+    });
+
+    const token = await authenticate(baseConfig);
+    expect(token.accessToken).toBe('new-token');
+    expect(fetch).toHaveBeenCalledWith(
+      baseConfig.tokenUrl,
+      expect.objectContaining({ method: 'POST' }),
+    );
+  });
+
+  it('should reuse cached token when not expired', async () => {
+    const mockToken = {
+      accessToken: 'cached-token',
+      isExpired: () => false,
+      refreshToken: 'refresh-456',
+    };
+    vi.spyOn(TokenStore.prototype, 'load').mockResolvedValue(mockToken);
+
+    const token = await authenticate(baseConfig);
+    expect(token.accessToken).toBe('cached-token');
+    expect(fetch).not.toHaveBeenCalled();
+  });
+
+  it('should refresh expired token', async () => {
+    const expiredToken = {
+      accessToken: 'expired',
+      isExpired: () => true,
+      refreshToken: 'refresh-789',
+    };
+    vi.spyOn(TokenStore.prototype, 'load').mockResolvedValue(expiredToken);
+    global.fetch = vi.fn().mockResolvedValue({
+      ok: true,
+      json: () => Promise.resolve({
+        access_token: 'refreshed-token',
+        expires_in: 3600,
+        refresh_token: 'refresh-new',
+      }),
+    });
+
+    const token = await authenticate(baseConfig);
+    expect(token.accessToken).toBe('refreshed-token');
+  });
+});`,
};

// =============================================================================
// Mock API data — models, repositories, branches
// =============================================================================

import type { DraftRepository } from '../../components/task-feed/draft/draftCardUtils';

/**
 * Available models from the API. Arena options appear at the top.
 * These match the real agent/model names from the backend catalog.
 */
export const mockAvailableModels: string[] = [
  // Arena modes (blind ELO-paired comparison)
  '⚔ Arena: High Effort',
  '⚔ Arena: Balanced',
  '⚔ Arena: Low Cost',
  '⚔ Arena: Random',
  // Anthropic
  'Claude Opus 4.6',
  'Claude Sonnet 4.6',
  'Claude Haiku 4.5',
  // OpenAI
  'GPT-4o',
  'GPT-4 Turbo',
  'o3',
  // Google
  'Gemini 2.5 Pro',
  'Gemini 2.5 Flash',
  // Agents
  'Codex',
  'Windsurf',
  'Cursor',
];

/** Available repositories from the API. */
export const mockAvailableRepositories: DraftRepository[] = [
  {
    id: '1',
    name: 'agent-harbor',
    url: 'https://github.com/agent-harbor/agent-harbor.git',
    keywords: ['ah', 'main', 'mono', 'monorepo'],
  },
  {
    id: '2',
    name: 'platform',
    url: 'https://github.com/agent-harbor/platform.git',
    keywords: ['plat', 'commercial', 'billing', 'auth'],
  },
  {
    id: '3',
    name: 'agent-harbor.com',
    url: 'https://github.com/agent-harbor/agent-harbor.com.git',
    keywords: ['website', 'landing', 'marketing'],
  },
  {
    id: '4',
    name: 'docs',
    url: 'https://github.com/agent-harbor/docs.git',
    keywords: ['documentation', 'guides'],
  },
];

/** Available branches from the API. */
export const mockAvailableBranches: string[] = [
  'main',
  'develop',
  'feature/oauth2-pkce',
  'feature/arena-mode',
  'fix/session-reconnect',
  'release/v0.7',
];

// =============================================================================
// Task list fixtures
// =============================================================================

import type { TaskListItemProps } from '../../components/task-details/TaskListItem';

export const mockTaskList: TaskListItemProps[] = [
  {
    sessionId: 'session-detail',
    prompt: 'Implement OAuth2 authentication with refresh token rotation',
    status: 'running',
    isSelected: true,
    progressPercent: 40,
    progressLabel: '2/5',
  },
  {
    sessionId: 'session-2',
    prompt: 'Fix TypeScript compilation errors in dashboard component',
    status: 'completed',
  },
  {
    sessionId: 'session-3',
    prompt: 'Add rate limiting middleware for API endpoints',
    status: 'completed',
  },
  {
    sessionId: 'session-4',
    prompt: 'Refactor database queries for better performance',
    status: 'queued',
  },
  {
    sessionId: 'session-5',
    prompt: 'Update CI pipeline for ARM64 builds',
    status: 'running',
    progressPercent: 75,
    progressLabel: '3/4',
  },
  {
    sessionId: 'session-6',
    prompt: 'Fix memory leak in WebSocket connection handler',
    status: 'failed',
  },
  {
    sessionId: 'session-7',
    prompt: 'Add unit tests for credential encryption module',
    status: 'completed',
  },
  {
    sessionId: 'session-8',
    prompt: 'Implement workspace snapshot restore from timeline',
    status: 'paused',
  },
];

// =============================================================================
// Event-to-card mapping helpers
// =============================================================================

/**
 * Groups consecutive file_read events into a single read action,
 * and consecutive file_edit events into a single edit action.
 * Other events pass through as-is.
 */
export interface TimelineEntry {
  type: 'user_input' | 'thinking' | 'read_group' | 'edit_group' | 'tool_execution';
  events: SessionEvent[];
  ts: string;
}

/**
 * Extract ISO timestamp from any SessionEvent.
 * Most events use `ts: string`, but SubAgentEvent/DelegationEvent/OrchestrationEvent use `timestamp: number`.
 */
function getEventTs(event: SessionEvent): string {
  if ('ts' in event && typeof event.ts === 'string') return event.ts;
  if ('timestamp' in event && typeof event.timestamp === 'number')
    return new Date(event.timestamp * 1000).toISOString();
  return new Date().toISOString();
}

export function groupEventsForTimeline(events: SessionEvent[]): TimelineEntry[] {
  const entries: TimelineEntry[] = [];
  let i = 0;

  while (i < events.length) {
    const event = events[i]!;

    if (event.type === 'file_read') {
      const group: SessionEvent[] = [];
      while (i < events.length && events[i]!.type === 'file_read') {
        group.push(events[i]!);
        i++;
      }
      entries.push({ type: 'read_group', events: group, ts: getEventTs(group[0]!) });
    } else if (event.type === 'file_edit') {
      const group: SessionEvent[] = [];
      while (i < events.length && events[i]!.type === 'file_edit') {
        group.push(events[i]!);
        i++;
      }
      entries.push({ type: 'edit_group', events: group, ts: getEventTs(group[0]!) });
    } else {
      entries.push({
        type: event.type as TimelineEntry['type'],
        events: [event],
        ts: getEventTs(event),
      });
      i++;
    }
  }

  return entries;
}

/** Format ISO timestamp to HH:MM:SS for card display. */
export function formatEventTimestamp(ts: string): string {
  const date = new Date(ts);
  return date.toISOString().slice(11, 19);
}
