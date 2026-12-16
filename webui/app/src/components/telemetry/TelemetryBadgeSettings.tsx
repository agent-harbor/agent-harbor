/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Public Badge: the signed-in user's public telemetry badge
 * (Public-Telemetry-Badges M5, `specs/Public-Telemetry-Badges.md`
 * § "Privacy & Opt-In Controls").
 *
 * Wires the badge settings REST client and the browser clipboard into the
 * shared, pure `TelemetryBadgePanel`: reads
 * `GET /api/v1/user/telemetry-badge-config` once when the tab opens, keeps the
 * form as a draft, and saves it with one `PUT` of the whole configuration
 * (the server replaces it, so every field is sent). A successful save
 * replaces both the stored settings and the draft with the server's answer,
 * whose new `revision` refreshes the previews; a refused save (400 malformed
 * handle, 409 handle taken) shows the server's explanation and keeps the draft.
 */

import { createSignal, onCleanup, onMount } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  TelemetryBadgePanel,
  type BadgeCopyState,
} from '@agent-harbor/webui-shared/components/telemetry/TelemetryBadgePanel';
import type {
  TelemetryBadgeClient,
  TelemetryBadgeConfigResponse,
} from '@agent-harbor/webui-shared/services/telemetry-badge-client';
import {
  describeBadgeError,
  draftFromConfig,
  draftToConfig,
  type BadgeErrorView,
  type TelemetryBadgeDraft,
} from '@agent-harbor/webui-shared/viewmodel/telemetry-badge-vm';

/** How long the "Copied" confirmation stays on screen. */
const COPIED_NOTICE_MS = 2_000;

/** The part of the Clipboard API the copy button uses. */
export type BadgeClipboard = Pick<Clipboard, 'writeText'>;

export interface TelemetryBadgeSettingsProps {
  /** The REST client: the page's service (the live client, a stand-in, a test's). */
  client: Pick<TelemetryBadgeClient, 'getConfig' | 'putConfig'>;
  /** The clipboard; defaults to `navigator.clipboard` (absent outside a secure context). */
  clipboard?: BadgeClipboard | null;
  /** The WebUI's origin, the snippet's fallback; defaults to `window.location.origin`. */
  origin?: string;
}

function browserClipboard(): BadgeClipboard | null {
  return typeof navigator !== 'undefined' && navigator.clipboard ? navigator.clipboard : null;
}

function browserOrigin(): string {
  return typeof window !== 'undefined' ? window.location.origin : '';
}

export function TelemetryBadgeSettings(props: TelemetryBadgeSettingsProps) {
  const client = () => props.client;

  const [saved, setSaved] = createSignal<TelemetryBadgeConfigResponse | null>(null);
  const [draft, setDraft] = createSignal<TelemetryBadgeDraft | null>(null);
  const [loadError, setLoadError] = createSignal<BadgeErrorView | null>(null);
  const [saving, setSaving] = createSignal(false);
  const [saveError, setSaveError] = createSignal<BadgeErrorView | null>(null);
  const [savedNotice, setSavedNotice] = createSignal(false);
  const [copy, setCopy] = createSignal<BadgeCopyState>({ phase: 'idle' });

  let disposed = false;
  let copiedTimer: ReturnType<typeof setTimeout> | undefined;

  /** Makes the server's answer both the stored settings and the form. */
  const adopt = (response: TelemetryBadgeConfigResponse) => {
    setSaved(response);
    setDraft(draftFromConfig(response));
  };

  onMount(() => {
    client()
      .getConfig()
      .then(response => {
        if (!disposed) adopt(response);
      })
      .catch((error: unknown) => {
        if (!disposed) setLoadError(describeBadgeError(error, 'load'));
      });
  });

  onCleanup(() => {
    disposed = true;
    clearTimeout(copiedTimer);
  });

  const editDraft = (next: TelemetryBadgeDraft) => {
    setDraft(next);
    setSavedNotice(false);
  };

  const save = async () => {
    const current = draft();
    if (!current || saving()) return;
    setSaving(true);
    setSaveError(null);
    setSavedNotice(false);
    try {
      const response = await client().putConfig(draftToConfig(current));
      if (disposed) return;
      adopt(response);
      setSavedNotice(true);
    } catch (error) {
      if (disposed) return;
      setSaveError(describeBadgeError(error, 'save'));
    } finally {
      if (!disposed) setSaving(false);
    }
  };

  const copySnippet = async (snippet: string) => {
    clearTimeout(copiedTimer);
    const clipboard = props.clipboard === undefined ? browserClipboard() : props.clipboard;
    if (!clipboard) {
      setCopy({
        phase: 'failed',
        message: format(
          t`This browser does not allow clipboard access here. Select the snippet and copy it.`,
        ),
      });
      return;
    }
    try {
      await clipboard.writeText(snippet);
      if (disposed) return;
      setCopy({ phase: 'copied' });
      copiedTimer = setTimeout(() => setCopy({ phase: 'idle' }), COPIED_NOTICE_MS);
    } catch (error) {
      if (disposed) return;
      const reason = error instanceof Error ? error.message : '';
      setCopy({
        phase: 'failed',
        message: reason
          ? format(
              t({
                comment: "reason is the browser's own error text, shown untranslated",
              })`The browser refused clipboard access (${reason}). Select the snippet and copy it.`,
            )
          : format(t`The browser refused clipboard access. Select the snippet and copy it.`),
      });
    }
  };

  return (
    <TelemetryBadgePanel
      saved={saved()}
      draft={draft()}
      loadError={loadError()}
      saving={saving()}
      saveError={saveError()}
      savedNotice={savedNotice()}
      copy={copy()}
      fallbackOrigin={props.origin ?? browserOrigin()}
      onDraftChange={editDraft}
      onSave={() => void save()}
      onCopy={snippet => void copySnippet(snippet)}
    />
  );
}
