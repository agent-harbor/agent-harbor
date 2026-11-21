/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The recorded sessions (README.md in this directory): one real run of a
 * scenario each, in the three shapes the task page's centre column reads: the
 * wire events (GUI), the PTY frames (TUI) and the LLM traffic (RAW LLM). They
 * are not committed: `ah-recording:<scenario>` (vite/ah-recording-plugin.ts)
 * records each once and serves it from the cache.
 */

import codexAllEvents from 'ah-recording:codex_all_events';
import claudeCodeAllEvents from 'ah-recording:claude_code_all_events';
import webuiFeedCoverage from 'ah-recording:webui_feed_coverage';
import webuiFeedRuns from 'ah-recording:webui_feed_runs';

import type { Agent, SessionEvent } from '@agent-harbor/rest-client';

import type { RecordedFixture } from './types';

export type {
  RecordableScenario,
  RecordedFixture,
  RecordedFixtureMeta,
  RecordedPtyFrame,
} from './types';

/** Codex CLI: the rich terminal transcript, sub-agents, 19 LLM exchanges. The stories' default. */
export const CODEX_ALL_EVENTS: RecordedFixture = codexAllEvents;

/** Claude Code: reads, a write, an edit, failed tools, a sub-agent. */
export const CLAUDE_CODE_ALL_EVENTS: RecordedFixture = claudeCodeAllEvents;

/** The feed's card kinds the parity scenarios leave out: a new file, a deleted file, a failure. */
export const WEBUI_FEED_COVERAGE: RecordedFixture = webuiFeedCoverage;

/** The feed's coalescing rules: a long run of reads, a failure inside a run of commands. */
export const WEBUI_FEED_RUNS: RecordedFixture = webuiFeedRuns;

/** The scenario every story of a page with the GUI/TUI/RAW LLM switch serves unless it picks another. */
export const DEFAULT_RECORDING = CODEX_ALL_EVENTS;

export const RECORDED_FIXTURES: readonly RecordedFixture[] = [
  CODEX_ALL_EVENTS,
  CLAUDE_CODE_ALL_EVENTS,
  WEBUI_FEED_COVERAGE,
  WEBUI_FEED_RUNS,
];

/**
 * Each modified file's unified diff, by workspace-relative path, from the
 * feed's `file_edit` events: what the changes sidebar shows, so it agrees with
 * the feed.
 */
export function recordedFileDiffs(recorded: RecordedFixture): Record<string, string> {
  const diffs: Record<string, string> = {};
  for (const event of recorded.feedEvents) {
    if (event.type !== 'file_edit') continue;
    diffs[event.file_path] = event.diff_preview ?? '';
  }
  return diffs;
}

/** The agent type of each recorder agent (`meta.agent`). */
const AGENT_TYPES: Record<string, string> = { claude: 'claude-code', codex: 'codex' };

/**
 * The model the run's LLM served: `meta.model`, else the first the LLM
 * traffic or the wire's requests name (`unknown` is none).
 */
export function recordedModel(recorded: RecordedFixture): string | undefined {
  const named = (model: unknown): model is string =>
    typeof model === 'string' && model.trim() !== '' && model !== 'unknown';
  if (named(recorded.meta.model)) return recorded.meta.model;
  const fromTraffic = recorded.trafficList.exchanges.find(x => x.inference && named(x.model));
  if (fromTraffic?.model) return fromTraffic.model;
  for (const event of recorded.wireEvents) {
    if (event.type === 'llm_request' && named(event.model)) return event.model;
  }
  return undefined;
}

/**
 * The session's agent as the recording says it: the recorder's agent, its
 * version and the model the scenario served. No fixture default.
 */
export function recordedAgent(recorded: RecordedFixture): Agent {
  const model = recordedModel(recorded);
  return {
    type: AGENT_TYPES[recorded.meta.agent] ?? recorded.meta.agent,
    version: recorded.meta.agentVersion,
    ...(model ? { settings: { model } } : {}),
  };
}

/** The recording's text, without its escape sequences (the TUI view's .txt download). */
export function recordedTerminalLines(recorded: RecordedFixture): string[] {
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

/** Epoch milliseconds of a wire (`timestamp`) or feed (`ts`) event. */
function eventTime(event: SessionEvent): number {
  const { timestamp, ts } = event as { timestamp?: unknown; ts?: unknown };
  if (typeof timestamp === 'number') return timestamp;
  return typeof ts === 'string' ? Date.parse(ts) : 0;
}

/**
 * The run's wire events with its file edits (`file_edit` and `diff`, from the
 * normalized feed) in time order: what a session the daemon manages streams,
 * so the modified-files list (the Code category) has the run's files.
 */
export function recordedEventsWithFileEdits(recorded: RecordedFixture): SessionEvent[] {
  const edits = recorded.feedEvents.filter(
    event => event.type === 'file_edit' || event.type === 'diff',
  );
  return [...recorded.wireEvents, ...edits]
    .map((event, order) => ({ event, order, at: eventTime(event) }))
    .sort((a, b) => a.at - b.at || a.order - b.order)
    .map(({ event }) => event);
}
