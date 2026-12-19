/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Share-Policy Editor (Session-Sharing M11 — commercial-only chrome).
 *
 * A thin **Feature-Slot** shell for the hosted platform's per-tenant
 * `share_policy` editor: the **scope ceiling** any member may mint, and the
 * explicit **"Anyone with the link"** opt-in (which enterprise tenants may forbid
 * or require to carry a mandatory TTL). On a single-server open-source
 * deployment this ceiling is an operator config (`sharing.max-scope`) rather than
 * a multi-tenant boundary, so the tenant-wide editor is a commercial affordance.
 *
 * Per the WebUI Feature-Slots pattern, when the `sessionSharingPolicy`
 * capability is absent (open-source / local build) the slot degrades to an
 * {@link UpgradeCTA}. The open-source Share control still enforces the operator's
 * configured ceiling server-side; only the tenant-wide policy editor is gated.
 */

import { For, type JSX } from 'solid-js';
import type { ShareScope } from '~/lib/api';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

import { PlatformOnly } from './PlatformOnly';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

const SCOPE_ORDER: ShareScope[] = ['org_members', 'signed_in', 'anyone_with_link'];

const SCOPE_LABEL: Record<ShareScope, Msg> = {
  org_members: t`People in your org`,
  signed_in: t`Signed-in users`,
  anyone_with_link: t`Anyone with the link`,
};

export interface TenantSharePolicyEditorProps {
  /** The current tenant-wide maximum mintable scope. */
  maxScope?: ShareScope;
  /** Whether "Anyone with the link" is enabled for the tenant. */
  anyoneWithLinkEnabled?: boolean;
  /** Called when an admin changes the ceiling (wired by the commercial host). */
  onChangeMaxScope?: (scope: ShareScope) => void;
  /** Called when an admin toggles the "Anyone with the link" opt-in. */
  onToggleAnyoneWithLink?: (enabled: boolean) => void;
}

export function TenantSharePolicyEditor(props: TenantSharePolicyEditorProps): JSX.Element {
  return (
    <PlatformOnly feature="sessionSharingPolicy" featureLabel={format(t`Tenant share policy`)}>
      <div
        class={`rounded-lg border ${SESSION_CARD_SURFACE} p-4`}
        data-testid="tenant-share-policy-editor"
      >
        <div class="mb-2 text-[10px] font-semibold uppercase tracking-wider text-muted">
          {format(t`Tenant share policy`)}
        </div>

        <label class="mb-1 block text-xs text-secondary">
          {format(t`Maximum audience any member may mint`)}
        </label>
        <select
          class="w-full rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none"
          value={props.maxScope ?? 'signed_in'}
          onInput={e => props.onChangeMaxScope?.(e.currentTarget.value as ShareScope)}
          data-testid="tenant-share-policy-max-scope"
        >
          <For each={SCOPE_ORDER}>{s => <option value={s}>{format(SCOPE_LABEL[s])}</option>}</For>
        </select>

        <label class="mt-3 flex items-center gap-2 text-xs text-secondary">
          <input
            type="checkbox"
            checked={props.anyoneWithLinkEnabled ?? false}
            onChange={e => props.onToggleAnyoneWithLink?.(e.currentTarget.checked)}
            data-testid="tenant-share-policy-anyone-toggle"
          />
          {format(t`Allow "Anyone with the link" (explicit opt-in)`)}
        </label>
        <p class="mt-2 text-[10px] text-muted">
          {format(
            t`The ceiling caps every share minted in this tenant. Enabling "Anyone with the link" is an explicit opt-in and can be forbidden or TTL-limited by enterprise policy.`,
          )}
        </p>
      </div>
    </PlatformOnly>
  );
}

export default TenantSharePolicyEditor;
