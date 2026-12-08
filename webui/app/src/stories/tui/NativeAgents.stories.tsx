/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The coding agents' own TUIs, recorded (specs/Design-System/TUI-Native-Agent-Study.md):
 * one story per asciicast, the full scenario session and an idle cast (the
 * welcome screen, a prompt typed slowly, the first reply streaming in). They
 * are the reference the TUI/Design Directions 2 casts are compared with. Long
 * pauses in the full sessions are cut to 3 s; the toolbar's "Terminal palette"
 * repaints what an agent drew with ANSI colours (truecolor stays as recorded).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { NativeCast } from './NativeCast';

interface NativeStoryArgs {
  agent: string;
  idle: boolean;
}

const meta = {
  title: 'TUI/Native Agents',
  parameters: { layout: 'fullscreen' },
  argTypes: { agent: { table: { disable: true } }, idle: { table: { disable: true } } },
  render: (args, context) => (
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="native-agent">
      <NativeCast
        agent={args.agent}
        idle={args.idle}
        palette={String(context.globals['terminalPalette'] ?? 'catppuccin-mocha')}
      />
    </div>
  ),
} satisfies Meta<NativeStoryArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

const full = (agent: string): Story => ({ args: { agent, idle: false } });
const idle = (agent: string): Story => ({ args: { agent, idle: true } });

export const Grok: Story = full('grok');
export const GrokIdle: Story = idle('grok');
export const Opencode: Story = full('opencode');
export const OpencodeIdle: Story = idle('opencode');
export const Crush: Story = full('crush');
export const CrushIdle: Story = idle('crush');
export const Claude: Story = full('claude');
export const ClaudeIdle: Story = idle('claude');
export const Codex: Story = full('codex');
export const CodexIdle: Story = idle('codex');
export const Copilot: Story = full('copilot');
export const CopilotIdle: Story = idle('copilot');
export const Gemini: Story = full('gemini');
export const GeminiIdle: Story = idle('gemini');
export const Goose: Story = full('goose');
export const GooseIdle: Story = idle('goose');
export const Cursor: Story = full('cursor');
export const CursorIdle: Story = idle('cursor');
export const Qwen: Story = full('qwen');
export const QwenIdle: Story = idle('qwen');
export const Minimax: Story = full('minimax');
export const MinimaxIdle: Story = idle('minimax');
export const Amp: Story = full('amp');
export const AmpIdle: Story = idle('amp');

// Agents without an Agent Harbor adapter, recorded through the scenario proxy
// by a generic PTY driver with a placeholder key and no account.
export const Pi: Story = full('pi');
export const PiIdle: Story = idle('pi');
export const Kimi: Story = full('kimi');
export const KimiIdle: Story = idle('kimi');
export const Muse: Story = full('muse');
export const MuseIdle: Story = idle('muse');
export const Codebuddy: Story = full('codebuddy');
export const CodebuddyIdle: Story = idle('codebuddy');
export const Kilo: Story = full('kilo');
export const KiloIdle: Story = idle('kilo');
export const Cline: Story = full('cline');
export const ClineIdle: Story = idle('cline');
export const Omp: Story = full('omp');
export const OmpIdle: Story = idle('omp');
export const Maki: Story = full('maki');
export const MakiIdle: Story = idle('maki');
export const Forge: Story = full('forge');
export const ForgeIdle: Story = idle('forge');
export const Jcode: Story = full('jcode');
export const JcodeIdle: Story = idle('jcode');
export const Nanocoder: Story = full('nanocoder');
export const NanocoderIdle: Story = idle('nanocoder');
export const Reasonix: Story = full('reasonix');
export const ReasonixIdle: Story = idle('reasonix');
export const Aider: Story = full('aider');
export const AiderIdle: Story = idle('aider');
export const Vibe: Story = full('vibe');
export const VibeIdle: Story = idle('vibe');
export const CommandCode: Story = full('command-code');
export const CommandCodeIdle: Story = idle('command-code');
export const Junie: Story = full('junie');
export const JunieIdle: Story = idle('junie');
export const Letta: Story = full('letta');
export const LettaIdle: Story = idle('letta');
export const EveryCode: Story = full('every-code');
export const EveryCodeIdle: Story = idle('every-code');
