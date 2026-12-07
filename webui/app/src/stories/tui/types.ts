/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A capture of the TUI's own view (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ15), as `scripts/capture-tui-stories.sh` writes it and the
 * `ah-tui-capture` plugin (vite/ah-tui-capture-plugin.ts) serves it.
 */

/** The TUI themes a capture can name (specs/TUI-Color-Theme.md TCT-AREQ1). */
export const TUI_THEMES = [
  'catppuccin-mocha',
  'solarized-dark',
  'solarized-light',
  'high-contrast',
  'terminal-dark',
  'terminal-light',
] as const;
export type TuiTheme = (typeof TUI_THEMES)[number];

/** The Agent Activity card styles (specs/Agent-Activity-TUI-PRD.md AAT-AREQ3). */
export const TUI_CARD_STYLES = ['bands', 'outlined'] as const;
export type TuiCardStyle = (typeof TUI_CARD_STYLES)[number];

/** Which capture: a scenario's recording in a card style and theme, under a key script. */
export interface TuiCaptureRef {
  scenario: string;
  style: string;
  theme: string;
  script: string;
}

/** One step of a capture: its keys and its screen. */
export interface TuiCaptureStep {
  name: string;
  keys: string[];
  /** The screen as ANSI: rows joined by `\n`, SGR colours and attributes only. */
  ansi: string;
  /** The screen as plain text, rows joined by `\n`. */
  text: string;
}

export interface TuiCapture {
  theme: string;
  /** The card style it was drawn in (AAT-AREQ3). */
  cardStyle?: string;
  ui: string;
  cols: number;
  rows: number;
  /** `ah --version` of the binary that drew it. */
  ah: string;
  steps: TuiCaptureStep[];
}
