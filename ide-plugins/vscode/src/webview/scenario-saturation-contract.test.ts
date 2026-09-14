/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import type { SessionEvent } from '@agent-harbor/webui-shared/api';
import { beforeAll, describe, expect, it } from 'vitest';

type ScenarioContract = {
  readonly file: string;
  readonly lineage: 'original-m2' | 'm46-addition';
  readonly taskId: string;
  readonly title: string;
  readonly status: 'running' | 'completed';
  readonly sessions: readonly string[];
  readonly branches: readonly string[];
  readonly modifiedFiles: readonly string[];
  readonly timelineSnippets: readonly string[];
  readonly selectedStreamChecks?: readonly {
    readonly sessionId: string;
    readonly mustContain: readonly string[];
    readonly mustNotContain: readonly string[];
  }[];
  readonly routeIndicator?: string;
};

type WebviewTestApi = (typeof import('./index.js'))['__test__'];

const scenarioRoot = resolve(
  dirname(fileURLToPath(import.meta.url)),
  '../../../../tests/ide-e2e/scenarios',
);

const vscodeRuntimeCaveat =
  'M46 VS Code coverage is degraded: this unit contract exercises webview state derivation, while WDIO runtime saturation remains blocked by the known Nix/chromedriver dynamic-linker failure.';

let webview: WebviewTestApi;

beforeAll(async () => {
  Object.assign(globalThis, {
    window: { addEventListener: () => undefined },
    acquireVsCodeApi: () => ({
      postMessage: () => undefined,
      getState: () => ({}),
      setState: () => undefined,
    }),
  });
  webview = (await import('./index.js')).__test__;
});

const contracts: readonly ScenarioContract[] = [
  {
    file: 'single-task-impl-then-review.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-single-001',
    title: 'Implement greeting helper',
    status: 'completed',
    sessions: [
      'ide-session-single-manager',
      'ide-session-single-implementation',
      'ide-session-single-coordinator',
      'ide-session-single-reviewer',
      'ide-session-single-supervisor',
    ],
    branches: ['branch-single-base', 'branch-single-impl'],
    modifiedFiles: ['src/lib.rs'],
    timelineSnippets: ['single task implementation then review', 'Review approved'],
  },
  {
    file: 'feedback-request-immediate-response.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-feedback-immediate',
    title: 'Immediate feedback approval',
    status: 'completed',
    sessions: [
      'ide-session-feedback-immediate-manager',
      'ide-session-feedback-immediate-implementation',
      'ide-session-feedback-immediate-supervisor',
    ],
    branches: ['branch-feedback-immediate'],
    modifiedFiles: ['.ah/feedback/immediate-response.txt'],
    timelineSnippets: ['feedback-immediate-001', 'Approved from editor reply overlay'],
  },
  {
    file: 'feedback-request-delayed-response.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-feedback-delayed',
    title: 'Delayed feedback approval',
    status: 'completed',
    sessions: [
      'ide-session-feedback-delayed-manager',
      'ide-session-feedback-delayed-implementation',
      'ide-session-feedback-delayed-supervisor',
    ],
    branches: ['branch-feedback-delayed'],
    modifiedFiles: ['.ah/feedback/delayed-response.txt'],
    timelineSnippets: ['feedback-delayed-001', 'Approved after checking the diff'],
  },
  {
    file: 'presence-change-mid-task.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-presence-change',
    title: 'Presence route switch',
    status: 'completed',
    sessions: [
      'ide-session-presence-manager',
      'ide-session-presence-implementation',
      'ide-session-presence-supervisor',
    ],
    branches: ['branch-presence-telegram'],
    modifiedFiles: ['.ah/notifications/route.txt'],
    timelineSnippets: ['Slack', 'Telegram', 'notification_route=telegram'],
    routeIndicator: 'Notifications routed to: Telegram',
  },
  {
    file: 'two-milestone-with-fleet.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-two-milestone-fleet',
    title: 'Two milestones with fleet',
    status: 'completed',
    sessions: [
      'ide-session-fleet-manager',
      'ide-session-fleet-implementation-m0',
      'ide-session-fleet-supervisor-m0',
      'ide-session-fleet-implementation-m1',
      'ide-session-fleet-coordinator',
      'ide-session-fleet-reviewer',
    ],
    branches: ['branch-fleet-m0', 'branch-fleet-m1'],
    modifiedFiles: ['src/greeting.txt', 'src/farewell.txt'],
    timelineSnippets: ['cargo test -p greeting', 'no matched follower hosts', 'fleet evidence'],
  },
  {
    file: 'branch-switch-with-change-manifest.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-branch-a',
    title: 'Branch A theme',
    status: 'completed',
    sessions: ['ide-session-branch-manager', 'ide-session-branch-a-implementation'],
    branches: ['branch-switch-a'],
    modifiedFiles: ['src/theme.ts'],
    timelineSnippets: ['blue', 'change manifest'],
  },
  {
    file: 'cross-task-preview.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-preview-focused',
    title: 'Focused implementation',
    status: 'running',
    sessions: ['ide-session-preview-manager', 'ide-session-preview-focused-implementation'],
    branches: ['branch-preview-focused'],
    modifiedFiles: ['README.md'],
    timelineSnippets: ['README.md', 'agentharborfs://branches/branch-preview-task/config.txt'],
  },
  {
    file: 'remote-branch-import.yaml',
    lineage: 'original-m2',
    taskId: 'ide-task-remote-import',
    title: 'Remote branch import',
    status: 'completed',
    sessions: [
      'ide-session-remote-manager',
      'ide-session-remote-implementation',
      'ide-session-remote-supervisor',
    ],
    branches: ['branch-remote-import-local'],
    modifiedFiles: ['imports/remote.txt'],
    timelineSnippets: ['ah fs import', 'hash-checked'],
  },
  {
    file: 'multi-agent-task-stream-switching.yaml',
    lineage: 'm46-addition',
    taskId: 'ide-task-stream-switching',
    title: 'Multi-agent stream switching',
    status: 'completed',
    sessions: ['ide-session-stream-implementer', 'ide-session-stream-reviewer'],
    branches: ['branch-stream-implementer', 'branch-stream-reviewer'],
    modifiedFiles: ['src/plan.ts', 'review/notes.txt'],
    timelineSnippets: [
      'Implementer stream: writing deterministic plan implementation',
      'Reviewer stream: checking the implementer output',
      'review notes written by code reviewer',
    ],
    selectedStreamChecks: [
      {
        sessionId: 'ide-session-stream-implementer',
        mustContain: ['Implementer stream: writing deterministic plan implementation'],
        mustNotContain: ['Reviewer stream: checking the implementer output'],
      },
      {
        sessionId: 'ide-session-stream-reviewer',
        mustContain: ['Reviewer stream: checking the implementer output'],
        mustNotContain: ['Implementer stream: writing deterministic plan implementation'],
      },
    ],
  },
  {
    file: 'long-running-task-with-checkpoints.yaml',
    lineage: 'm46-addition',
    taskId: 'ide-task-checkpoints',
    title: 'Long running checkpoints',
    status: 'completed',
    sessions: ['ide-session-checkpoint-implementation', 'ide-session-checkpoint-supervisor'],
    branches: ['branch-checkpoints'],
    modifiedFiles: ['.ah/checkpoints/task.txt'],
    timelineSnippets: [
      'checkpoint_design_complete',
      'Checkpoint phase 1 complete',
      'Checkpoint phase 2 complete',
      'Checkpoint phase 3 complete',
    ],
    selectedStreamChecks: [
      {
        sessionId: 'ide-session-checkpoint-implementation',
        mustContain: ['Checkpoint phase 1 complete', 'Checkpoint phase 2 complete'],
        mustNotContain: ['Checkpoint phase 3 complete'],
      },
      {
        sessionId: 'ide-session-checkpoint-supervisor',
        mustContain: ['Checkpoint phase 3 complete'],
        mustNotContain: ['Checkpoint phase 1 complete'],
      },
    ],
  },
  {
    file: 'heartbeat-late-response.yaml',
    lineage: 'm46-addition',
    taskId: 'ide-task-heartbeat-late-response',
    title: 'Heartbeat late response',
    status: 'completed',
    sessions: ['ide-session-heartbeat-implementation', 'ide-session-heartbeat-supervisor'],
    branches: ['branch-heartbeat'],
    modifiedFiles: ['.ah/heartbeat/result.txt'],
    timelineSnippets: [
      'heartbeat pending response',
      'Late response arrived after heartbeat',
      'Supervisor verified heartbeat recovery',
    ],
    selectedStreamChecks: [
      {
        sessionId: 'ide-session-heartbeat-implementation',
        mustContain: ['heartbeat pending response', 'Late response arrived after heartbeat'],
        mustNotContain: ['Supervisor verified heartbeat recovery'],
      },
      {
        sessionId: 'ide-session-heartbeat-supervisor',
        mustContain: ['Supervisor verified heartbeat recovery'],
        mustNotContain: ['heartbeat pending response'],
      },
    ],
  },
];

describe('VS Code M46 scenario saturation webview contract', () => {
  it('documents the degraded WDIO runtime scope explicitly', () => {
    expect(vscodeRuntimeCaveat).toContain('degraded');
    expect(vscodeRuntimeCaveat).toContain('WDIO runtime saturation remains blocked');
  });

  it('unit_vscode_m46_scenario_contract_covers_all_editor_scenarios', () => {
    expect(contracts).toHaveLength(11);
    expect(contracts.filter(contract => contract.lineage === 'original-m2')).toHaveLength(8);
    expect(contracts.filter(contract => contract.lineage === 'm46-addition')).toHaveLength(3);

    for (const contract of contracts) {
      const yaml = readFileSync(resolve(scenarioRoot, contract.file), 'utf8');
      expect(yaml).toContain(`id: ${contract.taskId}`);
      expect(yaml).toContain(contract.title);
      for (const snippet of [...contract.timelineSnippets, ...contract.modifiedFiles]) {
        expect(yaml).toContain(snippet);
      }

      const sessions = sessionFixtures(contract);
      const eventsBySession = eventFixtures(contract);
      const groups = webview.buildTaskGroups(sessions);
      const group = groups.find(candidate => candidate.taskId === contract.taskId);
      expect(group?.title).toBe(contract.title);
      expect(group?.sessions.map(session => session.id)).toEqual(contract.sessions);
      expect(
        Array.from(new Set(group?.sessions.map(session => session.branchId).filter(Boolean))),
      ).toEqual(contract.branches);

      const selectedSession = webview.selectedSessionFor(group);
      expect(selectedSession).toBe(contract.sessions[0]);
      expect(
        webview.latestStatusFromEvents(group!.sessions[0]!, eventsBySession.get(selectedSession!)!),
      ).toBe(contract.status);

      const selectedCards = cardsFor(group!.sessions[0]!, eventsBySession.get(selectedSession!)!);
      const selectedText = selectedCards.map(card => card.text).join('\n');
      for (const snippet of contract.timelineSnippets) {
        expect(allText(eventsBySession)).toContain(snippet);
      }
      expect(selectedCards.every(card => card.sessionId === selectedSession)).toBe(true);

      const modifiedFiles = webview
        .modifiedFilesFromEvents(Array.from(eventsBySession.values()).flat())
        .map(file => file.path);
      expect(modifiedFiles).toEqual(contract.modifiedFiles);

      if (contract.routeIndicator !== undefined) {
        expect(
          webview.channelRoutingIndicatorFromEvents(Array.from(eventsBySession.values()).flat()),
        ).toBe(contract.routeIndicator);
      }

      for (const check of contract.selectedStreamChecks ?? []) {
        const session = group!.sessions.find(candidate => candidate.id === check.sessionId);
        expect(session, `missing stream fixture ${check.sessionId}`).toBeDefined();
        const streamText = cardsFor(session!, eventsBySession.get(check.sessionId)!)
          .map(card => card.text)
          .join('\n');
        for (const snippet of check.mustContain) {
          expect(streamText).toContain(snippet);
        }
        for (const snippet of check.mustNotContain) {
          expect(streamText).not.toContain(snippet);
        }
      }

      expect(selectedText.length).toBeGreaterThan(0);
    }
  });
});

function sessionFixtures(contract: ScenarioContract) {
  return contract.sessions.map((sessionId, index) => {
    const branchId = contract.branches[Math.min(index, contract.branches.length - 1)]!;
    return {
      id: sessionId,
      taskId: contract.taskId,
      status: 'queued',
      prompt: index === 0 ? contract.title : `${contract.title} worker ${index}`,
      createdAt: new Date(index * 1000).toISOString(),
      parentSessionIds: index === 0 ? [] : [contract.sessions[0]!],
      labels: {
        'agentHarbor.taskId': contract.taskId,
        'agentHarbor.taskTitle': contract.title,
        'agentHarbor.branchId': branchId,
      },
      agentType: roleName(sessionId),
      agentCount: 1,
      branchId,
    };
  });
}

function eventFixtures(contract: ScenarioContract): Map<string, SessionEvent[]> {
  const events = new Map(contract.sessions.map(sessionId => [sessionId, [] as SessionEvent[]]));
  const rootSession = contract.sessions[0]!;

  for (const snippet of contract.timelineSnippets) {
    events.get(sessionForSnippet(contract, snippet))!.push(logEvent(snippet));
  }
  for (const file of contract.modifiedFiles) {
    events.get(rootSession)!.push({
      type: 'file_edit',
      file_path: file,
      lines_added: 1,
      lines_removed: 0,
      diff_preview: `modified ${file}`,
    } as SessionEvent);
  }
  events.get(rootSession)!.push({ type: 'status', status: contract.status } as SessionEvent);
  return events;
}

function sessionForSnippet(contract: ScenarioContract, snippet: string): string {
  if (contract.file === 'multi-agent-task-stream-switching.yaml') {
    return snippet.includes('Reviewer') || snippet.includes('review notes')
      ? 'ide-session-stream-reviewer'
      : 'ide-session-stream-implementer';
  }
  if (contract.file === 'long-running-task-with-checkpoints.yaml') {
    return snippet.includes('phase 3')
      ? 'ide-session-checkpoint-supervisor'
      : 'ide-session-checkpoint-implementation';
  }
  if (contract.file === 'heartbeat-late-response.yaml') {
    return snippet.includes('Supervisor')
      ? 'ide-session-heartbeat-supervisor'
      : 'ide-session-heartbeat-implementation';
  }
  return contract.sessions[0]!;
}

function logEvent(message: string): SessionEvent {
  return { type: 'log', message } as SessionEvent;
}

function roleName(sessionId: string): string {
  return sessionId.split('-').at(-1) ?? 'agent';
}

function cardsFor(
  session: Parameters<WebviewTestApi['toTimelineCard']>[1],
  events: SessionEvent[],
) {
  return events.flatMap(event => {
    const card = webview.toTimelineCard(event, session);
    return card === null ? [] : [card];
  });
}

function allText(eventsBySession: Map<string, SessionEvent[]>): string {
  return Array.from(eventsBySession.values())
    .flat()
    .map(event => JSON.stringify(event))
    .join('\n');
}
