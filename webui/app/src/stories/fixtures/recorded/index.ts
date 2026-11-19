/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The recorded session fixtures (README.md in this directory): one real run of
 * a scenario per directory, in the three shapes the task page's centre column
 * reads: the wire events (GUI), the PTY frames (TUI) and the LLM traffic
 * (RAW LLM). Imported statically, so Vite inlines them.
 */

import type {
  LlmTrafficExchangeDetail,
  LlmTrafficList,
  SessionEvent,
} from '@agent-harbor/rest-client';

import codexMeta from './codex_all_events/meta.json';
import codexWire from './codex_all_events/events.wire.json';
import codexFeed from './codex_all_events/events.feed.json';
import codexPty from './codex_all_events/pty-sse.json';
import codexTrafficList from './codex_all_events/llm-traffic.list.json';
import codexTrafficExchanges from './codex_all_events/llm-traffic.exchanges.json';
import claudeMeta from './claude_code_all_events/meta.json';
import claudeWire from './claude_code_all_events/events.wire.json';
import claudeFeed from './claude_code_all_events/events.feed.json';
import claudePty from './claude_code_all_events/pty-sse.json';
import claudeTrafficList from './claude_code_all_events/llm-traffic.list.json';
import claudeTrafficExchanges from './claude_code_all_events/llm-traffic.exchanges.json';
import coverageMeta from './webui_feed_coverage/meta.json';
import coverageWire from './webui_feed_coverage/events.wire.json';
import coverageFeed from './webui_feed_coverage/events.feed.json';
import coveragePty from './webui_feed_coverage/pty-sse.json';
import coverageTrafficList from './webui_feed_coverage/llm-traffic.list.json';
import coverageTrafficExchanges from './webui_feed_coverage/llm-traffic.exchanges.json';

/** `meta.json`: what was recorded, from which scenario, with which agent. */
export interface RecordedFixtureMeta {
  name: string;
  sessionId: string;
  /** The scenario file the run played, relative to the repository root. */
  scenario: string;
  agent: string;
  agentVersion: string;
  fileEdits: string[];
}

/** One frame of `GET /api/v1/sessions/{id}/pty` (the `data` of an `event: pty`). */
export type RecordedPtyFrame =
  | { type: 'terminal'; encoding: 'base64'; data: string; timestamp: number }
  | { type: 'terminal_resize'; cols: number; rows: number; timestamp: number };

/** One recorded session in every shape the centre column reads. */
export interface RecordedFixture {
  meta: RecordedFixtureMeta;
  /** The server's events (`GET …/events`), as the GUI view receives them. */
  wireEvents: SessionEvent[];
  /** The same session in the normalized `SessionEvent` types (`file_edit`, `diff`, …). */
  feedEvents: SessionEvent[];
  /** The terminal recording's frames (TUI). */
  ptyFrames: RecordedPtyFrame[];
  /** `GET …/llm-traffic` (RAW LLM). */
  trafficList: LlmTrafficList;
  /** `GET …/llm-traffic/exchanges/{id}`, by exchange id (RAW LLM). */
  trafficExchanges: Record<string, LlmTrafficExchangeDetail>;
}

function fixture(parts: {
  meta: unknown;
  wire: unknown;
  feed: unknown;
  pty: unknown;
  trafficList: unknown;
  trafficExchanges: unknown;
}): RecordedFixture {
  return {
    meta: parts.meta as RecordedFixtureMeta,
    wireEvents: parts.wire as SessionEvent[],
    feedEvents: parts.feed as SessionEvent[],
    ptyFrames: parts.pty as RecordedPtyFrame[],
    trafficList: parts.trafficList as LlmTrafficList,
    trafficExchanges: parts.trafficExchanges as Record<string, LlmTrafficExchangeDetail>,
  };
}

/** Codex CLI: the rich terminal transcript, sub-agents, 19 LLM exchanges. */
export const CODEX_ALL_EVENTS = fixture({
  meta: codexMeta,
  wire: codexWire,
  feed: codexFeed,
  pty: codexPty,
  trafficList: codexTrafficList,
  trafficExchanges: codexTrafficExchanges,
});

/** Claude Code: reads, a write, an edit, failed tools, a sub-agent. */
export const CLAUDE_CODE_ALL_EVENTS = fixture({
  meta: claudeMeta,
  wire: claudeWire,
  feed: claudeFeed,
  pty: claudePty,
  trafficList: claudeTrafficList,
  trafficExchanges: claudeTrafficExchanges,
});

/** The feed's card kinds the parity scenarios leave out: a new file, a deleted file, a failure. */
export const WEBUI_FEED_COVERAGE = fixture({
  meta: coverageMeta,
  wire: coverageWire,
  feed: coverageFeed,
  pty: coveragePty,
  trafficList: coverageTrafficList,
  trafficExchanges: coverageTrafficExchanges,
});

export const RECORDED_FIXTURES: readonly RecordedFixture[] = [
  CODEX_ALL_EVENTS,
  CLAUDE_CODE_ALL_EVENTS,
  WEBUI_FEED_COVERAGE,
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
