/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared FeatureCatalog on its own (specs/Specialized-Spec-Renderers.md
 * § Feature catalog): the same component the Specs tab renders a catalog with
 * (`Changes/Spec Renderers` shows it in the sidebar). Its features are parsed
 * from the stand-in's catalog files, in the real file format.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  diffCatalog,
  parseFeatureFile,
  type FeatureEntry,
  type FeaturePriority,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import { FeatureCatalog } from '@agent-harbor/webui-shared/components/task-details/FeatureCatalog';
import {
  AFTER_FEATURES,
  BEFORE_FEATURES,
  CATALOG_DIR,
  featureOrg,
} from '../../stand-ins/whiteboard-session';

const parse = (specs: typeof AFTER_FEATURES): FeatureEntry[] =>
  specs.map(s => parseFeatureFile(`${CATALOG_DIR}/${s.id}.org`, featureOrg(s))!);

const after = parse(AFTER_FEATURES);
const changes = diffCatalog(parse(BEFORE_FEATURES), after);

const meta = {
  title: 'Task Details/FeatureCatalog',
  component: FeatureCatalog,
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
  decorators: [
    (Story: () => any) => (
      <div class="@container min-h-screen bg-surface-page p-4">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof FeatureCatalog>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Read-only: the catalog as written, nothing changed. */
export const ReadOnly: Story = { args: { features: after, title: 'Whiteboard features' } };

/** With the session's changes and staging (the Specs tab's configuration). */
export const Interactive: Story = {
  render: () => {
    const [staged, setStaged] = createSignal<Record<string, FeaturePriority>>({});
    return (
      <FeatureCatalog
        features={after}
        changes={changes}
        title="Whiteboard features"
        staged={staged()}
        onStage={(id, p) => setStaged(s => ({ ...s, [id]: p }))}
        onDiscardStaged={() => setStaged({})}
        onSendStaged={() => {
          console.log('send', staged());
          setStaged({});
        }}
        sendDestination="in a new conversation"
      />
    );
  },
};

/** The graph view. */
export const Graph: Story = {
  args: { features: after, changes, title: 'Whiteboard features', initialView: 'graph' },
};

/** No features yet. */
export const Empty: Story = { args: { features: [] } };
