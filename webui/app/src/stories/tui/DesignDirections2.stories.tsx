/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The second round of design proposals for the Agent Activity TUI
 * (specs/Design-System/TUI-Activity-Design-Directions.md §8–§12): three
 * directions as HAND-AUTHORED casts of the claude_code_all_events session at
 * 120x40, written by `design/generate.py`, played over time: the prompt typed,
 * thinking, tools running and failing, a sub-agent in the background, the
 * reply streaming, then a card opened and closed with the keyboard. Beside each
 * plays the native agent it draws from (TUI/Native Agents has them all).
 *
 * "Variant" picks the colours: a terminal palette with truecolor roles derived
 * from it (as the TUI would after asking the terminal for its colours), or the
 * 16-colour fallback (`ansi-dark` / `ansi-light`), which the toolbar's
 * "Terminal palette" repaints. "Motion" plays the ui.motion = reduced cast
 * (written for Catppuccin Mocha and ansi-dark).
 * `design-directions-2.test.ts` checks the casts' settled frames for contrast.
 */

import { Match, Show, Switch, createResource, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { CastPlayer } from './CastPlayer';
import { designCastUrl, loadCastFile } from './cast-files';
import { NativeCast } from './NativeCast';
import { TERMINAL_PALETTES, type TerminalPaletteId } from './terminal-palettes';

const DIRECTIONS = {
  tide: {
    title: 'D · Tide',
    native: 'opencode',
    summary:
      'Surfaces, not lines: the page, raised sheets with half-row soft edges (the user’s turns and the composer) and a sunken well for opened details. Prose has no mark; each tool is one quiet row with a kind glyph; a comet scanner runs in the status row while the agent works.',
  },
  ribbon: {
    title: 'E · Ribbon',
    native: 'crush',
    summary:
      'Identity through gradient: every turn opens with a ribbon whose trail fades from the agent’s colours into the page and glints while the turn is live. Tools are soft tinted chips in an aligned stack; a running chip decodes its label, then breathes. Inline code gets chips too.',
  },
  dock: {
    title: 'F · Dock',
    native: 'grok',
    summary:
      'Now and then: what runs now lives in a raised dock above the composer (a shimmering label, its clock, the tail of its output); when it finishes it lands in the transcript with a flash. A score strip draws the whole turn over time, coloured by activity.',
  },
} as const;
type Direction = keyof typeof DIRECTIONS;

const VARIANTS = [
  'catppuccin-mocha',
  'catppuccin-latte',
  'solarized-dark',
  'solarized-light',
  'xterm',
  'ansi-dark',
  'ansi-light',
] as const;
type Variant = (typeof VARIANTS)[number];

function paletteFor(variant: Variant, picked: string) {
  if (variant !== 'ansi-dark' && variant !== 'ansi-light') return TERMINAL_PALETTES[variant];
  const light = variant === 'ansi-light';
  const chosen = TERMINAL_PALETTES[picked as TerminalPaletteId] as
    | (typeof TERMINAL_PALETTES)[TerminalPaletteId]
    | undefined;
  if (chosen && chosen.light === light) return chosen;
  return light ? TERMINAL_PALETTES['catppuccin-latte'] : TERMINAL_PALETTES['catppuccin-mocha'];
}

interface DirectionCastProps {
  direction: Direction;
  variant: Variant;
  reduced: boolean;
  palette: string;
}

function DirectionCast(props: DirectionCastProps): JSX.Element {
  const file = () => {
    const reduced = `${props.variant}-reduced`;
    if (props.reduced && designCastUrl(props.direction, reduced)) return reduced;
    return props.variant;
  };
  const [cast] = createResource(
    () => [props.direction, file()] as const,
    async ([direction, name]) => {
      const url = designCastUrl(direction, name);
      if (!url) throw new Error(`no cast design/${direction}/${name}.cast.gz`);
      return loadCastFile(url);
    },
  );
  return (
    <figure class="flex flex-col gap-1">
      <figcaption class="text-xs text-muted">
        {DIRECTIONS[props.direction].title} · {file()} · hand-authored cast, not a capture
        <Show when={props.reduced && file() === props.variant}>
          {' '}
          (no reduced-motion cast for this variant: full motion)
        </Show>
      </figcaption>
      <Switch>
        <Match when={cast.state === 'ready' && cast()}>
          {current => (
            <CastPlayer
              cast={current()}
              palette={paletteFor(props.variant, props.palette)}
              testId={`design2-${props.direction}`}
            />
          )}
        </Match>
        <Match when={cast.error as unknown}>
          <p class="text-xs text-status-error">{String(cast.error)}</p>
        </Match>
        <Match when={true}>
          <p class="text-xs text-muted">Loading the cast…</p>
        </Match>
      </Switch>
    </figure>
  );
}

interface Design2Args {
  direction: Direction;
  variant: Variant;
  motion: 'full' | 'reduced';
  native: boolean;
}

function DirectionView(props: Design2Args & { palette: string }): JSX.Element {
  const info = () => DIRECTIONS[props.direction];
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="design-direction-2">
      <h2 class="text-lg font-semibold">{info().title}</h2>
      <p class="mb-4 max-w-4xl text-sm text-secondary">{info().summary}</p>
      <div class="flex flex-wrap items-start gap-6">
        <DirectionCast
          direction={props.direction}
          variant={props.variant}
          reduced={props.motion === 'reduced'}
          palette={props.palette}
        />
        <Show when={props.native}>
          <NativeCast agent={info().native} idle={false} palette={props.palette} />
        </Show>
      </div>
    </div>
  );
}

const meta = {
  title: 'TUI/Design Directions 2',
  parameters: { layout: 'fullscreen' },
  args: { direction: 'tide', variant: 'catppuccin-mocha', motion: 'full', native: true },
  argTypes: {
    direction: { table: { disable: true } },
    variant: {
      name: 'Variant',
      description:
        'Truecolor roles derived from a terminal palette, or the 16-colour fallback (repainted by the toolbar palette)',
      control: { type: 'select' },
      options: [...VARIANTS],
    },
    motion: {
      name: 'Motion',
      description: 'ui.motion: full, or reduced (static marks, no sweeps or fades)',
      control: { type: 'inline-radio' },
      options: ['full', 'reduced'],
    },
    native: {
      name: 'Native agent beside it',
      description: 'Play the recorded native TUI the direction draws from',
      control: { type: 'boolean' },
    },
  },
  render: (args, context) => (
    <DirectionView {...args} palette={String(context.globals['terminalPalette'] ?? 'auto')} />
  ),
} satisfies Meta<Design2Args>;

export default meta;
type Story = StoryObj<typeof meta>;

/** D · Tide: surfaces with soft edges (beside opencode). */
export const Tide: Story = { args: { direction: 'tide' } };

/** E · Ribbon: gradient ribbons and tool chips (beside crush). */
export const Ribbon: Story = { args: { direction: 'ribbon' } };

/** F · Dock: a live dock and a score strip (beside grok). Recommended. */
export const Dock: Story = { args: { direction: 'dock' } };
