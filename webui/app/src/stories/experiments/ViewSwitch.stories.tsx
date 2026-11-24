/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TEMPORARY comparison for the operator (2026-11-24): the centre's
 * GUI | TUI | LLM view switch with its nested GUI style box, in four
 * combinations, so the operator can tell whether the box's place or the
 * segmented restyle is what they prefer. Deleted once the operator picks.
 *
 *  (a) the segmented style before the border passes (app.css at
 *      eff9656a39^: a track framed by the control edge on the inset fill,
 *      the selected segment a brand tint with a brand-mixed inner edge),
 *      the box after "GUI";
 *  (b) that old style, the box before "GUI";
 *  (c) the current style (edgeless tinted track, the selected segment edged
 *      by the brand hairline with a soft shadow), the box after "GUI";
 *  (d) the current design: the current style, the box before "GUI".
 *
 * The switch is the page's markup (TaskDetailsPageView `viewSwitch`) with the
 * real `GuiStyleMenuButton`; the variants live only in this story (a scoped
 * stylesheet for the old style and the box's side), not in the product.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, type JSX } from 'solid-js';

import { GuiStyleMenuButton } from '../../components/task-details/GuiStyleControl';

/** The old segmented rules (app.css before eff9656a39), scoped to `.vs-old`. */
const OLD_STYLE = `
.vs-old .segmented {
  gap: 2px;
  padding: 2px;
  border: 1px solid var(--border-interactive);
  border-radius: 0.5rem;
  background-color: var(--surface-inset);
}
.vs-old .segmented-item:is([aria-pressed='true'], [aria-selected='true'], [data-selected='true']),
.vs-old .segmented-item:is([aria-pressed='true'], [aria-selected='true'], [data-selected='true']):hover {
  color: var(--text-heading);
  font-weight: 600;
  background-color: color-mix(in oklab, var(--brand-primary) 18%, var(--surface-popup));
  box-shadow: inset 0 0 0 1px color-mix(in oklab, var(--brand-primary) 45%, var(--border-interactive));
}
.vs-after .gsc-button { margin-left: 0; margin-right: 4px; }
`;

const TAB = 'segmented-item';

function SwitchSample(props: { boxFirst: boolean }): JSX.Element {
  const box = () => (
    <GuiStyleMenuButton
      level={1}
      saved={1}
      onChange={() => undefined}
      onSave={() => undefined}
      guiShown
      onShowGui={() => undefined}
    />
  );
  return (
    <div class="flex flex-none items-center gap-1">
      <div class="segmented flex-none">
        <div class="flex items-stretch gap-0.5" role="tablist" aria-label="Center panel view">
          <span class={`${TAB} gap-0 p-0`} data-selected="true" role="presentation">
            {props.boxFirst ? box() : null}
            <button
              type="button"
              role="tab"
              aria-selected="true"
              data-testid="center-view-tab-activity"
              class={`self-stretch py-0.5 ${props.boxFirst ? 'pl-1 pr-2.5' : 'pl-2.5 pr-1'}`}
            >
              GUI
            </button>
            {props.boxFirst ? null : box()}
          </span>
          <button type="button" role="tab" aria-selected="false" class={TAB}>
            TUI
          </button>
          <button type="button" role="tab" aria-selected="false" class={TAB}>
            LLM
          </button>
        </div>
      </div>
    </div>
  );
}

const VARIANTS = [
  { key: 'a', label: 'A — before the border passes, box after GUI', old: true, boxFirst: false },
  { key: 'b', label: 'B — before the border passes, box before GUI', old: true, boxFirst: true },
  { key: 'c', label: 'C — current style, box after GUI', old: false, boxFirst: false },
  { key: 'd', label: 'D — current design, box before GUI', old: false, boxFirst: true },
];

function Panel(props: { theme: 'dark' | 'light' }): JSX.Element {
  return (
    <div
      data-theme={props.theme}
      class={`${props.theme === 'light' ? 'light ' : ''}flex flex-1 flex-col gap-5 p-6`}
      // The Tailwind colour utilities resolve at the root; a scoped theme
      // reads the raw tokens.
      style={{ background: 'var(--surface-section)', color: 'var(--text-primary)' }}
    >
      <div class="text-sm font-semibold" style={{ color: 'var(--text-heading)' }}>
        {props.theme === 'dark' ? 'Neon Cyan (dark)' : 'Figma Clean (light)'}
      </div>
      <For each={VARIANTS}>
        {variant => (
          <div
            class={`flex flex-col gap-2 ${variant.old ? 'vs-old' : ''} ${variant.boxFirst ? '' : 'vs-after'}`}
            data-variant={variant.key}
          >
            <div class="text-xs" style={{ color: 'var(--text-secondary)' }}>
              {variant.label}
            </div>
            <div class="flex items-center gap-8">
              <SwitchSample boxFirst={variant.boxFirst} />
              <div style={{ zoom: 2 }}>
                <SwitchSample boxFirst={variant.boxFirst} />
              </div>
            </div>
          </div>
        )}
      </For>
    </div>
  );
}

function Comparison(): JSX.Element {
  return (
    <div class="flex min-h-screen">
      <style>{OLD_STYLE}</style>
      <Panel theme="dark" />
      <Panel theme="light" />
    </div>
  );
}

export default {
  title: 'Experiments/ViewSwitch',
  component: Comparison,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof Comparison>;

type Story = StoryObj<typeof Comparison>;

/** The four combinations side by side, dark and light, at 1× and 2×. */
export const Default: Story = {};
