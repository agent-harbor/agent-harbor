/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared FeatureCatalog on its own (specs/Specialized-Spec-Renderers.md
 * § Feature catalog): the same component the Specs tab renders a catalog with
 * (`Changes/Spec Renderers` shows it in the sidebar). Its features are parsed
 * from the stand-in's catalog files, in the real file format.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  diffCatalog,
  featureEditKey,
  parseFeatureFile,
  type FeatureEntry,
  type FeatureFieldEdit,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import { FeatureCatalog } from '@agent-harbor/webui-shared/components/task-details/FeatureCatalog';
import { createCatalogEditor } from '../changes-sidebar/spec-renderers/catalog-edits';
import { createStandInUiActions } from '../../stand-ins/ui-actions';
import {
  AFTER_FEATURES,
  BEFORE_FEATURES,
  CATALOG_DIR,
  featureOrg,
  whiteboardHeads,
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

/**
 * With the session's changes, and priorities and statuses written through the
 * UI action stand-in (specs/UI-Actions-On-Session-Files.md): the agent changed
 * Export Formats' priority after the catalog was read (a conflict), and Offline
 * Mode's status (another field: the priority edit is applied on top).
 */
export const Interactive: Story = {
  render: () => {
    const files = { story: whiteboardHeads() };
    const editor = createCatalogEditor({
      actions: createStandInUiActions({
        files,
        latencyMs: 400,
        agentEdits: {
          'export-formats': { priority: 'P4' },
          'offline-mode': { status: 'approved' },
        },
      }),
      sessionId: 'story',
      features: () => after,
      fileOf: () => new Map(after.map(f => [f.id, f.path ?? ''])),
      textOf: path => files.story[path],
    });
    return (
      <FeatureCatalog
        features={after}
        changes={changes}
        title="Whiteboard features"
        edits={editor.edits()}
        onSetField={editor.set}
        onRetryEdit={editor.retry}
        onReapplyEdit={editor.reapply}
        onDismissEdit={editor.dismiss}
        sendDestination="in a new conversation"
      />
    );
  },
};

const edit = (
  featureId: string,
  from: string,
  to: string,
  state: FeatureFieldEdit['state'],
  extra: Partial<FeatureFieldEdit> = {},
): FeatureFieldEdit => ({ featureId, field: 'priority', from, to, state, ...extra });

/** Every state an edit shows on its row (UIA-AREQ10). */
export const EditStates: Story = {
  args: {
    features: after,
    changes,
    title: 'Whiteboard features',
    onSetField: () => {},
    edits: Object.fromEntries(
      [
        edit('real-time-collaboration', 'P2', 'P1', 'saving'),
        edit('canvas-engine', 'P1', 'P2', 'saved'),
        edit('export-formats', 'P7', 'P5', 'conflict', {
          current: 'P4',
          message: 'The file’s priority of export-formats is P4, not P7 as your edit assumed.',
        }),
        edit('offline-mode', 'P7', 'P5', 'not_saved', {
          message: 'The machine running this session cannot be reached. Nothing was changed.',
        }),
        {
          featureId: 'plugin-api',
          field: 'status' as const,
          from: 'deferred',
          to: 'approved',
          state: 'refused' as const,
          message: 'The session’s workspace no longer exists on its executor.',
        },
      ].map(e => [featureEditKey(e.featureId, e.field), e]),
    ),
  },
};

/** The graph view. */
export const Graph: Story = {
  args: { features: after, changes, title: 'Whiteboard features', initialView: 'graph' },
};

/** No features yet. */
export const Empty: Story = { args: { features: [] } };
