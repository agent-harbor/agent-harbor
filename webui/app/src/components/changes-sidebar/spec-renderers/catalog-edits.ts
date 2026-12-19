/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Feature Catalog renderer's edits (specs/Specialized-Spec-Renderers.md
 * SSR-AREQ10, specs/UI-Actions-On-Session-Files.md): each priority or status
 * the operator sets is a UI action sent at once through the action service,
 * and its state is kept per feature field for the row to show — saving,
 * saved, conflict (with the file's value now), not saved (with Retry), or
 * refused (UIA-AREQ10).
 *
 * - Each set is one intent with its own idempotency key; Retry reuses the
 *   key, Re-apply after a conflict is a new intent against the file's value
 *   (UIA-AREQ11).
 * - Actions on one file go one at a time, in order (the holder serializes them
 *   too, UIA-AREQ4), each carrying the latest version of the file this
 *   renderer knows (UIA-AREQ3).
 * - A reload of the catalog settles saved edits: a field that reads back as
 *   set is done; one that reads back as something else was overwritten after
 *   it was saved (UIA-AREQ5), a conflict.
 */

import { createSignal, type Accessor } from 'solid-js';
import {
  featureEditKey,
  shownFieldValue,
  type FeatureEditField,
  type FeatureEntry,
  type FeatureFieldEdit,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import {
  contentVersion,
  newIdempotencyKey,
  type UiActionOutcome,
  type UiActionsApi,
} from '../ui-actions';
import { format, t } from '@agent-harbor/webui-shared/l10n';

export interface CatalogEditor {
  edits: Accessor<Readonly<Record<string, FeatureFieldEdit>>>;
  /** The operator set a field: a new intent, sent at once. */
  set(featureId: string, field: FeatureEditField, to: string): void;
  /** Sends a not-saved edit again, with its key. */
  retry(featureId: string, field: FeatureEditField): void;
  /** After a conflict: sets the operator's value again, over the file's current one. */
  reapply(featureId: string, field: FeatureEditField): void;
  /** Drops the edit (a conflict's Keep, a not-saved edit's Dismiss). */
  dismiss(featureId: string, field: FeatureEditField): void;
  /** The catalog was read again: settle the saved edits against it. */
  reconcile(features: readonly FeatureEntry[]): void;
  /** Resolves when every action sent so far has its outcome (tests). */
  settled(): Promise<void>;
}

interface Pending {
  idempotencyKey: string;
  path: string;
}

const written = (f: FeatureEntry | undefined, field: FeatureEditField): string | undefined =>
  f ? (field === 'priority' ? f.priority : f.status) : undefined;

export function createCatalogEditor(input: {
  actions: UiActionsApi;
  sessionId: string;
  features: Accessor<readonly FeatureEntry[]>;
  /** Per feature id, its file. */
  fileOf: Accessor<ReadonlyMap<string, string>>;
  /** The files' text as last read (for the base version). */
  textOf: (path: string) => string | undefined;
}): CatalogEditor {
  const [edits, setEdits] = createSignal<Readonly<Record<string, FeatureFieldEdit>>>({});
  const pending = new Map<string, Pending>();
  const versions = new Map<string, string>();
  const queues = new Map<string, Promise<void>>();
  const all = new Set<Promise<void>>();

  const feature = (id: string) => input.features().find(f => f.id === id);
  const put = (key: string, edit: FeatureFieldEdit | undefined) =>
    setEdits(prev =>
      edit
        ? { ...prev, [key]: edit }
        : Object.fromEntries(Object.entries(prev).filter(([k]) => k !== key)),
    );

  async function baseVersion(path: string): Promise<string | undefined> {
    const known = versions.get(path);
    if (known) return known;
    const text = input.textOf(path);
    return text === undefined ? undefined : contentVersion(text);
  }

  function settle(key: string, sent: Pending, outcome: UiActionOutcome): void {
    if (outcome.state === 'applied' && outcome.version) versions.set(sent.path, outcome.version);
    if (outcome.state === 'conflict' && outcome.current.version) {
      versions.set(sent.path, outcome.current.version);
    }
    // A newer intent on the same field owns its state now.
    if (pending.get(key)?.idempotencyKey !== sent.idempotencyKey) return;
    const edit = edits()[key];
    if (!edit) return;
    switch (outcome.state) {
      case 'applied':
        pending.delete(key);
        put(key, { ...edit, state: 'saved' });
        return;
      case 'conflict':
        pending.delete(key);
        put(key, {
          ...edit,
          state: 'conflict',
          current: outcome.current.value ?? null,
          message: outcome.message,
        });
        return;
      case 'unreachable':
      case 'unknown':
        // Kept, with its key: Retry sends the same intent (UIA-AREQ8, UIA-AREQ11).
        put(key, { ...edit, state: 'not_saved', message: outcome.message });
        return;
      case 'refused':
        pending.delete(key);
        put(key, { ...edit, state: 'refused', message: outcome.message });
        return;
    }
  }

  function send(key: string, sent: Pending, edit: FeatureFieldEdit): void {
    const previous = queues.get(sent.path) ?? Promise.resolve();
    const run = previous.then(async () => {
      let outcome: UiActionOutcome;
      try {
        const base = await baseVersion(sent.path);
        outcome = await input.actions.apply({
          action: {
            kind: 'feature.set',
            sessionId: input.sessionId,
            path: sent.path,
            featureId: edit.featureId,
            field: edit.field,
            from: edit.from,
            to: edit.to,
          },
          ...(base ? { baseVersion: base } : {}),
          idempotencyKey: sent.idempotencyKey,
        });
      } catch (error) {
        outcome = {
          state: 'unknown',
          message: error instanceof Error ? error.message : String(error),
        };
      }
      settle(key, sent, outcome);
    });
    queues.set(sent.path, run);
    all.add(run);
    void run.finally(() => all.delete(run));
  }

  function start(featureId: string, field: FeatureEditField, from: string, to: string): void {
    const path = input.fileOf().get(featureId);
    const key = featureEditKey(featureId, field);
    if (!path) {
      put(key, {
        featureId,
        field,
        from,
        to,
        state: 'refused',
        message: format(t`This feature’s file is not known, so it cannot be edited here.`),
      });
      return;
    }
    const sent = { idempotencyKey: newIdempotencyKey(), path };
    const edit: FeatureFieldEdit = { featureId, field, from, to, state: 'saving' };
    pending.set(key, sent);
    put(key, edit);
    send(key, sent, edit);
  }

  return {
    edits,
    set(featureId, field, to) {
      const key = featureEditKey(featureId, field);
      const now = written(feature(featureId), field);
      if (now === undefined) return;
      const shown = shownFieldValue(edits()[key], now);
      if (to === shown) return;
      // Setting the file's value back over an edit that changed nothing drops it.
      const edit = edits()[key];
      if (edit && (edit.state === 'not_saved' || edit.state === 'refused') && to === now) {
        pending.delete(key);
        put(key, undefined);
        return;
      }
      start(featureId, field, shown, to);
    },
    retry(featureId, field) {
      const key = featureEditKey(featureId, field);
      const edit = edits()[key];
      const sent = pending.get(key);
      if (!edit || edit.state !== 'not_saved' || !sent) return;
      const again: FeatureFieldEdit = { ...edit, state: 'saving' };
      delete again.message;
      put(key, again);
      send(key, sent, again);
    },
    reapply(featureId, field) {
      const edit = edits()[featureEditKey(featureId, field)];
      if (!edit || edit.state !== 'conflict') return;
      const from = edit.current ?? written(feature(featureId), field) ?? edit.from;
      start(featureId, field, from, edit.to);
    },
    dismiss(featureId, field) {
      const key = featureEditKey(featureId, field);
      pending.delete(key);
      put(key, undefined);
    },
    reconcile(features) {
      const byId = new Map(features.map(f => [f.id, f]));
      for (const [key, edit] of Object.entries(edits())) {
        const now = written(byId.get(edit.featureId), edit.field);
        if (edit.state === 'saved') {
          if (now === edit.to) put(key, undefined);
          else {
            put(key, {
              ...edit,
              state: 'conflict',
              current: now ?? null,
              message: now
                ? format(
                    t({
                      comment: 'now: the value the file has (a priority or status as written)',
                    })`Changed after your edit was saved: the file has ${now} now.`,
                  )
                : format(t`The feature is gone from the catalog.`),
            });
          }
        } else if ((edit.state === 'not_saved' || edit.state === 'refused') && now === edit.to) {
          pending.delete(key);
          put(key, undefined);
        }
      }
    },
    settled: async () => {
      while (all.size > 0) await Promise.allSettled([...all]);
    },
  };
}
