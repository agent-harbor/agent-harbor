/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shape of a recorded session as `ah-recording:<scenario>` serves it
 * (vite/ah-recording-plugin.ts; README.md in this directory).
 */

import type { RecordedKeyframes } from '@agent-harbor/webui-shared/lib/terminal-keyframes';
import type {
  LlmTrafficExchangeDetail,
  LlmTrafficList,
  SessionEvent,
} from '@agent-harbor/rest-client';

/** `meta.json`: what was recorded, from which scenario, with which agent. */
export interface RecordedFixtureMeta {
  name: string;
  sessionId: string;
  /** The scenario file the run played, relative to the repository root. */
  scenario: string;
  agent: string;
  agentVersion: string;
  /**
   * The model the scenario's mock LLM served (the requests' `model`); absent
   * in a recording made before the exporter wrote it.
   */
  model?: string;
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
  /** The terminal's keyframes over `ptyFrames` (TDP-AREQ7), built when it was recorded. */
  keyframes: RecordedKeyframes;
}

/** A scenario the recorder can play (`ah-recording:index`). */
export interface RecordableScenario {
  name: string;
  /** The recorder's agent: `codex` or `claude`. */
  agent: string;
  /** The scenario file, relative to the repository root. */
  scenario: string;
  /** Whether its recording is in the cache already (it loads at once). */
  recorded: boolean;
}
