/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page over a recorded session (`stories/fixtures/recorded/`,
 * specs/WebUI-Testing-Architecture.md WTA-AREQ13): the fixture's real wire
 * events replayed through the stand-in event bus (GUI), its changes sidebar
 * built from the same run's diffs so the sidebar agrees with the feed.
 */

import type { Session, SessionEvent, TaskSessionsResponse } from '@agent-harbor/rest-client';

import { createRecordedBranchFixture } from '../../components/changes-sidebar/changes-mock';
import type { CenterView } from '../../viewmodel/center-view-vm';
import { recordedFileDiffs, type RecordedFixture } from '../fixtures/recorded';
import { LOCAL_CAPABILITIES, type TaskDetailsFixture } from './task-details-mock-services';

/** Epoch milliseconds of an event (the wire's `timestamp`). */
function eventMs(event: SessionEvent | undefined): number {
  const value = (event as { timestamp?: unknown } | undefined)?.timestamp;
  return typeof value === 'number' ? value : 0;
}

/** The first model the run's LLM requests name (the feed's sender), if any. */
function recordedModel(recorded: RecordedFixture): string | undefined {
  for (const event of recorded.wireEvents) {
    if (event.type === 'llm_request' && event.model && event.model !== 'unknown') {
      return event.model;
    }
  }
  return undefined;
}

/**
 * The task page fixture of a recorded session, opening on `centerView`. The
 * event bus replays the wire events and then the run's end (`completed`), as
 * the server's stream of a session that has just finished.
 */
export function recordedTaskDetailsFixture(
  recorded: RecordedFixture,
  centerView: CenterView,
): TaskDetailsFixture {
  const { meta, wireEvents } = recorded;
  const sessionId = meta.sessionId;
  const first = wireEvents[0];
  const last = wireEvents[wireEvents.length - 1];
  const prompt =
    wireEvents.find(
      (event): event is Extract<SessionEvent, { type: 'user_input' }> =>
        event.type === 'user_input',
    )?.content ?? meta.name;
  const startedAt = new Date(eventMs(first)).toISOString();
  const endedAt = new Date(eventMs(last)).toISOString();
  const model = recordedModel(recorded);
  const branch = `fixture/${meta.name}`;
  const session = {
    id: sessionId,
    status: 'running',
    prompt,
    createdAt: startedAt,
    updatedAt: endedAt,
    vcs: { repo_url: `file:///workspace/${meta.name}`, branch },
    runtime: { type: 'local' },
    agent: {
      type: meta.agent,
      version: meta.agentVersion,
      ...(model ? { settings: { model } } : {}),
    },
    workspace: { snapshotProvider: 'agentharborfs', mountPath: `/workspace/${meta.name}` },
    links: {
      self: `/api/v1/sessions/${sessionId}`,
      events: `/api/v1/sessions/${sessionId}/events`,
      logs: `/api/v1/sessions/${sessionId}/logs`,
    },
  } as unknown as Session;
  const fileDiffs = recordedFileDiffs(recorded);
  const ended = {
    type: 'status',
    sessionId,
    status: 'completed',
    ts: endedAt,
  } as unknown as SessionEvent;
  return {
    taskId: sessionId,
    session,
    sessions: {
      task_id: sessionId,
      total: 1,
      sessions: [
        { id: sessionId, role: 'implementation', status: 'running', started_at: startedAt, prompt },
      ],
    } as TaskSessionsResponse,
    events: [...wireEvents, ended],
    fileDiffs,
    centerView,
    capabilities: LOCAL_CAPABILITIES,
    changes: createRecordedBranchFixture({ sessionId, branch, fileDiffs }),
  };
}
