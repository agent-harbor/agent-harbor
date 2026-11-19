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
 * the server's stream of a session that has just finished. The TUI and RAW
 * LLM views open on the run once it has ended, its terminal replayed from
 * `/pty`, its LLM traffic read from the recording.
 */
export function recordedTaskDetailsFixture(
  recorded: RecordedFixture,
  centerView: CenterView,
): TaskDetailsFixture {
  return centerView !== 'activity'
    ? endedRecordedFixture(recorded, centerView)
    : liveRecordedFixture(recorded, centerView);
}

/**
 * The run as a session that has ended: the page reads its events from the
 * session record (`recent_events`) and plays its terminal from `/pty`, the
 * recorded frames replayed at their own pace (capped).
 */
function endedRecordedFixture(
  recorded: RecordedFixture,
  centerView: CenterView,
): TaskDetailsFixture {
  const live = liveRecordedFixture(recorded, centerView);
  const sessionId = recorded.meta.sessionId;
  return {
    ...live,
    session: {
      ...live.session,
      status: 'completed',
      recent_events: recorded.wireEvents,
    } as unknown as Session,
    sessions: {
      ...live.sessions,
      sessions: live.sessions.sessions.map(session =>
        session.id === sessionId ? { ...session, status: 'completed' } : session,
      ),
    } as TaskSessionsResponse,
    events: [],
    ptyFrames: recorded.ptyFrames,
    terminalLines: recordedTerminalLines(recorded),
  };
}

/** The recording's text, without its escape sequences (the TUI view's .txt download). */
function recordedTerminalLines(recorded: RecordedFixture): string[] {
  const text = recorded.ptyFrames
    .map(frame => (frame.type === 'terminal' ? new TextDecoder().decode(base64(frame.data)) : ''))
    .join('');
  return (
    text
      // eslint-disable-next-line no-control-regex -- the recording's escape sequences
      .replace(/\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1b[()][0-9A-B]/g, '')
      .split(/\r?\n/)
      .map(line => line.replace(/\r/g, ''))
  );
}

function base64(data: string): Uint8Array {
  return Uint8Array.from(atob(data), c => c.charCodeAt(0));
}

/** The run as it happens: the event bus replays its wire events, then its end. */
function liveRecordedFixture(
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
    llmTraffic: { list: recorded.trafficList, exchanges: recorded.trafficExchanges },
  };
}
