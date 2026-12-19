/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A call in large-screen mode (specs/WebUI-PRD.md WCALL-AREQ9): the call
 * alone, readable across a room. It shows the call's state, the microphone
 * state of the surface that carries the audio, the item of an inbox voice
 * mode call ("Item 2 of 5: <title>"), and the last two spoken turns in large
 * type; the assistant's activity and the timings are not shown. After the
 * call, its verdicts follow as large verdict cards.
 *
 * As a companion display it shows a call held on another surface, whose
 * label it names ("Audio on Phone"); it has no audio of its own.
 *
 * Layout: one column of at most 40 characters per line, nothing within 5 %
 * of the screen's edges (which a TV may crop). A ring is a banner at the top
 * of that column, in its flow, so it pushes the call down rather than cover
 * its title, state or microphone line.
 *
 * The section marks its subtree as large-screen mode (`data-display="large"`),
 * which makes the focus ring 6 px (WCALL-AREQ10), and shows the theme's
 * large-screen substitute when it has one (`large-screen-theme.ts`). Text is
 * drawn only in `--text-primary` on `--surface-page`
 * (`__tests__/large-screen-tokens.test.ts`).
 */

import { For, Show, type JSX } from 'solid-js';

import { format, t, verbatim } from '@agent-harbor/webui-shared/l10n';
import { themeInfo, type ThemeId } from '@agent-harbor/webui-shared/lib/themes';

import { callStateLabel, type CallVM } from '~/lib/voice/calls/call';
import { MICROPHONE_LABEL, type CallMicrophoneState } from '../CallPanel';
import { largeScreenTheme } from '~/lib/voice/calls/large-screen-theme';
import { LargeVerdictCard } from './LargeVerdictCard';

export interface LargeScreenCallProps {
  vm: CallVM;
  /** The microphone state of the surface that carries the call's audio. */
  microphone: CallMicrophoneState;
  /** The item of an inbox voice mode call. */
  item?: { n: number; total: number; title: string } | undefined;
  /** As a companion display: the label of the surface that carries the audio. */
  audioOn?: string | undefined;
  /** Whether motion is on; default: the `ui.motion` setting. */
  motion?: boolean | undefined;
  /** A ring while the call shows: a `LargeRingBanner`, at the top of the column. */
  ring?: JSX.Element | undefined;
  /** The theme in effect; default: the root element's `data-theme`. */
  theme?: string | undefined;
  /** The large-screen substitutes; default: LARGE_SCREEN_THEME_SUBSTITUTES. */
  substitutes?: Readonly<Partial<Record<string, ThemeId>>> | undefined;
}

function callLabel(title: string): string {
  return format(t({ comment: 'title is the call title the agent wrote' })`Call: ${title}`);
}

/** "Item 2 of 5: <title>": the item of an inbox voice mode call. */
function itemLine(item: { n: number; total: number; title: string }): string {
  const n = item.n;
  const total = item.total;
  const title = item.title;
  return format(
    t({
      comment: 'n of total inbox items; title is the item title',
    })`Item ${n} of ${total}: ${title}`,
  );
}

/** The companion display's note: the surface that carries the call's audio. */
function audioOnText(surface: string): string {
  return format(t({ comment: 'surface is a device label, e.g. Phone' })`Audio on ${surface}`);
}

/** The theme the root element shows (`applyTheme` marks it). */
function rootTheme(): string | undefined {
  return globalThis.document?.documentElement.getAttribute('data-theme') ?? undefined;
}

export function LargeScreenCall(props: LargeScreenCallProps): JSX.Element {
  const lastTwo = () => props.vm.transcript().slice(-2);
  const ended = () => props.vm.endedReason() !== undefined;
  const substitute = () => largeScreenTheme(props.theme ?? rootTheme(), props.substitutes);
  return (
    <section
      class="flex min-h-screen flex-col items-center gap-[2vw] bg-surface-page px-[5vw] py-[5vh] text-[1.667vw] text-primary"
      classList={{ light: substitute() !== undefined && themeInfo(substitute()!).base === 'light' }}
      aria-label={callLabel(props.vm.title)}
      data-display="large"
      data-theme={substitute()}
      data-testid="large-call"
    >
      <Show when={props.ring}>
        <div class="w-full max-w-[40ch]" data-testid="large-call-ring">
          {props.ring}
        </div>
      </Show>
      <header class="w-full max-w-[40ch] space-y-[0.6vw]">
        <h1 class="text-[2.2vw] font-bold leading-tight" dir="auto">
          {props.vm.title}
        </h1>
        <Show when={props.item}>
          {item => (
            <p class="font-semibold" data-testid="large-call-item" dir="auto">
              {itemLine(item())}
            </p>
          )}
        </Show>
        <p data-testid="large-call-state" aria-live="polite">
          {callStateLabel(props.vm.state())}
        </p>
        <p data-testid="large-call-microphone">
          {format(MICROPHONE_LABEL[props.microphone])}
          {props.audioOn ? ` · ${audioOnText(props.audioOn)}` : ''}
        </p>
      </header>

      <Show when={!ended()}>
        <ol class="w-full max-w-[40ch] space-y-[1vw]" data-testid="large-call-turns">
          <For each={lastTwo()}>
            {line => (
              <li data-testid="large-call-turn" data-role={line.role}>
                <span class="block font-semibold uppercase tracking-wide">
                  {line.role === 'user'
                    ? format(t({ ctx: 'transcript speaker' })`You`)
                    : format(verbatim('Harbor'))}
                </span>
                <span dir="auto">{line.text}</span>
              </li>
            )}
          </For>
        </ol>
      </Show>

      <Show when={ended()}>
        <div class="w-full space-y-[3vw]" data-testid="large-call-verdicts">
          <For each={props.vm.verdicts()}>
            {verdict => (
              <LargeVerdictCard
                verdict={verdict}
                busy={props.vm.verdictBusy() !== undefined}
                motion={props.motion}
                onAnswer={(action, text) =>
                  void props.vm.answerVerdict(verdict.n ?? 1, action, text)
                }
              />
            )}
          </For>
        </div>
      </Show>
    </section>
  );
}
