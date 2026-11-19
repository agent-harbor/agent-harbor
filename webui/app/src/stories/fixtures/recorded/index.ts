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

/** The scenario every story of a page with the GUI/TUI/RAW LLM switch serves unless it picks another. */
export const DEFAULT_RECORDING = CODEX_ALL_EVENTS;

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
