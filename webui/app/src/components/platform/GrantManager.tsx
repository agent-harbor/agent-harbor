/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Third-party grant manager (Third-Party-Web-Integration **M10**, deliverable 1).
 *
 * The platform-UI half of the account surface that lists and revokes BYOS
 * grants **independently of the site that asked for them**. Spec lines 285-289
 * of `platform/specs/Third-Party-Web-Integration.md`:
 *
 * > Grants are **revocable** at any time from the user's Agent Harbor account
 * > (`ah` / platform UI), **independently of the site**.
 *
 * That independence is the point of the whole control. Every other mechanism in
 * the BYOS campaign bounds what a third-party site may do *while the user still
 * consents*; this is the one that lets the user stop consenting without the
 * site's cooperation, and a withdrawal path that needed the third party to
 * cooperate would not be a withdrawal path.
 *
 * ## What this component does NOT decide
 *
 * Nothing about what a grant binds. The six rows, their headings, their
 * explanations and their values all arrive from
 * `platform/crates/ah-platform-api/src/third_party/revocation/admin.rs`
 * (`GrantListing::to_json`), which is also what enforces them. A second copy of
 * "what did I agree to?" living in the browser would be a second answer, free
 * to drift from the enforced one.
 *
 * ## The one decision it DOES make
 *
 * {@link missingBoundThings} / the `grant-manager-incomplete` branch: a grant
 * whose payload is missing any of the six is **refused**, not rendered short.
 *
 * This is not defensive ornament. The user is being asked to decide whether to
 * revoke, and a surface that silently showed four of the six things they agreed
 * to would produce a *confidently wrong* decision — they would conclude the
 * grant does not cover what it in fact covers. A visible refusal is
 * recoverable; a short list is not, because nothing about it looks wrong. The
 * same invariant is enforced independently in the CLI
 * (`crates/ah-cli/src/grants.rs`), because the two surfaces are reached by
 * different users on different days and a single shared check would be a single
 * point of failure for both.
 *
 * Per the WebUI Feature-Slots pattern the whole panel is wrapped in
 * {@link PlatformOnly}: third-party grants exist only where a hosted platform
 * issued them, so in an open-source / local build the slot degrades to an
 * {@link UpgradeCTA} rather than rendering an empty list that would read as
 * "you have no grants".
 */

import { For, Show, createMemo, createSignal, onMount, type JSX } from 'solid-js';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

import { PlatformOnly } from './PlatformOnly';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

/**
 * The six things a grant binds (spec line 261), by the stable ids the platform
 * emits.
 *
 * Mirrors `ConsentedBinding::ALL` in the platform crate. A *client-side
 * expectation*, not a second source of truth: it exists only so the client can
 * tell that something is **missing**. A server that grew a seventh bound thing
 * still renders; a server that stopped sending one of these six is refused,
 * which is the direction that matters.
 */
export const CONSENTED_BINDINGS = [
  'site_identity',
  'consented_origin_set',
  'data_and_tool_scope',
  'subscription_selection',
  'execution_policy',
  'limits',
] as const;

export type ConsentedBindingId = (typeof CONSENTED_BINDINGS)[number];

/** One of the six bound things, as the platform renders it. */
export interface BoundThingRow {
  binding: string;
  title: string;
  explanation: string;
  values: Record<string, unknown>;
}

/** One grant, as the account surface shows it. */
export interface ThirdPartyGrant {
  grant_id: string;
  client_id: string;
  epoch: number;
  status: 'active' | 'suspended' | 'revoked' | string;
  requires_reconsent?: boolean;
  bound: BoundThingRow[];
}

/**
 * Which of the six bound things a payload is missing, in the spec's order.
 *
 * Exported and separately callable rather than inlined into the render, so a
 * test can feed it a payload it must reject and observe exactly which rows it
 * reports — which a "the panel showed a warning" assertion cannot show.
 */
export function missingBoundThings(grant: ThirdPartyGrant): ConsentedBindingId[] {
  const present = new Set((grant.bound ?? []).map(row => row.binding));
  return CONSENTED_BINDINGS.filter(expected => !present.has(expected));
}

/** Render a canonical JSON value compactly. */
function renderValue(value: unknown): string {
  if (typeof value === 'string') return value;
  if (value === null || value === undefined) return format(t`(none)`);
  if (Array.isArray(value) && value.every(item => typeof item === 'string')) {
    return value.join(', ');
  }
  return JSON.stringify(value);
}

function loadErrorText(error: string): string {
  return format(
    t({ comment: 'error is the network or server error' })`Could not load your grants: ${error}`,
  );
}

/** The grant's id, epoch and status (`active`, `suspended`, `revoked`): identifiers, shown as data. */
function grantMetaText(id: string, epoch: number, status: string): string {
  return format(
    t({
      comment: 'id is the grant id; epoch a number; status the platform status identifier',
    })`${id} · epoch ${epoch} · ${status}`,
  );
}

/** The refusal of a grant whose payload misses some bound things (their ids are data). */
function incompleteText(count: number, missing: string): string {
  return format(
    tn(
      'Agent Harbor could not load {$count} of the six things this grant covers ({$missing}), so they are not shown. Revoking is still safe; deciding to keep this grant is not, because you would be judging it from a partial list.',
      'Agent Harbor could not load {$count} of the six things this grant covers ({$missing}), so they are not shown. Revoking is still safe; deciding to keep this grant is not, because you would be judging it from a partial list.',
      { count, missing },
    ),
  );
}

export interface GrantManagerProps {
  /**
   * The grants to show. When omitted the component fetches them itself, which
   * is how it is used in the app; supplying them is how it is server-rendered
   * and how it is tested without a network.
   */
  grants?: ThirdPartyGrant[];
  /**
   * Called when the user confirms a revocation. When omitted the component
   * POSTs to the platform's own endpoint.
   */
  onRevoke?: (grantId: string) => void | Promise<void>;
}

export function GrantManager(props: GrantManagerProps): JSX.Element {
  const [fetched, setFetched] = createSignal<ThirdPartyGrant[] | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  const [revoking, setRevoking] = createSignal<string | null>(null);

  const grants = createMemo(() => props.grants ?? fetched() ?? []);

  onMount(() => {
    if (props.grants) return;
    void (async () => {
      try {
        const response = await fetch('/api/v1/tp/grants', { credentials: 'same-origin' });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const body = (await response.json()) as { grants?: ThirdPartyGrant[] };
        setFetched(body.grants ?? []);
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : String(cause));
      }
    })();
  });

  async function revoke(grantId: string): Promise<void> {
    setRevoking(grantId);
    try {
      if (props.onRevoke) {
        await props.onRevoke(grantId);
        return;
      }
      const grant = grants().find(candidate => candidate.grant_id === grantId);
      // The epoch is taken from the listing the server itself produced rather
      // than from anything the page holds: the M1 contract keys the revoke
      // endpoint's replay cache on `grant+epoch`, so a page-chosen epoch would
      // let a stale retry be replayed.
      await fetch('/api/v1/tp/grant/revoke', {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          grant_id: grantId,
          epoch: grant?.epoch ?? 0,
          reason: 'user_revoked',
        }),
      });
    } finally {
      setRevoking(null);
    }
  }

  return (
    <PlatformOnly feature="thirdPartyGrants" featureLabel={format(t`Third-party grants`)}>
      <section class={`rounded-lg border ${SESSION_CARD_SURFACE} p-4`} data-testid="grant-manager">
        <h2 class="mb-1 text-sm font-semibold text-heading">{format(t`Third-party access`)}</h2>
        <p class="mb-4 text-xs text-muted">
          {format(
            t`Sites you have allowed to run agents on your Agent Harbor account. You can revoke any of them here at any time, without asking the site.`,
          )}
        </p>

        <Show when={error()}>
          <p class="text-xs text-danger" data-testid="grant-manager-error">
            {loadErrorText(error() ?? '')}
          </p>
        </Show>

        <Show when={grants().length === 0 && !error()}>
          <p class="text-xs text-muted" data-testid="grant-manager-empty">
            {format(t`No sites currently have access to your account.`)}
          </p>
        </Show>

        <For each={grants()}>
          {grant => {
            const missing = createMemo(() => missingBoundThings(grant));
            return (
              <article
                class="mb-3 rounded-md border border-bdr p-3 last:mb-0"
                data-testid={`grant-${grant.grant_id}`}
              >
                <header class="mb-2 flex items-start justify-between gap-4">
                  <div>
                    <div class="text-sm font-semibold text-heading" dir="ltr">
                      {grant.client_id}
                    </div>
                    <div class="text-[10px] text-muted">
                      {grantMetaText(grant.grant_id, grant.epoch, grant.status)}
                    </div>
                  </div>
                  <button
                    type="button"
                    class="btn btn-danger btn-sm"
                    data-testid={`grant-revoke-${grant.grant_id}`}
                    disabled={revoking() === grant.grant_id || grant.status === 'revoked'}
                    onClick={() => void revoke(grant.grant_id)}
                  >
                    {revoking() === grant.grant_id ? format(t`Revoking…`) : format(t`Revoke`)}
                  </button>
                </header>

                <Show when={grant.requires_reconsent}>
                  <p
                    class="mb-2 text-xs text-secondary"
                    data-testid={`grant-reconsent-${grant.grant_id}`}
                  >
                    {format(
                      t`This grant is suspended: one of the terms below changed, and it will not work again until you consent to the new terms.`,
                    )}
                  </p>
                </Show>

                {/*
                  The refusal branch. A grant that cannot be described in full is
                  NOT rendered short — see the module docs for why a partial list
                  is worse than a visible refusal.
                */}
                <Show
                  when={missing().length === 0}
                  fallback={
                    <p
                      class="text-xs text-danger"
                      data-testid={`grant-incomplete-${grant.grant_id}`}
                    >
                      {incompleteText(missing().length, missing().join(', '))}
                    </p>
                  }
                >
                  <dl class="space-y-2">
                    <For each={grant.bound}>
                      {row => (
                        <div data-testid={`grant-${grant.grant_id}-${row.binding}`}>
                          <dt class="text-[11px] font-semibold text-heading" dir="auto">
                            {row.title}
                          </dt>
                          <dd class="text-[10px] text-muted" dir="auto">
                            {row.explanation}
                          </dd>
                          <For each={Object.entries(row.values ?? {})}>
                            {([name, value]) => (
                              <dd class="text-[11px] text-secondary" dir="ltr">
                                <span class="text-muted">{name}:</span> {renderValue(value)}
                              </dd>
                            )}
                          </For>
                        </div>
                      )}
                    </For>
                  </dl>
                </Show>
              </article>
            );
          }}
        </For>
      </section>
    </PlatformOnly>
  );
}

export default GrantManager;
