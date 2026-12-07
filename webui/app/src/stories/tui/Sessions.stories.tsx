/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Every recordable scenario played back over time (WTA-AREQ16), one story per
 * scenario file. The toolbar's "UI" picks what plays: the agent's own TUI
 * (interactive or not) or the Agent Harbor TUI driving the same session;
 * "Palette" the terminal palette, "TUI theme" and "Card style" the Agent
 * Harbor TUI's look. `sessions-stories.test.ts` fails when a recordable
 * scenario has no story here.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { TerminalSessionView } from './TerminalSessionView';

interface SessionStoryArgs {
  scenario: string;
}

const meta = {
  title: 'TUI/Sessions',
  parameters: { layout: 'fullscreen' },
  argTypes: { scenario: { table: { disable: true } } },
  render: (args, context) => (
    <TerminalSessionView
      scenario={args.scenario}
      ui={String(context.globals['tuiUi'] ?? 'native')}
      theme={String(context.globals['tuiTheme'] ?? 'catppuccin-mocha')}
      palette={String(context.globals['terminalPalette'] ?? 'auto')}
    />
  ),
} satisfies Meta<SessionStoryArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Claude Code: every event type of the session format. */
export const ClaudeCodeAllEvents: Story = { args: { scenario: 'claude_code_all_events' } };

/** Codex CLI: every event type of the session format. */
export const CodexAllEvents: Story = { args: { scenario: 'codex_all_events' } };

/** Claude Code: the WebUI feed's coverage scenario. */
export const WebuiFeedCoverage: Story = { args: { scenario: 'webui_feed_coverage' } };

/** Claude Code: the WebUI feed's runs scenario. */
export const WebuiFeedRuns: Story = { args: { scenario: 'webui_feed_runs' } };
