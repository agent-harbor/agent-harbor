/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Round 3 of the Agent Activity TUI design (specs/Design-System/TUI-Activity-Design-Directions.md
 * §16–§21): Agent Harbor's own indicators (the lamp's light characteristics,
 * the knot, the kind marks, the waterline, the tide strip, hulls) in the GUI
 * themes' true colour, in two versions of the TUI, as HAND-AUTHORED casts of
 * the webui_feed_coverage session (design/generate3.py):
 *
 * - Nested: inside tmux, zellij or a terminal split, the session alone; a
 *   clicked path opens in the Context Sidebar.
 * - Multiplexer: Agent Harbor owns the screen (ah-mux-ah) and replicates the
 *   WebUI's task details page; 160x48 and 120x40.
 *
 * "Compare with" plays a native agent's recording, or embeds the WebUI's task
 * details story of the same session (Pages/TaskDetails, Recorded Feed
 * Coverage GUI). The Glyphs story lists the vocabulary with its fallbacks.
 */

import { For, Match, Show, Switch, createResource, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { CastPlayer } from './CastPlayer';
import { parseAsciicast } from './cast';
import { castText, designCastUrl } from './cast-files';
import { NativeCast } from './NativeCast';
import {
  TERMINAL_PALETTES,
  type TerminalPalette,
  type TerminalPaletteId,
} from './terminal-palettes';

const VERSIONS = {
  nested: {
    title: '(a) Nested',
    summary:
      'Inside another multiplexer the screen is the session: a title bar with its lamp and clock, the tide strip, the feed (bubbles, quiet prose, work strips as hulls), the live area, the Instructions Card whose composer grows upwards, and the session viewer’s status bar. A clicked path opens in the Context Sidebar (F2).',
  },
  'mux-160x48': {
    title: '(b) Native multiplexer · 160x48',
    summary:
      'Agent Harbor owns the screen and draws the WebUI’s task details page: top bar (crumbs, title, the state lamp and deliverables, priority, agents, search), the tide strip on its edge, the sessions sidebar where every lamp flashes its own state, the feed with the live area and the Instructions Card, the Changes sidebar (tabs, changed files, the opened diff) and the status bar.',
  },
  'mux-120x40': {
    title: '(b) Native multiplexer · 120x40',
    summary:
      'The same page at 120 columns: the sessions sidebar folds to a rail of lamps, the card drops its chips in the WebUI’s order.',
  },
} as const;
type Version = keyof typeof VERSIONS;

const THEMES = ['graphite', 'nocturne', 'solar-light', 'light', 'ansi-dark', 'ansi-light'] as const;
type Theme = (typeof THEMES)[number];
const THEME_NAMES: Record<Theme, string> = {
  graphite: 'Graphite',
  nocturne: 'Nocturne',
  'solar-light': 'Solar Light',
  light: 'Figma Clean',
  'ansi-dark': 'Terminal palette (dark)',
  'ansi-light': 'Terminal palette (light)',
};

const WEBUI_STORY = 'pages-taskdetails--recorded-feed-coverage-gui';

/** The glyph table generate3.py writes from design/harbor.py's VOCABULARY. */
const vocabulary = Object.values(
  import.meta.glob('./design/vocabulary.json', { import: 'default', eager: true }),
)[0] as GlyphEntry[];

function castFile(version: Version, theme: Theme, reduced: boolean): { dir: string; name: string } {
  const dir = version === 'nested' ? 'nested' : 'mux';
  const size = version === 'nested' ? '' : version === 'mux-160x48' ? '-160x48' : '-120x40';
  const base = `${theme}${size}`;
  const wanted = reduced ? `${base}-reduced` : base;
  if (designCastUrl(dir, wanted)) return { dir, name: wanted };
  if (designCastUrl(dir, base)) return { dir, name: base };
  return { dir, name: `graphite${size}` };
}

/** The palette the cast is drawn with: its own theme colours, or the toolbar's terminal palette. */
function paletteFor(theme: Theme, picked: string, header: { theme?: { fg: string; bg: string } }) {
  const light = theme === 'ansi-light';
  const chosen = TERMINAL_PALETTES[picked as TerminalPaletteId] as TerminalPalette | undefined;
  const base =
    chosen && chosen.light === light
      ? chosen
      : light
        ? TERMINAL_PALETTES['catppuccin-latte']
        : TERMINAL_PALETTES['catppuccin-mocha'];
  if (!header.theme) return base;
  return { ...base, background: header.theme.bg, foreground: header.theme.fg };
}

interface Design3Args {
  version: Version;
  theme: Theme;
  motion: 'full' | 'reduced';
  compare: 'webui' | 'grok' | 'opencode' | 'crush' | 'none';
}

function DirectionCast(props: Design3Args & { palette: string }): JSX.Element {
  const file = () => castFile(props.version, props.theme, props.motion === 'reduced');
  const [loaded] = createResource(
    () => file(),
    async ({ dir, name }) => {
      const url = designCastUrl(dir, name);
      if (!url) throw new Error(`no cast design/${dir}/${name}.cast.gz`);
      const text = await castText(url);
      const header = JSON.parse(text.slice(0, text.indexOf('\n'))) as {
        theme?: { fg: string; bg: string };
      };
      return { cast: parseAsciicast(text), header };
    },
  );
  return (
    <figure class="flex flex-col gap-1">
      <figcaption class="text-xs text-muted">
        {VERSIONS[props.version].title} · {THEME_NAMES[props.theme]} · {file().name} · hand-authored
        cast, not a capture
      </figcaption>
      <Switch>
        <Match when={loaded.state === 'ready' && loaded()}>
          {current => (
            <CastPlayer
              cast={current().cast}
              palette={paletteFor(props.theme, props.palette, current().header)}
              testId={`design3-${props.version}`}
            />
          )}
        </Match>
        <Match when={loaded.error as unknown}>
          <p class="text-xs text-status-error">{String(loaded.error)}</p>
        </Match>
        <Match when={true}>
          <p class="text-xs text-muted">Loading the cast…</p>
        </Match>
      </Switch>
    </figure>
  );
}

function WebUiStory(): JSX.Element {
  return (
    <figure class="flex flex-col gap-1">
      <figcaption class="text-xs text-muted">
        The WebUI’s task details page, the same session (Pages/TaskDetails · Recorded Feed Coverage
        GUI). It needs the webui_feed_coverage recording.
      </figcaption>
      <iframe
        title="WebUI task details"
        src={`iframe.html?id=${WEBUI_STORY}&viewMode=story`}
        class="h-[760px] w-[1400px] rounded border-0"
        data-testid="design3-webui"
      />
    </figure>
  );
}

function DesignView(props: Design3Args & { palette: string }): JSX.Element {
  const info = () => VERSIONS[props.version];
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="design-direction-3">
      <h2 class="text-lg font-semibold">{info().title}</h2>
      <p class="mb-4 max-w-4xl text-sm text-secondary">{info().summary}</p>
      <div class="flex flex-wrap items-start gap-6">
        <DirectionCast {...props} />
        <Switch>
          <Match when={props.compare === 'webui'}>
            <WebUiStory />
          </Match>
          <Match when={props.compare !== 'none'}>
            <NativeCast agent={props.compare} idle={false} palette={props.palette} />
          </Match>
        </Switch>
      </div>
    </div>
  );
}

interface GlyphEntry {
  glyph: string;
  name: string;
  meaning: string;
  fallback: string;
  missing: string;
}

function Glyphs(): JSX.Element {
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="design3-glyphs">
      <h2 class="text-lg font-semibold">Agent Harbor TUI · glyphs and indicators</h2>
      <p class="mb-4 max-w-4xl text-sm text-secondary">
        Every glyph is East-Asian-width Neutral (one cell in every locale) and in JetBrains Mono,
        DejaVu Sans Mono (and Menlo), Cascadia Mono and Iosevka unless the last column says
        otherwise; a terminal without it falls back to another font or to the ASCII form.
      </p>
      <table class="text-sm">
        <thead>
          <tr class="text-left text-muted">
            <th class="pr-6">Glyph</th>
            <th class="pr-6">Name</th>
            <th class="pr-6">Meaning</th>
            <th class="pr-6">ASCII</th>
            <th>Missing from</th>
          </tr>
        </thead>
        <tbody>
          <For each={vocabulary}>
            {entry => (
              <tr class="align-top">
                <td class="pr-6 font-mono text-xl">{entry.glyph}</td>
                <td class="pr-6">{entry.name}</td>
                <td class="max-w-xl pr-6 text-secondary">{entry.meaning}</td>
                <td class="pr-6 font-mono">{entry.fallback}</td>
                <td class="text-muted">
                  <Show when={entry.missing} fallback="—">
                    {entry.missing}
                  </Show>
                </td>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}

const meta = {
  title: 'TUI/Design Directions 3',
  parameters: { layout: 'fullscreen' },
  args: { version: 'nested', theme: 'graphite', motion: 'full', compare: 'webui' },
  argTypes: {
    version: {
      name: 'Version',
      control: { type: 'inline-radio' },
      options: Object.keys(VERSIONS),
      labels: {
        nested: 'Nested',
        'mux-160x48': 'Multiplexer 160x48',
        'mux-120x40': 'Multiplexer 120x40',
      },
    },
    theme: {
      name: 'Theme',
      description:
        'A GUI theme in true colour (the TUI’s default), or the terminal palette fallback (repainted by the toolbar palette)',
      control: { type: 'select' },
      options: [...THEMES],
      labels: THEME_NAMES,
    },
    motion: {
      name: 'Motion',
      description: 'ui.motion: full, or reduced (written for Graphite)',
      control: { type: 'inline-radio' },
      options: ['full', 'reduced'],
    },
    compare: {
      name: 'Compare with',
      control: { type: 'select' },
      options: ['webui', 'grok', 'opencode', 'crush', 'none'],
    },
  },
  render: (args, context) => (
    <DesignView {...args} palette={String(context.globals['terminalPalette'] ?? 'auto')} />
  ),
} satisfies Meta<Design3Args>;

export default meta;
type Story = StoryObj<typeof meta>;

/** (a) Nested: the session inside another multiplexer. */
export const Nested: Story = { args: { version: 'nested' } };

/** (b) Native multiplexer: the WebUI's task details page, 160x48. */
export const Multiplexer: Story = { args: { version: 'mux-160x48' } };

/** (b) at 120x40: the sessions sidebar folds to a rail of lamps. */
export const Multiplexer120: Story = { args: { version: 'mux-120x40', compare: 'none' } };

/** The glyph and indicator vocabulary with its fallbacks. */
export const GlyphTable: Story = { render: () => <Glyphs /> };
