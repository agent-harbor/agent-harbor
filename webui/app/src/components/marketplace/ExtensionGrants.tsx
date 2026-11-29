/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Extension approval screen (M9d; `specs/Extensions.md` § Capability-bearing
 * parts and grants, `specs/Intents.md` § Capabilities, "Approving").
 *
 * - `install`: each capability-bearing part's requests, intent forms first,
 *   every one ticked. Unticking a request narrows the part's approval;
 *   "Deny" approves nothing of the part; a required request unticked marks
 *   the part as one that will not load (`grant-blocked`). Install sends the
 *   approvals (`POST /api/v1/extensions/install`).
 * - `installed`: what the organization approved for each part and the part's
 *   state; each approved request can be revoked on its own
 *   (`POST /api/v1/extensions/{name}/grants/revoke`), a request not approved
 *   can be approved, and a part can be approved whole or denied
 *   (`PUT /api/v1/extensions/{name}/grants`).
 *
 * The screen is presentational: the page owns the requests and passes the
 * server's answer back in.
 */

import { For, Show, createSignal } from 'solid-js';
import type {
  CapabilityAccessDocument,
  ExtensionPartApproval,
  ExtensionPartGrant,
  ExtensionPartType,
} from '@agent-harbor/rest-client';

/** A part and one of its requests, as a denial the install screen starts with. */
export interface DeniedRequest {
  partType: ExtensionPartType;
  partId: string;
  access: CapabilityAccessDocument;
}

export interface ExtensionGrantsProps {
  mode: 'install' | 'installed';
  extension: string;
  version: string;
  publisher?: string | undefined;
  parts: ExtensionPartGrant[];
  /** A request is in flight. */
  busy?: boolean | undefined;
  /** The server's reason the last change was refused. */
  error?: string | undefined;
  /** Install mode: requests unticked from the start. */
  initialDenied?: DeniedRequest[];
  /** Install mode: install with these approvals. */
  onInstall?: (approvals: ExtensionPartApproval[]) => void;
  /** Install mode: leave without installing. */
  onCancel?: () => void;
  /** Installed mode: a part's approval becomes exactly `approval.approved`. */
  onSetApproval?: (approval: ExtensionPartApproval) => void;
  /** Installed mode: revoke one grant. */
  onRevoke?: (
    partType: ExtensionPartType,
    partId: string,
    access: CapabilityAccessDocument,
  ) => void;
}

/** A stable key for one access. */
export function accessKey(access: CapabilityAccessDocument): string {
  const scope = Object.keys(access.scope)
    .sort()
    .map(key => `${key}=${JSON.stringify(access.scope[key])}`)
    .join(',');
  return `${access.name}|${scope}`;
}

const isIntent = (access: CapabilityAccessDocument) => access.name.startsWith('intent.');

/** What a request lets the part do, in the words the install prompt uses. */
export function describeAccess(access: CapabilityAccessDocument): string {
  const scope = access.scope as Record<string, unknown>;
  const sessions =
    scope['sessions'] === 'viewed'
      ? 'only the session its widget shows'
      : scope['sessions'] === 'any'
        ? 'any session'
        : undefined;
  switch (access.name) {
    case 'intent.session.open-popup':
      return `Open a session's status-row popup — ${sessions ?? 'sessions'}`;
    case 'intent.account.switch':
      return `Switch a session's account, after you confirm — ${sessions ?? 'sessions'}`;
    case 'intent.open-page':
      return `Open a page: ${String(scope['id'] ?? '')}`;
    case 'intent.input-command.prepare':
      return `Prepare an input command: ${String(scope['id'] ?? '')}`;
    case 'packaged-code.execute':
      return 'Run its packaged code';
    case 'network.connect':
      return `Connect to ${String(scope['host'] ?? '')}:${String(scope['port'] ?? '')}`;
    default: {
      const { kind: _kind, ...rest } = scope;
      const detail = Object.keys(rest).length > 0 ? ` ${JSON.stringify(rest)}` : '';
      return `${access.name}${detail}`;
    }
  }
}

const partLabel = (part: ExtensionPartGrant) =>
  part.pluginId
    ? `${part.partType} ${part.partId} (plugin ${part.pluginId})`
    : `${part.partType} ${part.partId}`;

const partKey = (part: { partType: string; partId: string }) => `${part.partType}:${part.partId}`;

/** Intent forms first, then the other requests, each group in request order. */
const ordered = (requested: CapabilityAccessDocument[]) => [
  ...requested.filter(isIntent),
  ...requested.filter(access => !isIntent(access)),
];

export function ExtensionGrants(props: ExtensionGrantsProps) {
  // Install mode: what is ticked, by part, as access keys.
  const initial = new Map<string, Set<string>>();
  for (const part of props.parts) {
    const denied = new Set(
      (props.initialDenied ?? [])
        .filter(d => partKey(d) === partKey(part))
        .map(d => accessKey(d.access)),
    );
    initial.set(
      partKey(part),
      new Set(part.requested.map(accessKey).filter(key => !denied.has(key))),
    );
  }
  const [ticked, setTicked] = createSignal(initial);

  const isTicked = (part: ExtensionPartGrant, access: CapabilityAccessDocument) =>
    ticked().get(partKey(part))?.has(accessKey(access)) ?? false;

  const toggle = (part: ExtensionPartGrant, access: CapabilityAccessDocument) => {
    const next = new Map(ticked());
    const set = new Set(next.get(partKey(part)) ?? []);
    const key = accessKey(access);
    if (set.has(key)) set.delete(key);
    else set.add(key);
    next.set(partKey(part), set);
    setTicked(next);
  };

  const setPart = (part: ExtensionPartGrant, all: boolean) => {
    const next = new Map(ticked());
    next.set(partKey(part), new Set(all ? part.requested.map(accessKey) : []));
    setTicked(next);
  };

  const willBlock = (part: ExtensionPartGrant) =>
    part.required.some(access => !isTicked(part, access));

  const approvals = (): ExtensionPartApproval[] =>
    props.parts
      .map(part => ({
        partType: part.partType,
        partId: part.partId,
        approved: part.requested.filter(access => isTicked(part, access)),
      }))
      .filter(approval => approval.approved.length > 0);

  const isApproved = (part: ExtensionPartGrant, access: CapabilityAccessDocument) =>
    part.approved.some(approved => accessKey(approved) === accessKey(access));

  return (
    <div class="mx-auto max-w-3xl space-y-4 px-4 py-6" data-testid="extension-grants">
      <div>
        <h1 class="text-xl font-semibold text-heading">
          {props.mode === 'install' ? `Install ${props.extension}` : `${props.extension} grants`}
        </h1>
        <p class="mt-1 text-sm text-secondary">
          v{props.version}
          <Show when={props.publisher}> · signed by {props.publisher}</Show>
          {props.mode === 'install'
            ? ' · Approve what each part may do. A request you untick is denied.'
            : ' · What the organization approved for each part.'}
        </p>
      </div>

      <Show when={props.error}>
        <div
          role="alert"
          class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-sm text-danger"
          data-testid="extension-grants-error"
        >
          {props.error}
        </div>
      </Show>

      <For each={props.parts}>
        {part => (
          <section
            class="rounded-xl border border-default bg-surface-overlay p-4"
            data-testid={`grants-part-${partKey(part)}`}
            aria-label={partLabel(part)}
          >
            <div class="flex items-start justify-between gap-3">
              <div>
                <p class="text-sm font-medium text-heading">{partLabel(part)}</p>
                <Show when={props.mode === 'installed' && part.state}>
                  <span
                    class={`mt-1 inline-block rounded-full px-2 py-0.5 text-xs ${
                      part.state === 'granted'
                        ? 'bg-brand/20 text-brand'
                        : 'bg-warning/20 text-warning'
                    }`}
                    data-testid={`grants-state-${partKey(part)}`}
                  >
                    {part.state}
                  </span>
                </Show>
                <Show when={props.mode === 'install' && willBlock(part)}>
                  <p
                    class="mt-1 text-xs text-warning"
                    data-testid={`grants-will-block-${partKey(part)}`}
                  >
                    A required request is denied: this part will be installed grant-blocked and will
                    not load.
                  </p>
                </Show>
                <Show when={props.mode === 'installed' && part.missingRequired.length > 0}>
                  <p class="mt-1 text-xs text-warning">
                    Missing: {part.missingRequired.map(describeAccess).join('; ')}
                  </p>
                </Show>
              </div>
              <div class="flex shrink-0 gap-2">
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  disabled={props.busy}
                  aria-label={`Approve all of ${partKey(part)}`}
                  onClick={() =>
                    props.mode === 'install'
                      ? setPart(part, true)
                      : props.onSetApproval?.({
                          partType: part.partType,
                          partId: part.partId,
                          approved: part.requested,
                        })
                  }
                >
                  Approve all
                </button>
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  disabled={props.busy}
                  aria-label={`Deny ${partKey(part)}`}
                  onClick={() =>
                    props.mode === 'install'
                      ? setPart(part, false)
                      : props.onSetApproval?.({
                          partType: part.partType,
                          partId: part.partId,
                          approved: [],
                        })
                  }
                >
                  Deny
                </button>
              </div>
            </div>

            <ul class="mt-3 space-y-1.5">
              <For each={ordered(part.requested)}>
                {access => {
                  const required = part.required.some(r => accessKey(r) === accessKey(access));
                  return (
                    <li
                      class="flex items-center justify-between gap-3 text-sm text-primary"
                      data-testid={`grants-request-${partKey(part)}-${access.name}`}
                    >
                      <Show
                        when={props.mode === 'install'}
                        fallback={
                          <>
                            <span>
                              {describeAccess(access)}
                              <Show when={isIntent(access)}>
                                <span class="ml-1.5 rounded bg-accent/15 px-1.5 py-0.5 text-[11px] text-accent">
                                  intent
                                </span>
                              </Show>
                              <Show when={required}>
                                <span class="ml-1.5 text-[11px] text-secondary">required</span>
                              </Show>
                            </span>
                            <Show
                              when={isApproved(part, access)}
                              fallback={
                                <button
                                  type="button"
                                  class="btn btn-secondary btn-sm"
                                  disabled={props.busy}
                                  aria-label={`Approve ${access.name} for ${partKey(part)}`}
                                  onClick={() =>
                                    props.onSetApproval?.({
                                      partType: part.partType,
                                      partId: part.partId,
                                      approved: [...part.approved, access],
                                    })
                                  }
                                >
                                  Approve
                                </button>
                              }
                            >
                              <button
                                type="button"
                                class="btn btn-secondary btn-sm"
                                disabled={props.busy}
                                aria-label={`Revoke ${access.name} for ${partKey(part)}`}
                                onClick={() => props.onRevoke?.(part.partType, part.partId, access)}
                              >
                                Revoke
                              </button>
                            </Show>
                          </>
                        }
                      >
                        <label class="flex items-center gap-2">
                          <input
                            type="checkbox"
                            checked={isTicked(part, access)}
                            disabled={props.busy}
                            aria-label={`${describeAccess(access)} (${partKey(part)})`}
                            onChange={() => toggle(part, access)}
                          />
                          <span>
                            {describeAccess(access)}
                            <Show when={isIntent(access)}>
                              <span class="ml-1.5 rounded bg-accent/15 px-1.5 py-0.5 text-[11px] text-accent">
                                intent
                              </span>
                            </Show>
                            <Show when={required}>
                              <span class="ml-1.5 text-[11px] text-secondary">required</span>
                            </Show>
                          </span>
                        </label>
                      </Show>
                    </li>
                  );
                }}
              </For>
            </ul>
          </section>
        )}
      </For>

      <Show when={props.mode === 'install'}>
        <div class="flex justify-end gap-2">
          <button
            type="button"
            class="btn btn-secondary"
            disabled={props.busy}
            onClick={() => props.onCancel?.()}
          >
            Cancel
          </button>
          <button
            type="button"
            class="rounded-lg border border-brand/50 bg-brand/20 px-4 py-1.5 text-sm font-medium text-brand transition-colors hover:bg-brand/30 disabled:opacity-50"
            disabled={props.busy}
            aria-label={`Install ${props.extension} with these approvals`}
            onClick={() => props.onInstall?.(approvals())}
          >
            {props.busy ? 'Installing…' : 'Install'}
          </button>
        </div>
      </Show>
    </div>
  );
}
