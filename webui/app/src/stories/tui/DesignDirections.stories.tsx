/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Design proposals for the Agent Activity TUI
 * (specs/Design-System/TUI-Activity-Design-Directions.md): three directions,
 * each as HAND-AUTHORED mockups of the claude_code_all_events session at
 * 120x36 (rest, one tool card open, a user turn and the agent's reply), in
 * Catppuccin Mocha (RGB) and the ANSI-16 terminal theme. They are not
 * captures of the TUI. The toolbar's "Terminal palette" repaints the ANSI-16
 * mockups (a dark palette for terminal-dark, a light one for terminal-light).
 * The recorded Claude Code TUI is shown beside them for comparison.
 * `design-directions-contrast.test.ts` checks their contrast.
 */

import { For, Match, Show, Switch, createResource, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { loaders } from 'ah-recording:index';

import { AnsiScreen } from './AnsiScreen';
import { CastPlayer } from './CastPlayer';
import { castFromPtyFrames, compressIdle } from './cast';
import { TERMINAL_PALETTES, type TerminalPaletteId } from './terminal-palettes';

const FRAMES = import.meta.glob('./design/*/*.ansi', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;

const DIRECTIONS = {
  gutter: {
    title: 'A · Gutter',
    summary:
      'Native conventions (a glyph gutter, hanging ⎿ bodies, colour on marks only) with our cards that open in place. The user’s turn is the only band of background. Recommended.',
  },
  feed: {
    title: 'B · Feed',
    summary:
      'The WebUI feed in a terminal: each turn is one surface, the agent’s and the user’s told apart by background alone; tool rows are an aligned table inside the agent’s turn.',
  },
  slabs: {
    title: 'C · Slabs',
    summary:
      'Bolder: a time column, coloured verb pills, an event strip in the title bar and a segmented status bar; the user’s turns are raised slabs.',
  },
} as const;
type Direction = keyof typeof DIRECTIONS;

const SCREENS = [
  { id: 'rest', title: 'At rest: every card closed' },
  { id: 'open', title: 'One tool card open (the edit’s diff)' },
  { id: 'turn', title: 'The agent’s reply and a user turn' },
] as const;

const THEMES = [
  { id: 'catppuccin-mocha', title: 'Catppuccin Mocha (RGB)' },
  { id: 'terminal-dark', title: 'terminal-dark (ANSI-16)' },
  { id: 'terminal-light', title: 'terminal-light (ANSI-16)' },
] as const;

function paletteFor(theme: string, picked: string) {
  const light = theme === 'terminal-light';
  const chosen = TERMINAL_PALETTES[picked as TerminalPaletteId] as
    | (typeof TERMINAL_PALETTES)[TerminalPaletteId]
    | undefined;
  if (chosen && chosen.light === light && theme !== 'catppuccin-mocha') return chosen;
  return light ? TERMINAL_PALETTES['catppuccin-latte'] : TERMINAL_PALETTES['catppuccin-mocha'];
}

/** A mockup's frame, without the file's final line break (which would scroll the screen). */
function frame(direction: string, screen: string, theme: string): string | undefined {
  return FRAMES[`./design/${direction}/${screen}-${theme}.ansi`]?.replace(/\n$/, '');
}

/** The recorded Claude Code TUI at the end of the session, paused. */
function NativeClaude(): JSX.Element {
  const [cast] = createResource(async () => {
    const recording = await loaders['claude_code_all_events']!();
    return compressIdle(castFromPtyFrames(recording.ptyFrames), 2);
  });
  return (
    <figure class="flex flex-col gap-1">
      <figcaption class="text-xs text-muted">
        Claude Code’s own TUI, recorded (not a mockup); drag the timeline
      </figcaption>
      <Switch>
        <Match when={cast.state === 'ready' && cast()}>
          {current => (
            <CastPlayer
              cast={current()}
              palette={TERMINAL_PALETTES['catppuccin-mocha']}
              autoplay={false}
              startAt={Number.MAX_SAFE_INTEGER}
              testId="design-native-claude"
            />
          )}
        </Match>
        <Match when={cast.error as unknown}>
          <p class="text-xs text-status-error">{String(cast.error)}</p>
        </Match>
        <Match when={true}>
          <p class="text-xs text-muted">Loading the recording…</p>
        </Match>
      </Switch>
    </figure>
  );
}

interface DirectionViewProps {
  direction: Direction;
  palette: string;
  native: boolean;
}

function DirectionView(props: DirectionViewProps): JSX.Element {
  const info = () => DIRECTIONS[props.direction];
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="design-direction">
      <h2 class="text-lg font-semibold">{info().title}</h2>
      <p class="mb-1 max-w-4xl text-sm text-secondary">{info().summary}</p>
      <p class="mb-4 max-w-4xl text-xs text-muted" data-testid="design-caption">
        Hand-authored mockups of the claude_code_all_events session, 120×36: design proposals, not
        captures of the TUI. The terminal palette picker repaints the ANSI-16 ones.
      </p>
      <For each={SCREENS}>
        {screen => (
          <section class="mb-8">
            <h3 class="mb-2 text-sm font-semibold">{screen.title}</h3>
            <div class="flex flex-wrap items-start gap-6">
              <For each={THEMES}>
                {theme => (
                  <Show when={frame(props.direction, screen.id, theme.id)}>
                    {ansi => (
                      <figure class="flex flex-col gap-1">
                        <figcaption class="text-xs text-muted">{theme.title} · mockup</figcaption>
                        <AnsiScreen
                          ansi={ansi()}
                          cols={120}
                          rows={36}
                          palette={paletteFor(theme.id, props.palette)}
                          testId={`design-${props.direction}-${screen.id}-${theme.id}`}
                        />
                      </figure>
                    )}
                  </Show>
                )}
              </For>
              <Show when={props.native && screen.id === 'turn'}>
                <NativeClaude />
              </Show>
            </div>
          </section>
        )}
      </For>
    </div>
  );
}

interface DesignStoryArgs {
  direction: Direction;
  native: boolean;
}

const meta = {
  title: 'TUI/Design Directions',
  parameters: { layout: 'fullscreen' },
  args: { direction: 'gutter', native: true },
  argTypes: {
    direction: { table: { disable: true } },
    native: {
      name: 'Native Claude Code beside the reply',
      description: 'Show the recorded Claude Code TUI next to the reply mockups',
      control: { type: 'boolean' },
    },
  },
  render: (args, context) => (
    <DirectionView
      direction={args.direction}
      palette={String(context.globals['terminalPalette'] ?? 'auto')}
      native={args.native}
    />
  ),
} satisfies Meta<DesignStoryArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

/** A · Gutter: native conventions with collapsible cards (recommended). */
export const Gutter: Story = { args: { direction: 'gutter' } };

/** B · Feed: the WebUI feed's surfaces, one per turn. */
export const Feed: Story = { args: { direction: 'feed' } };

/** C · Slabs: pills, a time column and an event strip. */
export const Slabs: Story = { args: { direction: 'slabs' } };
