/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Specs tab's Feature Catalog renderer (specs/Specialized-Spec-Renderers.md
 * § Feature catalog): the shared FeatureCatalog (the one implementation) over
 * a loaded catalog document. Priorities and statuses are written when set,
 * as UI actions through the action service, each with its state on its row
 * (SSR-AREQ10, specs/UI-Actions-On-Session-Files.md); comments are staged and
 * sent to the Manager as one turn (SSR-AREQ16); the precision setting is kept
 * per catalog.
 */

import { createEffect, createMemo, createSignal, on, type JSX } from 'solid-js';
import {
  FeatureCatalog,
  type FeatureCatalogView,
} from '@agent-harbor/webui-shared/components/task-details/FeatureCatalog';
import {
  catalogReviewMessage,
  type FeatureComment,
  type PriorityPrecision,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import { createCatalogEditor } from './catalog-edits';
import { catalogInput } from './catalog-source';
import type { SpecRenderContext } from './registry';
import { SpecProse } from './SpecProse';
import { format, t } from '@agent-harbor/webui-shared/l10n';

const PRECISION_KEY = 'ah.feature-catalog.precision:';

/** The precision of a catalog (Feature-Catalog-WebUI.md: stored per project). */
function storedPrecision(dir: string): PriorityPrecision {
  try {
    return globalThis.localStorage?.getItem(PRECISION_KEY + dir) === 'fine' ? 'fine' : 'coarse';
  } catch {
    return 'coarse';
  }
}

function storePrecision(dir: string, p: PriorityPrecision): void {
  try {
    globalThis.localStorage?.setItem(PRECISION_KEY + dir, p);
  } catch {
    // A blocked storage keeps the setting for this view only.
  }
}

/** `specs/Collab/features` → "Collab". */
export function catalogTitle(dir: string): string {
  const parts = dir.split('/').filter(Boolean);
  const directory = parts.length >= 2 ? parts[parts.length - 2] : undefined;
  if (!directory || directory === 'specs') return format(t({ ctx: 'feature catalog' })`Features`);
  // The project's directory name, as words.
  const project = directory.replace(/[-_]+/g, ' ');
  return format(t({ comment: 'project: a project name' })`${project} features`);
}

export function FeatureCatalogRenderer(props: { ctx: SpecRenderContext }): JSX.Element {
  const input = createMemo(() => catalogInput(props.ctx.loaded));
  const [precision, setPrecision] = createSignal<PriorityPrecision>(
    (props.ctx.initial?.['precision'] as PriorityPrecision | undefined) ??
      storedPrecision(input().dir),
  );
  // Priorities and statuses are UI actions, written when set (SSR-AREQ10).
  const actions = props.ctx.actions;
  const sessionId = props.ctx.sessionId;
  const editor =
    actions && sessionId
      ? createCatalogEditor({
          actions,
          sessionId,
          features: () => input().features,
          fileOf: () => input().fileOf,
          textOf: path => props.ctx.loaded.files.find(f => f.path === path)?.head,
        })
      : undefined;
  if (editor) {
    createEffect(
      on(
        () => input().features,
        f => editor.reconcile(f),
        { defer: true },
      ),
    );
  }
  // Comments are staged and go to the Manager as one turn (SSR-AREQ16, UIA-AREQ9).
  const [comments, setComments] = createSignal<FeatureComment[]>(
    props.ctx.initial?.['comment']
      ? [
          {
            id: 'c0',
            featureId: props.ctx.initial['selected'] ?? '',
            on: 'feature',
            quote: null,
            text: props.ctx.initial['comment'],
          },
        ]
      : [],
  );
  let nextComment = 1;
  const onSend = props.ctx.onSend;
  const initialView = props.ctx.initial?.['view'] as FeatureCatalogView | undefined;
  const initialSelected = props.ctx.initial?.['selected'];
  return (
    <FeatureCatalog
      features={input().features}
      changes={input().changes}
      title={catalogTitle(input().dir)}
      filter={props.ctx.filter}
      precision={precision()}
      onPrecisionChange={p => {
        setPrecision(p);
        storePrecision(input().dir, p);
      }}
      {...(editor
        ? {
            edits: editor.edits(),
            onSetField: editor.set,
            onRetryEdit: editor.retry,
            onReapplyEdit: editor.reapply,
            onDismissEdit: editor.dismiss,
          }
        : {})}
      comments={comments()}
      onAddComment={c => setComments(prev => [...prev, { ...c, id: `c${nextComment++}` }])}
      onRemoveComment={id => setComments(prev => prev.filter(c => c.id !== id))}
      onDiscardComments={() => setComments([])}
      {...(onSend
        ? {
            onSendComments: async () => {
              const text = catalogReviewMessage({
                catalogDir: input().dir,
                features: input().features,
                comments: comments(),
              });
              if (!text) return;
              await onSend(text);
              setComments([]);
            },
          }
        : {})}
      sendDestination={props.ctx.sendDestination}
      renderOrg={org => <SpecProse source={org} org testId="feature-org" />}
      onOpenSource={id => {
        const path = input().fileOf.get(id);
        if (path) props.ctx.onOpenSource(path);
      }}
      {...(initialView ? { initialView } : {})}
      {...(initialSelected ? { initialSelected } : {})}
      {...(props.ctx.initial?.['changesOnly'] === 'true' ? { initialChangesOnly: true } : {})}
    />
  );
}
