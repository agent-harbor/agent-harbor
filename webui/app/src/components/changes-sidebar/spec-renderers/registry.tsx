/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The registry of spec renderers (specs/Specialized-Spec-Renderers.md SSR-AREQ3):
 * one entry per document kind, each turning a loaded document into its view.
 * A kind without an entry renders with the plain view (Markdown, or an org
 * file through the org → Markdown conversion the workspace index uses).
 * Adding a renderer is adding an entry here and its detection in
 * `spec-kinds.ts`; the Specs tab does not change.
 */

import { Show, type JSX } from 'solid-js';
import type { CommentDestination } from '@agent-harbor/webui-shared/components/common/CommentComposer';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { FeatureCatalogRenderer } from './FeatureCatalogRenderer';
import { MilestonesRenderer } from './MilestonesRenderer';
import { SpecProse } from './SpecProse';
import type { UiActionsApi } from '../ui-actions';
import type { LoadedSpecDocument } from './spec-document';
import type { SpecKind } from './spec-kinds';

export interface SpecRenderContext {
  loaded: LoadedSpecDocument;
  /** The sidebar filter box's text. */
  filter: string;
  /** Opens one file of the document in the Source view. */
  onOpenSource: (path: string) => void;
  /** Sends an operator turn to the Manager (staged comments); absent: no comments. */
  onSend?: (text: string) => Promise<void>;
  /** The session whose workspace holds the document. */
  sessionId?: string;
  /**
   * The UI action service: a renderer's edits of the document's fields are
   * written through it (specs/UI-Actions-On-Session-Files.md); absent: read-only.
   */
  actions?: UiActionsApi;
  /** Where a sent turn lands ("in this conversation"). */
  sendDestination: CommentDestination;
  /** Story and test hooks: the renderer's initial state. */
  initial?: Record<string, string>;
}

export interface SpecRenderer {
  kind: SpecKind;
  /** The kind's name on the document's card and header ("Feature catalog"), in the current locale. */
  readonly label: string;
  render: (ctx: SpecRenderContext) => JSX.Element;
}

function PlainRenderer(props: { ctx: SpecRenderContext; org: boolean }): JSX.Element {
  const file = () => props.ctx.loaded.files[0];
  return (
    <Show
      when={file()?.head}
      fallback={
        <p class="text-xs text-muted">{format(t`The file was deleted by this session.`)}</p>
      }
    >
      {text => (
        <div data-testid="spec-plain-view">
          <SpecProse source={text()} org={props.org} />
        </div>
      )}
    </Show>
  );
}

export const SPEC_RENDERERS: Readonly<Partial<Record<SpecKind, SpecRenderer>>> = {
  'feature-catalog': {
    kind: 'feature-catalog',
    // Getters: the label follows the locale, which is not known when this module loads.
    get label() {
      return format(t({ ctx: 'spec document kind' })`Feature catalog`);
    },
    render: ctx => <FeatureCatalogRenderer ctx={ctx} />,
  },
  milestones: {
    kind: 'milestones',
    get label() {
      return format(t({ ctx: 'spec document kind' })`Milestones`);
    },
    render: ctx => <MilestonesRenderer ctx={ctx} />,
  },
};

const PLAIN: Record<'markdown' | 'org' | 'text', SpecRenderer> = {
  markdown: {
    kind: 'markdown',
    // Format names, the same in every language.
    label: 'Markdown',

    render: ctx => <PlainRenderer ctx={ctx} org={false} />,
  },
  org: { kind: 'org', label: 'Org', render: ctx => <PlainRenderer ctx={ctx} org /> },
  text: {
    kind: 'text',
    get label() {
      return format(t({ ctx: 'spec document kind' })`Text`);
    },

    render: ctx => (
      <pre class="whitespace-pre-wrap font-mono text-xs text-secondary">
        {ctx.loaded.files[0]?.head ?? ''}
      </pre>
    ),
  },
};

/** The renderer of a kind: its specialized one, else the plain view. */
export function rendererFor(kind: SpecKind): SpecRenderer {
  return SPEC_RENDERERS[kind] ?? PLAIN[kind as keyof typeof PLAIN] ?? PLAIN.text;
}

/** Whether a kind has a specialized renderer (the card's chip, the Rendered view's name). */
export function hasSpecializedRenderer(kind: SpecKind): boolean {
  return SPEC_RENDERERS[kind] !== undefined;
}
