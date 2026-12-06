/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The TUI's Agent Activity view, captured from the real `ah` viewer replaying
 * a recorded session under the default key script (WTA-AREQ15;
 * specs/Agent-Activity-TUI-PRD.md AAT-AREQ1, AAT-AREQ2). Each story is one
 * step of the script. The toolbar's "TUI theme" picks the theme the view is
 * captured in, "Card style" the card style (AAT-AREQ3: bands or outlined),
 * "Palette" the terminal palette it is shown with; the Scenario
 * control picks the recording.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { scenarios } from 'ah-tui-capture:index';

import { TuiCaptureView } from './TuiCaptureView';

interface TuiStoryArgs {
  scenario: string;
  step: string;
}

/** The session-format parity scenario that shows every event type of Claude Code. */
const DEFAULT_SCENARIO = 'claude_code_all_events';

const meta = {
  title: 'TUI/Agent Activity',
  parameters: { layout: 'fullscreen' },
  args: { scenario: DEFAULT_SCENARIO, step: 'rest' },
  argTypes: {
    scenario: {
      name: 'Scenario',
      description:
        'The recorded scenario the viewer replays (claude_code_all_events and codex_all_events show every event type).',
      control: { type: 'select' },
      options: scenarios,
    },
    step: { table: { disable: true } },
  },
  render: (args, context) => (
    <TuiCaptureView
      scenario={args.scenario}
      cardStyle={String(context.globals['tuiCardStyle'] ?? 'bands')}
      theme={String(context.globals['tuiTheme'] ?? 'catppuccin-mocha')}
      palette={String(context.globals['terminalPalette'] ?? 'auto')}
      script="default"
      step={args.step}
    />
  ),
} satisfies Meta<TuiStoryArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The default style, every card at rest (AAT-AREQ2). */
export const Rest: Story = { args: { step: 'rest' } };

/** One card of each kind with a body opened in place. */
export const OpenOne: Story = { args: { step: 'open-one' } };

/** The Full style: every detail shown at once (AFP-AREQ4). */
export const Full: Story = { args: { step: 'full' } };

/** Scrolled to the first card. */
export const Top: Story = { args: { step: 'top' } };

/** Codex CLI's session at rest. */
export const CodexRest: Story = { args: { scenario: 'codex_all_events', step: 'rest' } };
