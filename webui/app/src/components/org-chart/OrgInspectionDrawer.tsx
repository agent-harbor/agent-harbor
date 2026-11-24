/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Role / person inspection drawer (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Surface" item 1).
 *
 * Shows the granted `RequestCategory` permissions, the bound communication
 * channels, the spend envelope and the held approval proposals of a role or a
 * person. The projection carries the first three; it does NOT carry per-role
 * spend utilisation (no per-role ledger exists) or the proposals held at an
 * escalation gate (no approval-proposal source is joined), so those two rows say
 * "not available" and why instead of showing a number or an empty list that
 * would read as "none".
 */

import { For, Show } from 'solid-js';
import type {
  OrgPersonNode,
  OrgRoleNode,
  WorkspaceOrgChartResponse,
} from '@agent-harbor/rest-client';

import {
  REQUEST_CATEGORIES,
  envelopeLabel,
  peopleHoldingRole,
  type Selection,
} from '~/viewmodel/org-chart-vm';

export interface OrgInspectionDrawerProps {
  chart: WorkspaceOrgChartResponse;
  selection: Selection;
  onClose: () => void;
}

const NOT_AVAILABLE_UTILISATION =
  'Not available: the projection has no per-role spend ledger, so utilisation of this envelope is unknown.';
const NOT_AVAILABLE_PROPOSALS =
  'Not available: the projection does not include the approval proposals held at escalation gates.';

const Row = (props: { label: string; testId: string; children: any }) => (
  <div>
    <dt class="text-xs font-semibold uppercase tracking-wider text-secondary">{props.label}</dt>
    <dd class="mt-1 text-sm text-heading" data-testid={props.testId}>
      {props.children}
    </dd>
  </div>
);

const RoleDetails = (props: { role: OrgRoleNode; chart: WorkspaceOrgChartResponse }) => {
  const holders = () => peopleHoldingRole(props.chart.people, props.role.id);
  const channels = () => [...new Set(holders().flatMap(person => person.channels))];
  return (
    <dl class="space-y-4">
      <Row label="Granted request categories" testId="drawer-grants">
        <Show
          when={!props.role.grantsAll}
          fallback={<span>All categories (*): {REQUEST_CATEGORIES.join(', ')}</span>}
        >
          <Show when={props.role.grants.length > 0} fallback={<span>None</span>}>
            <ul class="flex flex-wrap gap-1">
              <For each={props.role.grants}>
                {grant => (
                  <li class="rounded bg-status-success-bg px-1.5 py-0.5 font-mono text-xs text-status-success-text">
                    {grant}
                  </li>
                )}
              </For>
            </ul>
          </Show>
        </Show>
      </Row>
      <Row label="Held by" testId="drawer-holders">
        {holders().length > 0
          ? holders()
              .map(person => person.name ?? person.id)
              .join(', ')
          : 'Nobody holds this role'}
      </Row>
      <Row label="Bound channels (of the people holding it)" testId="drawer-channels">
        {channels().length > 0 ? channels().join(', ') : 'No channels bound'}
      </Row>
      <Row label="Spend envelope" testId="drawer-envelope">
        <span>{envelopeLabel(props.role.spendEnvelope)}</span>
        <span class="mt-1 block text-xs text-muted" data-testid="drawer-utilisation">
          {NOT_AVAILABLE_UTILISATION}
        </span>
      </Row>
      <Row label="Held approval proposals" testId="drawer-proposals">
        <span class="text-xs text-muted">{NOT_AVAILABLE_PROPOSALS}</span>
      </Row>
    </dl>
  );
};

const PersonDetails = (props: { person: OrgPersonNode; chart: WorkspaceOrgChartResponse }) => {
  const grants = () => {
    const roles = props.chart.roles.filter(role => props.person.roles.includes(role.id));
    if (roles.some(role => role.grantsAll)) {
      return [...REQUEST_CATEGORIES] as string[];
    }
    return [...new Set(roles.flatMap(role => role.grants))];
  };
  return (
    <dl class="space-y-4">
      <Row label="Roles" testId="drawer-person-roles">
        {props.person.roles.join(', ') || 'No roles'}
      </Row>
      <Row label="Granted request categories (through their roles)" testId="drawer-grants">
        <Show when={grants().length > 0} fallback={<span>None</span>}>
          <ul class="flex flex-wrap gap-1">
            <For each={grants()}>
              {grant => (
                <li class="rounded bg-status-success-bg px-1.5 py-0.5 font-mono text-xs text-status-success-text">
                  {grant}
                </li>
              )}
            </For>
          </ul>
        </Show>
      </Row>
      <Row label="Bound channels" testId="drawer-channels">
        {props.person.channels.length > 0 ? props.person.channels.join(', ') : 'No channels bound'}
      </Row>
      <Row label="Spend envelope" testId="drawer-envelope">
        <span>{envelopeLabel(props.person.spendEnvelope)}</span>
        <span class="mt-1 block text-xs text-muted" data-testid="drawer-utilisation">
          {NOT_AVAILABLE_UTILISATION}
        </span>
      </Row>
      <Row label="Held approval proposals" testId="drawer-proposals">
        <span class="text-xs text-muted">{NOT_AVAILABLE_PROPOSALS}</span>
      </Row>
    </dl>
  );
};

export const OrgInspectionDrawer = (props: OrgInspectionDrawerProps) => {
  const role = () =>
    props.selection.kind === 'role'
      ? props.chart.roles.find(r => r.id === props.selection.id)
      : undefined;
  const person = () =>
    props.selection.kind === 'person'
      ? props.chart.people.find(p => p.id === props.selection.id)
      : undefined;
  const heading = () =>
    role()?.title ?? role()?.id ?? person()?.name ?? person()?.id ?? props.selection.id;
  return (
    <aside
      class="w-full shrink-0 border-l border-bdr-subtle bg-surface-page p-4 lg:w-96"
      aria-labelledby="drawer-heading"
      data-testid="inspection-drawer"
    >
      <div class="mb-4 flex items-start justify-between gap-2">
        <div>
          <p class="text-xs uppercase tracking-wider text-secondary">
            {props.selection.kind === 'role' ? 'Role' : 'Person'}
          </p>
          <h2 id="drawer-heading" class="text-lg font-semibold text-heading">
            {heading()}
          </h2>
        </div>
        <button
          type="button"
          class="rounded p-1 text-secondary hover:text-heading focus-visible:ring-2 focus-visible:ring-brand-primary"
          aria-label="Close inspection drawer"
          data-testid="drawer-close"
          onClick={() => props.onClose()}
        >
          <span aria-hidden="true">×</span>
        </button>
      </div>
      <Show when={role()}>{r => <RoleDetails role={r()} chart={props.chart} />}</Show>
      <Show when={person()}>{p => <PersonDetails person={p()} chart={props.chart} />}</Show>
      <Show when={!role() && !person()}>
        <p class="text-sm text-secondary">
          {props.selection.id} is not part of this workspace's organization.
        </p>
      </Show>
    </aside>
  );
};
