/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Round 4 of the Agent Activity TUI design (specs/Design-System/TUI-Activity-Design-Directions.md
 * §23–§29), answering the operator's review of round 3: Dock's feed, no
 * blinking (a one-cell braille swell and colour easing instead), the dock line
 * above the composer, the pinned user message and async questions at the top,
 * the status bar's TUI and LLM buttons with the expiring TUI menu, and the
 * fallback ladder (true colour, 256 colours, the terminal's 16, no colour,
 * ASCII). HAND-AUTHORED casts of the webui_feed_coverage session
 * (design/generate4.py), in the nested and native-multiplexer versions.
 *
 * "Compare with" plays round 3's cast of the same version and theme, round
 * 2's Dock, a native agent's recording, or embeds the WebUI's task details
 * story of the same session.
 */

// cspell:words Asciicast taskdetails COLORTERM terminfo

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
      'Inside another multiplexer the screen is the session: a title bar, the open question and the pinned message at the top, the feed in Dock’s manner, the dock (one line per running thing), the composer with its send button, and the status bar with TUI and LLM in its centre. A clicked path opens in the Context Sidebar.',
  },
  'mux-160x48': {
    title: '(b) Native multiplexer · 160x48',
    summary:
      'Agent Harbor owns the screen and draws the WebUI’s task details page: top bar, the sessions sidebar with static state marks, the same session column as the nested version, the Changes sidebar, and the status bar. No activity strip.',
  },
  'mux-120x40': {
    title: '(b) Native multiplexer · 120x40',
    summary:
      'The same page at 120 columns: only one sidebar fits beside the centre, so the sessions sidebar starts hidden and opening either sidebar by its toggle hides the other.',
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
  'ansi-dark': 'Terminal palette, 16 colours (dark)',
  'ansi-light': 'Terminal palette, 16 colours (light)',
};

/** The fallback ladder's rungs below the theme (§26); each written for Graphite. */
const RUNGS = {
  theme: 'The theme as picked (true colour, or 16 colours for the terminal palettes)',
  '256': '256 colours: Graphite reduced to the xterm cube',
  mono: 'No colour (NO_COLOR): shapes and bold, reverse, underline',
  ascii: 'ASCII only, on the 16-colour dark palette',
} as const;
type Rung = keyof typeof RUNGS;

const COMPARE = ['round3', 'dock', 'webui', 'grok', 'opencode', 'crush', 'none'] as const;
type Compare = (typeof COMPARE)[number];
const COMPARE_NAMES: Record<Compare, string> = {
  round3: 'Round 3 (same version and theme)',
  dock: 'Round 2 · Dock',
  webui: 'WebUI task details',
  grok: 'grok',
  opencode: 'opencode',
  crush: 'crush',
  none: 'Nothing',
};

const WEBUI_STORY = 'pages-taskdetails--recorded-feed-coverage-gui';

/** The glyph table generate4.py writes from design/harbor4.py's VOCABULARY4. */
const vocabulary = Object.values(
  import.meta.glob('./design/vocabulary4.json', { import: 'default', eager: true }),
)[0] as GlyphEntry[];

interface CastRef {
  dir: string;
  name: string;
  light: boolean;
}

const sizeOf = (version: Version) =>
  version === 'nested' ? '' : version === 'mux-160x48' ? '-160x48' : '-120x40';

/** The first of `names` that exists in `dir`. */
function pick(dir: string, names: string[], light: boolean): CastRef {
  const name = names.find(n => designCastUrl(dir, n)) ?? names[names.length - 1]!;
  return { dir, name, light };
}

function round4(version: Version, theme: Theme, rung: Rung, reduced: boolean): CastRef {
  const dir = version === 'nested' ? 'nested4' : 'mux4';
  const size = sizeOf(version);
  const base = rung === 'theme' ? theme : rung === '256' ? 'graphite-256' : rung;
  const light = rung === 'theme' && theme === 'ansi-light';
  return pick(
    dir,
    [
      reduced && rung === 'theme' ? `${base}-reduced${size}` : '',
      `${base}${size}`,
      `graphite${size}`,
    ],
    light,
  );
}

function round3(version: Version, theme: Theme): CastRef {
  const dir = version === 'nested' ? 'nested' : 'mux';
  const size = sizeOf(version);
  return pick(dir, [`${theme}${size}`, `graphite${size}`], theme === 'ansi-light');
}

function dock(theme: Theme): CastRef {
  if (theme === 'ansi-dark' || theme === 'ansi-light')
    return pick('dock', [theme], theme === 'ansi-light');
  const light = theme === 'solar-light' || theme === 'light';
  return pick('dock', [light ? 'catppuccin-latte' : 'catppuccin-mocha'], light);
}

/** The palette a cast is drawn with: its own header colours, or the toolbar's terminal palette. */
function paletteFor(
  light: boolean,
  picked: string,
  header: { theme?: { fg: string; bg: string } },
) {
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

function DesignCast(props: {
  cast: CastRef;
  caption: string;
  palette: string;
  testId: string;
}): JSX.Element {
  const [loaded] = createResource(
    () => props.cast,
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
        {props.caption} · {props.cast.dir}/{props.cast.name} · hand-authored cast, not a capture
      </figcaption>
      <Switch>
        <Match when={loaded.state === 'ready' && loaded()}>
          {current => (
            <CastPlayer
              cast={current().cast}
              palette={paletteFor(props.cast.light, props.palette, current().header)}
              testId={props.testId}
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
        data-testid="design4-webui"
      />
    </figure>
  );
}

interface Design4Args {
  version: Version;
  theme: Theme;
  rung: Rung;
  motion: 'full' | 'reduced';
  compare: Compare;
}

function DesignView(props: Design4Args & { palette: string }): JSX.Element {
  const info = () => VERSIONS[props.version];
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="design-direction-4">
      <h2 class="text-lg font-semibold">{info().title}</h2>
      <p class="mb-4 max-w-4xl text-sm text-secondary">{info().summary}</p>
      <div class="flex flex-wrap items-start gap-6">
        <DesignCast
          cast={round4(props.version, props.theme, props.rung, props.motion === 'reduced')}
          caption={`Round 4 · ${props.rung === 'theme' ? THEME_NAMES[props.theme] : RUNGS[props.rung]}`}
          palette={props.palette}
          testId={`design4-${props.version}`}
        />
        <Switch>
          <Match when={props.compare === 'round3'}>
            <DesignCast
              cast={round3(props.version, props.theme)}
              caption="Round 3"
              palette={props.palette}
              testId="design4-compare-round3"
            />
          </Match>
          <Match when={props.compare === 'dock'}>
            <DesignCast
              cast={dock(props.theme)}
              caption="Round 2 · Dock"
              palette={props.palette}
              testId="design4-compare-dock"
            />
          </Match>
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

/** Every rung of the fallback ladder, nested, one under the other. */
function Ladder(props: { palette: string }): JSX.Element {
  const rungs: { rung: Rung; theme: Theme; label: string }[] = [
    { rung: 'theme', theme: 'graphite', label: 'True colour · Graphite' },
    { rung: '256', theme: 'graphite', label: RUNGS['256'] },
    { rung: 'theme', theme: 'ansi-dark', label: '16 colours · the terminal palette (dark)' },
    { rung: 'mono', theme: 'graphite', label: RUNGS.mono },
    { rung: 'ascii', theme: 'graphite', label: RUNGS.ascii },
  ];
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="design4-ladder">
      <h2 class="text-lg font-semibold">The fallback ladder</h2>
      <p class="mb-4 max-w-4xl text-sm text-secondary">
        Each indicator at each rung (§26): the colour depth comes from NO_COLOR, COLORTERM and
        terminfo, or <code>[tui] color_depth</code>; the glyphs from the locale, or{' '}
        <code>[tui] glyphs</code>. Reduced motion composes with every rung.
      </p>
      <div class="flex flex-col gap-6">
        <For each={rungs}>
          {r => (
            <DesignCast
              cast={round4('nested', r.theme, r.rung, false)}
              caption={r.label}
              palette={props.palette}
              testId={`design4-ladder-${r.rung}-${r.theme}`}
            />
          )}
        </For>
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
    <div class="min-h-screen bg-surface-page p-6 text-primary" data-testid="design4-glyphs">
      <h2 class="text-lg font-semibold">Agent Harbor TUI · round 4 glyphs and indicators</h2>
      <p class="mb-4 max-w-4xl text-sm text-secondary">
        Every glyph is East-Asian-width Neutral (one cell in every locale); the ASCII column is the
        form drawn when the terminal cannot show Unicode. Nothing blinks: what runs cycles one
        braille cell, everything else changes colour.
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
  title: 'TUI/Design Directions 4',
  parameters: { layout: 'fullscreen' },
  args: { version: 'nested', theme: 'graphite', rung: 'theme', motion: 'full', compare: 'round3' },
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
        'A GUI theme in true colour (the TUI’s default), or the terminal palette (16 colours; repainted by the toolbar palette)',
      control: { type: 'select' },
      options: [...THEMES],
      labels: THEME_NAMES,
    },
    rung: {
      name: 'Fallback ladder',
      description: 'The theme as picked, or a lower rung (written for Graphite)',
      control: { type: 'select' },
      options: Object.keys(RUNGS),
      labels: RUNGS,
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
      options: [...COMPARE],
      labels: COMPARE_NAMES,
    },
  },
  render: (args, context) => (
    <DesignView {...args} palette={String(context.globals['terminalPalette'] ?? 'auto')} />
  ),
} satisfies Meta<Design4Args>;

export default meta;
type Story = StoryObj<typeof meta>;

/** (a) Nested: the session inside another multiplexer, beside round 3. */
export const Nested: Story = { args: { version: 'nested' } };

/** (b) Native multiplexer: the WebUI's task details page, 160x48, beside round 3. */
export const Multiplexer: Story = { args: { version: 'mux-160x48' } };

/** (b) at 120x40: one sidebar at a time beside the centre. */
export const Multiplexer120: Story = { args: { version: 'mux-120x40', compare: 'none' } };

/** (a) beside round 2's Dock, whose feed round 4 takes. */
export const NestedVersusDock: Story = { args: { version: 'nested', compare: 'dock' } };

/** Every rung of the fallback ladder. */
export const FallbackLadder: Story = {
  render: (_args: Design4Args, context: { globals: Record<string, unknown> }) => (
    <Ladder palette={String(context.globals['terminalPalette'] ?? 'auto')} />
  ),
};

/** The round-4 glyphs and indicators with their ASCII forms. */
export const GlyphTable: Story = { render: () => <Glyphs /> };
