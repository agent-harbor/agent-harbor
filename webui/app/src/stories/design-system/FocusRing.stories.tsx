/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Design System's keyboard focus ring (Design-System.md, "Focus States";
 * the operator's decision of 2026-11-30, call-surfaces q5): the `focus-ring`
 * utility, `--focus-ring-width` in `--border-active` on `:focus-visible`.
 * 3 px across the WebUI, 6 px in large-screen mode (WCALL-AREQ10), which marks
 * its subtree `data-display="large"`.
 *
 * Each story focuses one control from the keyboard (Tab, so the browser's
 * `:focus-visible` matches): a button, a text input, a link and a list row,
 * at normal size and in large-screen mode. `MouseClick` clicks the button
 * instead and shows no ring.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { For } from 'solid-js';

type Target = 'button' | 'input' | 'link' | 'row';

interface SpecimenProps {
  /** Large-screen mode: the subtree carries `data-display="large"`. */
  large?: boolean;
}

const ROWS = ['Refactor the billing exporter', 'Triage the flaky CI job', 'Ship the call panel'];

/** A button, an input, a link and rows, each drawing the focus ring with `focus-ring`. */
function FocusRingSpecimen(props: SpecimenProps) {
  return (
    <div
      class="flex min-h-[420px] flex-col gap-6 bg-surface-page p-gutter-page text-primary"
      data-display={props.large ? 'large' : undefined}
      data-testid="focus-ring-specimen"
    >
      <p class="text-xs text-secondary">
        Keyboard focus ring: <code>--focus-ring-width</code> (
        {props.large ? '6 px, large-screen mode' : '3 px'}) in <code>--border-active</code>.
      </p>
      <div class="flex items-center gap-4">
        <button
          type="button"
          class="h-8 cursor-pointer rounded-md border border-bdr-interactive px-3 text-sm font-medium text-heading hover:bg-surface-hover focus-ring"
          data-testid="focus-ring-button"
        >
          Approve
        </button>
        <input
          type="text"
          aria-label="Filter"
          placeholder="Filter…"
          class="h-8 w-56 rounded-md border border-bdr-interactive bg-surface-input px-2.5 text-sm text-primary placeholder:text-muted focus:border-brand-primary focus:outline-none focus-ring"
          data-testid="focus-ring-input"
        />
        <a
          href="#focus-ring"
          class="rounded-sm text-sm font-medium text-brand underline-offset-2 hover:underline focus-ring"
          data-testid="focus-ring-link"
          onClick={event => event.preventDefault()}
        >
          View the session
        </a>
      </div>
      <ul class="w-96 overflow-visible rounded-lg border border-bdr bg-surface-card p-1">
        <For each={ROWS}>
          {(title, index) => (
            <li>
              <button
                type="button"
                class="flex w-full cursor-pointer items-center rounded-md px-2.5 py-1.5 text-left text-sm text-primary hover:bg-surface-hover focus-ring"
                data-testid={`focus-ring-row-${index()}`}
              >
                {title}
              </button>
            </li>
          )}
        </For>
      </ul>
    </div>
  );
}

const TEST_IDS: Record<Target, string> = {
  button: 'focus-ring-button',
  input: 'focus-ring-input',
  link: 'focus-ring-link',
  row: 'focus-ring-row-1',
};

/** A play function: Tab through the specimen until `target` holds keyboard focus. */
function tabTo(target: Target) {
  return async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const element = await within(canvasElement).findByTestId(TEST_IDS[target]);
    (canvasElement.ownerDocument.activeElement as HTMLElement | null)?.blur();
    for (let i = 0; i < 8 && canvasElement.ownerDocument.activeElement !== element; i++) {
      await userEvent.tab();
    }
    await waitFor(() => expect(element).toHaveFocus());
  };
}

const meta = {
  title: 'Design System/Focus ring',
  component: FocusRingSpecimen,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof FocusRingSpecimen>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Button: Story = { play: tabTo('button') };
export const Input: Story = { play: tabTo('input') };
export const Link: Story = { play: tabTo('link') };
export const Row: Story = { play: tabTo('row') };

export const ButtonLargeScreen: Story = { args: { large: true }, play: tabTo('button') };
export const InputLargeScreen: Story = { args: { large: true }, play: tabTo('input') };
export const LinkLargeScreen: Story = { args: { large: true }, play: tabTo('link') };
export const RowLargeScreen: Story = { args: { large: true }, play: tabTo('row') };

/** A mouse click focuses the button without a ring (`:focus-visible` does not match). */
export const MouseClick: Story = {
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const button = await within(canvasElement).findByTestId('focus-ring-button');
    await userEvent.click(button);
    await expect(button).toHaveFocus();
  },
};
