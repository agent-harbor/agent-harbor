/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CredentialsManager component (Credential-Automation M13).
 *
 * Renders the per-executor credential status matrix (urgency / expiry /
 * last-refresh / health), the planner recommendation + available resets, and
 * drives the M12 Refresh-now / Verify / Rotate / Share / Delete / Use-reset
 * actions. A 2FA Factors tab and a Browser Sessions & Profiles tab complete the
 * surface.
 *
 * Each account served with a `limits_summary` (the registry-backed provider,
 * Account-Limits-Dashboard AL7) shows its availability and most constraining
 * window, linking to its card on the Account limits page.
 *
 * The component consumes ONLY the metadata-only `CredentialHealthView` /
 * `CredentialFactorView` / `CredentialBrowserSessionView` shapes — no token,
 * cookie value, seed, or code is ever accepted or displayed (the
 * never-render-secret invariant; see credentials-vm.ts).
 */

import { createSignal, For, Show } from 'solid-js';
import type {
  CredentialHealthView,
  CredentialFactorView,
  CredentialBrowserSessionView,
  CredentialLimitsSummary,
} from '@agent-harbor/rest-client';

import { toLimitsSummaryModel, type LimitTone } from '../../viewmodel/account-limits-vm';
import {
  toCredentialRenderModel,
  toFactorRenderModel,
  getAgentTypeIcon,
  migratabilityLabel,
  isSessionMigratable,
  type UrgencySeverity,
} from '../../viewmodel/credentials-vm';

// =============================================================================
// Props
// =============================================================================

export interface CredentialsManagerProps {
  /** Per-executor credential health (metadata only; never plaintext). */
  credentials: CredentialHealthView[];
  /** Enrolled 2FA factors, keyed by credential id. */
  factorsByCredential?: Record<string, CredentialFactorView[]>;
  /** Captured browser sessions, keyed by credential id (null = none captured). */
  browserSessionsByCredential?: Record<string, CredentialBrowserSessionView | null>;

  /** Re-run the login flow for a credential (optionally a named executor). */
  onRefresh?: (credential: CredentialHealthView, executor?: string) => void;
  /** Probe a credential's live health. */
  onVerify?: (credential: CredentialHealthView) => void;
  /** Rotate a credential (static-key rotation). */
  onRotate?: (credential: CredentialHealthView) => void;
  /** Share a credential across the fleet. */
  onShare?: (credential: CredentialHealthView) => void;
  /** Delete a credential. */
  onDelete?: (credential: CredentialHealthView) => void;
  /** Clear a provider-side usage meter (provider-gated). */
  onUseReset?: (credential: CredentialHealthView) => void;

  /** Enroll a 2FA factor (kind + autonomy only; never a seed/code). */
  onEnrollFactor?: (credential: CredentialHealthView, kind: string, autonomy: string) => void;
  /** Remove an enrolled 2FA factor. */
  onDeleteFactor?: (credential: CredentialHealthView, factorId: string) => void;

  /** Capture/replace a browser session. */
  onCaptureSession?: (credential: CredentialHealthView) => void;
  /** Migrate a captured session to another executor. */
  onMigrateSession?: (credential: CredentialHealthView) => void;
  /** Re-run the interactive login for a browser session. */
  onReLoginSession?: (credential: CredentialHealthView) => void;
}

// =============================================================================
// Constants
// =============================================================================

const SEVERITY_BADGE: Record<UrgencySeverity, string> = {
  ok: 'bg-green-500/10 text-green-400 border-green-500/20',
  info: 'bg-sky-500/10 text-sky-400 border-sky-500/20',
  warn: 'bg-amber-500/10 text-amber-400 border-amber-500/20',
  critical: 'bg-red-500/10 text-red-400 border-red-500/20',
};

const SEVERITY_DOT: Record<UrgencySeverity, string> = {
  ok: 'bg-green-400',
  info: 'bg-sky-400',
  warn: 'bg-amber-400',
  critical: 'bg-red-400',
};

const ICON_PATHS: Record<string, string> = {
  bot: 'M12 8V4H8m8 4V4h4M5 12H2m20 0h-3M7 20v-2a2 2 0 0 1 2-2h6a2 2 0 0 1 2 2v2M12 12a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z',
  cpu: 'M18 12h2m-2 4h2M2 12h2m-2-4h2M7 2v2m4-2v2m4-2v2m4 14v2m-4 0v2m-4 0v2m-4 0v2M6 6h12v12H6z',
  sparkles:
    'M12 3l1.5 4.5L18 9l-4.5 1.5L12 15l-1.5-4.5L6 9l4.5-1.5L12 3Zm6 8l1 3 3 1-3 1-1 3-1-3-3-1 3-1 1-3Z',
  github:
    'M15 22v-4a4.8 4.8 0 0 0-1-3.5c3 0 6-2 6-5.5.08-1.25-.27-2.48-1-3.5.28-1.15.28-2.35 0-3.5 0 0-1 0-3 1.5-2.64-.5-5.36-.5-8 0C6 2 5 2 5 2c-.3 1.15-.3 2.35 0 3.5A5.4 5.4 0 0 0 4 9c0 3.5 3 5.5 6 5.5-.39.49-.68 1.05-.85 1.65S8.93 17.38 9 18v4',
  key: 'M21 2l-2 2m-7.61 7.61a5.5 5.5 0 1 1-7.778 7.778 5.5 5.5 0 0 1 7.777-7.777Zm0 0L15.5 7.5m0 0 3 3L22 7l-3-3m-3.5 3.5L19 4',
};

const FACTOR_KINDS: Array<{ value: string; label: string }> = [
  { value: 'totp', label: 'Authenticator (TOTP)' },
  { value: 'passkey', label: 'Passkey' },
  { value: 'email', label: 'Email code' },
];

const AUTONOMY_LEVELS: Array<{ value: string; label: string }> = [
  { value: 'stored-factors', label: 'Stored factors (autonomous)' },
  { value: 'human-approve', label: 'Human approves each use' },
  { value: 'human-always', label: 'Human always (never autonomous)' },
];

type Tab = 'status' | 'factors' | 'sessions';

const LIMIT_TONE_BADGE: Record<LimitTone, string> = {
  ok: 'border-status-success/40 bg-status-success/10 text-status-success',
  warning: 'border-status-warning/40 bg-status-warning/10 text-status-warning',
  limited: 'border-status-error/40 bg-status-error/10 text-status-error',
  unknown: 'border-bdr bg-surface-inset text-secondary',
};

/**
 * An account's usage-limit summary (Account-Limits-Dashboard AL7): its
 * availability and most constraining window, in the dashboard's wording,
 * linking to the account's card there.
 */
function LimitsSummaryLink(props: { summary: CredentialLimitsSummary; credentialId: string }) {
  const model = () => toLimitsSummaryModel(props.summary, Date.now());
  return (
    <a
      href={model().href}
      class={`rounded-full border px-2 py-0.5 text-[11px] font-medium transition-opacity hover:opacity-80 ${LIMIT_TONE_BADGE[model().availability.tone]}`}
      data-testid={`limits-summary-${props.credentialId}`}
      data-state={model().availability.state}
      title="Open this account on the Account limits page"
    >
      {model().availability.label}
      <Show when={model().worstWindow}>
        {worst => (
          <span data-testid={`limits-summary-window-${props.credentialId}`}>
            {' · '}
            {worst().label} {worst().percentLabel}
          </span>
        )}
      </Show>
    </a>
  );
}

// =============================================================================
// Component
// =============================================================================

export const CredentialsManager = (props: CredentialsManagerProps) => {
  const [tab, setTab] = createSignal<Tab>('status');

  const models = () => props.credentials.map(toCredentialRenderModel);
  const credById = (id: string) => props.credentials.find(c => c.id === id);

  const tabButton = (id: Tab, label: string) => (
    <button
      type="button"
      role="tab"
      aria-selected={tab() === id}
      data-testid={`credentials-tab-${id}`}
      class={`rounded-lg px-3 py-1.5 text-xs font-medium transition-colors ${
        tab() === id
          ? 'bg-brand-primary text-black'
          : 'text-secondary hover:bg-surface-hover hover:text-heading'
      }`}
      onClick={() => setTab(id)}
    >
      {label}
    </button>
  );

  return (
    <div class="space-y-4" data-testid="credentials-manager">
      {/* Header + tabs */}
      <div class="flex items-center justify-between">
        <div>
          <h3 class="font-mono text-sm font-semibold text-heading">Credentials &amp; Sessions</h3>
          <p class="mt-0.5 text-xs text-muted">
            Per-executor health, 2FA factors, and browser sessions for agent authentication.
          </p>
        </div>
        <div class="flex items-center gap-1" role="tablist">
          {tabButton('status', 'Status')}
          {tabButton('factors', '2FA Factors')}
          {tabButton('sessions', 'Browser Sessions')}
        </div>
      </div>

      {/* Empty state */}
      <Show
        when={props.credentials.length > 0}
        fallback={
          <div
            class="rounded-lg border border-bdr-subtle bg-surface-card px-4 py-12 text-center"
            data-testid="credentials-empty"
          >
            <p class="text-sm text-muted">No credentials stored</p>
            <p class="mt-1 text-xs text-muted opacity-60">
              Add an agent account to see its per-executor health here.
            </p>
          </div>
        }
      >
        {/* ================= STATUS MATRIX ================= */}
        <Show when={tab() === 'status'}>
          <div class="space-y-4" data-testid="credentials-matrix">
            <For each={models()}>
              {model => (
                <div
                  class="overflow-hidden rounded-lg border border-bdr-subtle"
                  data-testid={`credential-${model.id}`}
                >
                  {/* Credential header row */}
                  <div class="flex flex-wrap items-center justify-between gap-2 border-b border-bdr-subtle bg-surface-card/50 px-4 py-2.5">
                    <div class="flex items-center gap-2.5">
                      <svg
                        class="h-4 w-4 text-muted shrink-0"
                        fill="none"
                        viewBox="0 0 24 24"
                        stroke="currentColor"
                        stroke-width="2"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          d={ICON_PATHS[getAgentTypeIcon(model.agent)] ?? ICON_PATHS['key']}
                        />
                      </svg>
                      <span class="font-medium text-heading">{model.agent}</span>
                      <span class="text-xs text-secondary">{model.account}</span>
                      <span class="rounded border border-bdr-subtle px-1.5 py-0.5 text-[10px] uppercase tracking-wide text-muted">
                        {model.kindLabel}
                      </span>
                      <Show when={credById(model.id)?.limits_summary}>
                        {summary => (
                          <LimitsSummaryLink summary={summary()} credentialId={model.id} />
                        )}
                      </Show>
                    </div>
                    <div class="flex items-center gap-1">
                      <button
                        type="button"
                        class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
                        data-testid={`verify-${model.id}`}
                        onClick={() => {
                          const c = credById(model.id);
                          if (c) props.onVerify?.(c);
                        }}
                      >
                        Verify
                      </button>
                      <button
                        type="button"
                        class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
                        data-testid={`refresh-${model.id}`}
                        onClick={() => {
                          const c = credById(model.id);
                          if (c) props.onRefresh?.(c);
                        }}
                      >
                        Refresh now
                      </button>
                      <button
                        type="button"
                        class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
                        data-testid={`rotate-${model.id}`}
                        onClick={() => {
                          const c = credById(model.id);
                          if (c) props.onRotate?.(c);
                        }}
                      >
                        Rotate
                      </button>
                      <button
                        type="button"
                        class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
                        data-testid={`share-${model.id}`}
                        onClick={() => {
                          const c = credById(model.id);
                          if (c) props.onShare?.(c);
                        }}
                      >
                        Share
                      </button>
                      <button
                        type="button"
                        class="rounded px-2 py-1 text-xs text-red-400 transition-colors hover:bg-red-500/10"
                        data-testid={`delete-${model.id}`}
                        onClick={() => {
                          const c = credById(model.id);
                          if (c) props.onDelete?.(c);
                        }}
                      >
                        Delete
                      </button>
                    </div>
                  </div>

                  {/* Planner recommendation */}
                  <Show when={model.recommendation.action !== 'none'}>
                    <div
                      class="flex items-center justify-between gap-2 border-b border-bdr-subtle bg-amber-500/5 px-4 py-2 text-xs"
                      data-testid={`recommendation-${model.id}`}
                    >
                      <span class="text-secondary">
                        <span class="font-medium text-heading">Recommended:</span>{' '}
                        {model.recommendation.reason}
                      </span>
                    </div>
                  </Show>

                  {/* Reset recommendation */}
                  <Show when={model.reset.recommended}>
                    <div
                      class="flex items-center justify-between gap-2 border-b border-bdr-subtle bg-sky-500/5 px-4 py-2 text-xs"
                      data-testid={`reset-recommendation-${model.id}`}
                    >
                      <span class="text-secondary">{model.reset.reason}</span>
                      <button
                        type="button"
                        class="rounded bg-sky-500/10 px-2 py-1 text-sky-300 transition-colors hover:bg-sky-500/20"
                        data-testid={`use-reset-${model.id}`}
                        onClick={() => {
                          const c = credById(model.id);
                          if (c) props.onUseReset?.(c);
                        }}
                      >
                        Use reset
                      </button>
                    </div>
                  </Show>

                  {/* Per-executor rows */}
                  <table class="w-full text-sm">
                    <thead>
                      <tr class="border-b border-bdr-subtle bg-surface-card/30">
                        <th class="px-4 py-2 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Executor
                        </th>
                        <th class="px-4 py-2 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Urgency
                        </th>
                        <th class="px-4 py-2 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Health
                        </th>
                        <th class="px-4 py-2 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Expiry
                        </th>
                        <th class="px-4 py-2 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Last refresh
                        </th>
                        <th class="px-4 py-2 text-right text-xs font-medium uppercase tracking-wider text-muted">
                          Actions
                        </th>
                      </tr>
                    </thead>
                    <tbody>
                      <For each={model.executors}>
                        {entry => (
                          <tr class="border-b border-bdr-subtle last:border-b-0 bg-surface-card">
                            <td
                              class="px-4 py-2.5 text-secondary"
                              data-testid={`executor-${model.id}`}
                            >
                              {entry.executor}
                            </td>
                            <td class="px-4 py-2.5">
                              <span
                                class={`inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium ${SEVERITY_BADGE[entry.urgency.severity]}`}
                                data-testid={`urgency-${model.id}`}
                                data-severity={entry.urgency.severity}
                              >
                                <span
                                  class={`mr-1.5 h-1.5 w-1.5 rounded-full ${SEVERITY_DOT[entry.urgency.severity]}`}
                                />
                                {entry.urgency.label}
                              </span>
                            </td>
                            <td class="px-4 py-2.5 text-xs text-muted">{entry.healthLabel}</td>
                            <td
                              class="px-4 py-2.5 text-xs text-muted"
                              data-severity={entry.expirySeverity}
                            >
                              {entry.expiresLabel}
                            </td>
                            <td class="px-4 py-2.5 text-xs text-muted">{entry.lastRefreshLabel}</td>
                            <td class="px-4 py-2.5 text-right">
                              <button
                                type="button"
                                class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
                                data-testid={`refresh-executor-${model.id}`}
                                onClick={() => {
                                  const c = credById(model.id);
                                  if (c)
                                    props.onRefresh?.(
                                      c,
                                      entry.executor === 'Shared (fleet-wide)'
                                        ? undefined
                                        : entry.executor,
                                    );
                                }}
                              >
                                Refresh
                              </button>
                            </td>
                          </tr>
                        )}
                      </For>
                    </tbody>
                  </table>
                </div>
              )}
            </For>
          </div>
        </Show>

        {/* ================= 2FA FACTORS ================= */}
        <Show when={tab() === 'factors'}>
          <div class="space-y-4" data-testid="credentials-factors">
            <p class="rounded-lg border border-bdr-subtle bg-surface-card px-4 py-2 text-xs text-muted">
              AH holds the factor material. A seed or one-time code is never displayed here.
            </p>
            <For each={props.credentials}>
              {credential => (
                <FactorsCard
                  credential={credential}
                  factors={props.factorsByCredential?.[credential.id] ?? []}
                  onEnroll={(kind, autonomy) => props.onEnrollFactor?.(credential, kind, autonomy)}
                  onDelete={factorId => props.onDeleteFactor?.(credential, factorId)}
                />
              )}
            </For>
          </div>
        </Show>

        {/* ================= BROWSER SESSIONS ================= */}
        <Show when={tab() === 'sessions'}>
          <div class="space-y-4" data-testid="credentials-sessions">
            <For each={props.credentials}>
              {credential => (
                <SessionCard
                  credential={credential}
                  session={props.browserSessionsByCredential?.[credential.id] ?? null}
                  onCapture={() => props.onCaptureSession?.(credential)}
                  onMigrate={() => props.onMigrateSession?.(credential)}
                  onReLogin={() => props.onReLoginSession?.(credential)}
                />
              )}
            </For>
          </div>
        </Show>
      </Show>
    </div>
  );
};

// =============================================================================
// 2FA Factors card
// =============================================================================

interface FactorsCardProps {
  credential: CredentialHealthView;
  factors: CredentialFactorView[];
  onEnroll: (kind: string, autonomy: string) => void;
  onDelete: (factorId: string) => void;
}

const FactorsCard = (props: FactorsCardProps) => {
  const [kind, setKind] = createSignal(FACTOR_KINDS[0]!.value);
  const [autonomy, setAutonomy] = createSignal(AUTONOMY_LEVELS[0]!.value);

  return (
    <div
      class="overflow-hidden rounded-lg border border-bdr-subtle"
      data-testid={`factors-${props.credential.id}`}
    >
      <div class="flex items-center justify-between border-b border-bdr-subtle bg-surface-card/50 px-4 py-2.5">
        <span class="font-medium text-heading">
          {props.credential.agent}{' '}
          <span class="text-xs text-secondary">{props.credential.account}</span>
        </span>
      </div>

      <div class="space-y-3 p-4">
        <Show
          when={props.factors.length > 0}
          fallback={<p class="text-xs text-muted">No factors enrolled.</p>}
        >
          <ul class="space-y-1">
            <For each={props.factors.map(toFactorRenderModel)}>
              {factor => (
                <li
                  class="flex items-center justify-between rounded border border-bdr-subtle bg-surface-card px-3 py-1.5 text-sm"
                  data-testid={`factor-${props.credential.id}-${factor.id}`}
                >
                  <span class="text-heading">
                    {factor.kindLabel}
                    <span class="ml-2 text-xs text-muted">{factor.autonomy}</span>
                  </span>
                  <button
                    type="button"
                    class="rounded px-2 py-1 text-xs text-red-400 transition-colors hover:bg-red-500/10"
                    onClick={() => props.onDelete(factor.id)}
                  >
                    Remove
                  </button>
                </li>
              )}
            </For>
          </ul>
        </Show>

        <form
          class="flex flex-wrap items-end gap-2"
          data-testid={`enroll-form-${props.credential.id}`}
          onSubmit={e => {
            e.preventDefault();
            props.onEnroll(kind(), autonomy());
          }}
        >
          <label class="text-xs text-muted">
            Factor
            <select
              class="mt-1 block rounded-lg border border-bdr-subtle bg-surface-page px-2 py-1 text-sm text-heading"
              data-testid={`enroll-kind-${props.credential.id}`}
              value={kind()}
              onChange={e => setKind(e.currentTarget.value)}
            >
              <For each={FACTOR_KINDS}>{k => <option value={k.value}>{k.label}</option>}</For>
            </select>
          </label>
          <label class="text-xs text-muted">
            Autonomy
            <select
              class="mt-1 block rounded-lg border border-bdr-subtle bg-surface-page px-2 py-1 text-sm text-heading"
              data-testid={`enroll-autonomy-${props.credential.id}`}
              value={autonomy()}
              onChange={e => setAutonomy(e.currentTarget.value)}
            >
              <For each={AUTONOMY_LEVELS}>{a => <option value={a.value}>{a.label}</option>}</For>
            </select>
          </label>
          <button
            type="submit"
            class="rounded-lg bg-brand-primary px-3 py-1.5 text-xs font-medium text-black transition-colors hover:bg-brand-primary/90"
            data-testid={`enroll-submit-${props.credential.id}`}
          >
            Enroll factor
          </button>
        </form>
      </div>
    </div>
  );
};

// =============================================================================
// Browser Session card
// =============================================================================

interface SessionCardProps {
  credential: CredentialHealthView;
  session: CredentialBrowserSessionView | null;
  onCapture: () => void;
  onMigrate: () => void;
  onReLogin: () => void;
}

const SessionCard = (props: SessionCardProps) => {
  return (
    <div
      class="overflow-hidden rounded-lg border border-bdr-subtle"
      data-testid={`session-${props.credential.id}`}
    >
      <div class="flex items-center justify-between border-b border-bdr-subtle bg-surface-card/50 px-4 py-2.5">
        <span class="font-medium text-heading">
          {props.credential.agent}{' '}
          <span class="text-xs text-secondary">{props.credential.account}</span>
        </span>
        <div class="flex items-center gap-1">
          <button
            type="button"
            class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
            data-testid={`capture-session-${props.credential.id}`}
            onClick={() => props.onCapture()}
          >
            Capture
          </button>
          <button
            type="button"
            class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading disabled:opacity-40"
            data-testid={`migrate-session-${props.credential.id}`}
            disabled={!props.session || !isSessionMigratable(props.session)}
            onClick={() => props.onMigrate()}
          >
            Migrate
          </button>
          <button
            type="button"
            class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
            data-testid={`relogin-session-${props.credential.id}`}
            onClick={() => props.onReLogin()}
          >
            Re-login
          </button>
        </div>
      </div>

      <div class="p-4 text-sm">
        <Show
          when={props.session}
          fallback={<p class="text-xs text-muted">No browser session captured.</p>}
        >
          {session => (
            <dl class="grid grid-cols-2 gap-2 text-xs">
              <dt class="text-muted">Migratability</dt>
              <dd class="text-heading" data-testid={`migratability-${props.credential.id}`}>
                {migratabilityLabel(session().migratability)}
              </dd>
              <dt class="text-muted">Origins</dt>
              <dd class="text-heading">{session().origins.join(', ') || '—'}</dd>
              <dt class="text-muted">Cookies</dt>
              <dd class="text-heading">{session().cookie_count}</dd>
            </dl>
          )}
        </Show>
      </div>
    </div>
  );
};
