/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One native agent's own TUI, recorded through the scenario proxy at 120x40
 * (specs/Design-System/TUI-Native-Agent-Study.md), played back with a note on
 * what is worth watching. Long pauses are cut to 3 s.
 */

import { Match, Switch, createResource, type JSX } from 'solid-js';

import { CastPlayer } from './CastPlayer';
import { compressIdle } from './cast';
import { loadCastFile, nativeCastUrl } from './cast-files';
import { TERMINAL_PALETTES, type TerminalPaletteId } from './terminal-palettes';

/** What the study found most worth watching in each agent's recording. */
export const NATIVE_NOTES: Record<string, string> = {
  grok: 'Paints its own #141414 background; the prompt pins to the top as a raised slab; ◆ marks pulse by truecolor interpolation at ~60 fps; braille spinner 8 frames / ~120 ms; synchronized output on every frame.',
  opencode:
    'Panels from half-block soft edges (▄ ▀) and one left bar; a two-tone block logo; an 8-cell comet scanner (■ head, fading tail, ⬝ track) at ~50 ms a step.',
  crush:
    'Gradient identity (#6b50ff → #ff60ff) on the wordmark and a ╱ hatch; a scramble spinner whose gradient moves one step per 50 ms frame; tool output on a raised #2d2c35 block; inline code chips.',
  claude:
    'Recorded without colour support (256-colour greys only): ● gutter, ⎿ hanging bodies, the ✻ ✶ ✳ ✢ · spinner at ~120 ms.',
  codex:
    'A shimmer sweeps the "Working" label (6 grey levels, ~70 ms a step); bold verbs, hairline turn separators.',
  copilot: 'Recorded monochrome: ● gutter and │ └ tool bodies; ◉ ◎ thinking pulse.',
  gemini: 'Recorded monochrome: half-block bars around the input; braille spinner at ~85 ms.',
  goose: 'ANSI 16 colours and dim only; whimsical status messages typed out in place.',
  cursor:
    'A two-cell braille worm in green at ~250 ms; the input is a #151515 band; prose without marks.',
  qwen: 'Recorded monochrome; a block-letter banner; the run failed against the proxy.',
  minimax:
    'Gradient block logo; the user prompt on a raised band; └ • tool rows with bold verbs; braille spinner at ~100 ms.',
  amp: 'An animated orange dither orb on the welcome tour (256-colour + truecolor); the full cast is mostly the tour.',
  // Agents without an adapter (generic PTY driver, placeholder key).
  pi: 'Pi 1.8.0: a two-line logo, prose without marks, a rule-framed input over the cwd and branch; edits as numbered diffs.',
  kimi: 'Kimi Code 2.9.1: a rounded welcome box (directory, model, version), ● replies, a rounded input over a permission-mode line.',
  muse: 'Muse Code 1.4.25 (Meta): a rule-framed ❯ prompt, ◆ marks on replies and tool rows, a model · effort · cwd footer.',
  codebuddy:
    'CodeBuddy Code 2.190.0 (Tencent): a rounded welcome panel with a block logo and tips, ● replies, a bypass-permissions footer.',
  kilo: "Kilo Code CLI 7.8.40 (an OpenCode fork): OpenCode's half-block panels and ┃ input under a block wordmark; slow offline start.",
  cline:
    'Cline CLI 3.0.76: an ASCII-art welcome, * replies, editor(path) tool rows with ⎿ bodies, a Plan / Act toggle.',
  omp: 'oh-my-pi 19.4.9 (a Pi fork): boxed tool cards (✎ Write, shell output) and a powerline status bar.',
  maki: 'Maki 0.7.4: a full-screen dotted wave animates behind the welcome; you> / maki> transcript, [BUILD] footer.',
  forge:
    'Forge 2.14.0: a FIGlet banner, timestamped ● status lines, a powerline prompt bar with agent and model.',
  jcode:
    'jcode 1.5.0: a dashboard header (server and client names, commits, token overview) and numbered prompts.',
  nanocoder:
    'Nanocoder 1.32.0: a gradient block logo, You: blocks on a ┃ bar, a rounded input. Prompts are pasted: typed keys drop while it redraws.',
  reasonix: 'Reasonix 2.61.0: ◆ headers, per-turn token accounting, a YOLO / mode status strip.',
  aider:
    'Aider 0.86.1: a line-oriented REPL, not full-screen; the model answers with whole files, shown as applied diffs.',
  vibe: 'Mistral Vibe 3.2.1: a braille logo, a Textual UI with a framed input and a sessions footer.',
  'command-code':
    'Command Code 1.96.0: the sign-in screen first (left with ctrl+o, no account), a block wordmark, ❯ prompt, ✻ Worked-for footer.',
  junie:
    'Junie 26.11.4 (JetBrains): a slash-art logo, the final answer in a TASK RESULT panel, Brave mode in the footer.',
  letta:
    'Letta Code 0.34.97 (local backend): starts a Tutor agent, • replies, a rule-framed › input over agent · model.',
  'every-code':
    'Every Code 0.6.196 (just-every, a Codex fork): a boxed header and command list; shell-only, so its cast reads and runs but writes nothing.',
};

function paletteFor(picked: string) {
  return (
    (TERMINAL_PALETTES[picked as TerminalPaletteId] as
      | (typeof TERMINAL_PALETTES)[TerminalPaletteId]
      | undefined) ?? TERMINAL_PALETTES['catppuccin-mocha']
  );
}

export interface NativeCastProps {
  agent: string;
  idle: boolean;
  palette: string;
  autoplay?: boolean;
  testId?: string;
}

/** One native agent's recording, playing. */
export function NativeCast(props: NativeCastProps): JSX.Element {
  const [cast] = createResource(
    () => [props.agent, props.idle] as const,
    async ([agent, idle]) => {
      const url = nativeCastUrl(agent, idle);
      if (!url) throw new Error(`no recording for ${agent}${idle ? ' (idle)' : ''}`);
      return compressIdle(await loadCastFile(url), 3);
    },
  );
  return (
    <figure class="flex flex-col gap-1">
      <figcaption class="max-w-[60rem] text-xs text-muted">
        {props.agent}
        {props.idle ? ' · idle' : ' · full session'} · recorded, not a mockup ·{' '}
        {NATIVE_NOTES[props.agent]}
      </figcaption>
      <Switch>
        <Match when={cast.state === 'ready' && cast()}>
          {current => (
            <CastPlayer
              cast={current()}
              palette={paletteFor(props.palette)}
              autoplay={props.autoplay ?? true}
              testId={props.testId ?? `native-${props.agent}${props.idle ? '-idle' : ''}`}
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
