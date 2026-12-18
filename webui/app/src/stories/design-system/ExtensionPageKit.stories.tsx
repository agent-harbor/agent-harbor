/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Extension Page Kit in the Analytics screen's plugin grid
 * (specs/Design-System/UI-Kit.md § The Extension Page Kit; plan
 * milestones/2026-12-16-Shared-UI-Kit.milestones.org, UIK-M3).
 *
 * The stories mount the real client runtime on `PluginPanelGrid`, the grid
 * the Analytics screen lays plugin panels out in, and apply each fragment as
 * a `panel/web/frame` (the `outer` morph), exactly as the SSE path does: the
 * runtime sanitizes it, morphs it into its box and draws its
 * `figure[data-ah-chart]`. The kit's stylesheets are the ones the WebUI loads
 * (.storybook/preview.tsx loads the same builds as app.tsx), so the toolbar's
 * theme reaches the panel with no script.
 *
 * - `InThePanelGrid`: a kit fragment (`class="ah-kit"` on its root) beside the
 *   same markup without `ah-kit`, which the kit leaves alone.
 * - `NarrowPanel`: the kit fragment in a narrow box, where the panel's own
 *   container query stacks its header and figures.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { onCleanup, onMount } from 'solid-js';

import { createRuntime, type ClientRuntime } from '@agent-harbor/plugin-host/client-runtime';
import { PluginPanelGrid } from '../../components/plugins/LivePluginPanels';
import { KIT_FRAGMENT_HTML, PLAIN_FRAGMENT_HTML } from './extension-kit-fragment';

/** Mounts the runtime on a grid and applies each fragment as one contribution's frame. */
function GridView(props: { frames: { id: string; html: string }[]; width?: string }) {
  let grid!: HTMLDivElement;
  let runtime: ClientRuntime | undefined;
  onMount(() => {
    // Actions go nowhere here: there is no plugin behind the story.
    runtime = createRuntime({ document, root: grid, send: () => {} });
    for (const frame of props.frames) {
      runtime.applyWebFrame({ contributionId: frame.id, html: frame.html, morph: 'outer' });
    }
  });
  onCleanup(() => {
    runtime = undefined;
  });
  return (
    <div class="min-h-screen bg-surface-page p-gutter-page">
      <div style={props.width ? { width: props.width } : undefined}>
        <PluginPanelGrid ref={el => (grid = el)} />
      </div>
    </div>
  );
}

const meta = {
  title: 'Design System/Extension Page Kit',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const InThePanelGrid: Story = {
  render: () => (
    <GridView
      frames={[
        { id: 'ui-kit-demo:kit', html: KIT_FRAGMENT_HTML },
        { id: 'ui-kit-demo:plain', html: PLAIN_FRAGMENT_HTML },
      ]}
    />
  ),
};

export const NarrowPanel: Story = {
  render: () => (
    <GridView width="320px" frames={[{ id: 'ui-kit-demo:kit', html: KIT_FRAGMENT_HTML }]} />
  ),
};
