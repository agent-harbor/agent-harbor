/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Role / person inspection drawer (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Surface" item 1).
 *
 * Shows the granted `RequestCategory` permissions, the bound communication
 * channels, the spend envelope, a role's spend utilisation this month and the
 * held approval proposals of a role or a person. A role's utilisation comes
 * from `periodSpend` (Spend-Circuit-Breakers M8) as a share of its envelope,
 * never a dollar amount; without it (the ledger was not read), for a person
 * (the ledger records spend by role) and for the proposals held at an
 * escalation gate (no approval-proposal source is joined) the row says "not
 * available" and why instead of showing a number or an empty list that would
 * read as "none".
 */

import { For, Show } from 'solid-js';
import type {
  OrgPersonNode,
  OrgRoleNode,
  WorkspaceOrgChartResponse,
} from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import {
  REQUEST_CATEGORIES,
  envelopeLabel,
  peopleHoldingRole,
  roleUtilisation,
  UTILISATION_NOT_PER_PERSON_MSG,
  type Selection,
} from '~/viewmodel/org-chart-vm';

export interface OrgInspectionDrawerProps {
  chart: WorkspaceOrgChartResponse;
  selection: Selection;
  onClose: () => void;
}

const NOT_AVAILABLE_PROPOSALS = t`Not available: the projection does not include the approval proposals held at escalation gates.`;

const Row = (props: { label: string; testId: string; children: any }) => (
  <div>
    <dt class="text-xs font-semibold uppercase tracking-wider text-secondary">{props.label}</dt>
    <dd class="mt-1 text-sm text-heading" data-testid={props.testId}>
      {props.children}
    </dd>
  </div>
);

/** A role's utilisation: a meter and its words when measured, else the reason. */
const RoleUtilisationLine = (props: { role: OrgRoleNode }) => {
  const utilisation = () => roleUtilisation(props.role);
  const measured = () => {
    const u = utilisation();
    return u.kind === 'measured' ? u : undefined;
  };
  return (
    <>
      <span
        class="mt-1 block text-xs"
        classList={{
          'text-secondary': utilisation().kind === 'measured',
          'text-muted': utilisation().kind !== 'measured',
        }}
        data-testid="drawer-utilisation"
      >
        {utilisation().text}
      </span>
      <Show when={measured()}>
        {m => (
          <div
            class="mt-1 h-1.5 overflow-hidden rounded bg-surface-hover"
            role="progressbar"
            aria-label={format(t`Envelope used this month`)}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={Math.round(m().percent)}
            aria-valuetext={m().text}
            data-testid="drawer-utilisation-meter"
          >
            <div class="h-full bg-status-success" style={{ width: `${m().percent}%` }} />
          </div>
        )}
      </Show>
    </>
  );
};

const RoleDetails = (props: { role: OrgRoleNode; chart: WorkspaceOrgChartResponse }) => {
  const holders = () => peopleHoldingRole(props.chart.people, props.role.id);
  const channels = () => [...new Set(holders().flatMap(person => person.channels))];
  return (
    <dl class="space-y-4">
      <Row label={format(t`Granted request categories`)} testId="drawer-grants">
        <Show
          when={!props.role.grantsAll}
          fallback={
            <span>
              {(() => {
                const categories = REQUEST_CATEGORIES.join(', ');
                return format(
                  t({
                    comment:
                      'categories is a comma-separated list of request category identifiers.',
                  })`All categories (*): ${categories}`,
                );
              })()}
            </span>
          }
        >
          <Show
            when={props.role.grants.length > 0}
            fallback={<span>{format(t({ ctx: 'request categories' })`None`)}</span>}
          >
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
      <Row label={format(t`Held by`)} testId="drawer-holders">
        {holders().length > 0
          ? holders()
              .map(person => person.name ?? person.id)
              .join(', ')
          : format(t`Nobody holds this role`)}
      </Row>
      <Row label={format(t`Bound channels (of the people holding it)`)} testId="drawer-channels">
        {channels().length > 0 ? channels().join(', ') : format(t`No channels bound`)}
      </Row>
      <Row label={format(t`Spend envelope`)} testId="drawer-envelope">
        <span>{envelopeLabel(props.role.spendEnvelope)}</span>
        <RoleUtilisationLine role={props.role} />
      </Row>
      <Row label={format(t`Held approval proposals`)} testId="drawer-proposals">
        <span class="text-xs text-muted">{format(NOT_AVAILABLE_PROPOSALS)}</span>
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
      <Row label={format(t`Roles`)} testId="drawer-person-roles">
        {props.person.roles.join(', ') || format(t`No roles`)}
      </Row>
      <Row
        label={format(t`Granted request categories (through their roles)`)}
        testId="drawer-grants"
      >
        <Show
          when={grants().length > 0}
          fallback={<span>{format(t({ ctx: 'request categories' })`None`)}</span>}
        >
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
      <Row label={format(t`Bound channels`)} testId="drawer-channels">
        {props.person.channels.length > 0
          ? props.person.channels.join(', ')
          : format(t`No channels bound`)}
      </Row>
      <Row label={format(t`Spend envelope`)} testId="drawer-envelope">
        <span>{envelopeLabel(props.person.spendEnvelope)}</span>
        <span class="mt-1 block text-xs text-muted" data-testid="drawer-utilisation">
          {format(UTILISATION_NOT_PER_PERSON_MSG)}
        </span>
      </Row>
      <Row label={format(t`Held approval proposals`)} testId="drawer-proposals">
        <span class="text-xs text-muted">{format(NOT_AVAILABLE_PROPOSALS)}</span>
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
      class="h-full min-h-0 w-full overflow-y-auto p-4"
      aria-labelledby="drawer-heading"
      data-testid="inspection-drawer"
    >
      <div class="mb-4 flex items-start justify-between gap-2">
        <div>
          <p class="text-xs uppercase tracking-wider text-secondary">
            {props.selection.kind === 'role' ? format(t`Role`) : format(t`Person`)}
          </p>
          <h2 id="drawer-heading" class="text-lg font-semibold text-heading" dir="auto">
            {heading()}
          </h2>
        </div>
        <button
          type="button"
          class="rounded p-1 text-secondary hover:text-heading focus-ring"
          aria-label={format(t`Close inspection drawer`)}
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
          {(() => {
            const id = props.selection.id;
            return format(t`${id} is not part of this workspace's organization.`);
          })()}
        </p>
      </Show>
    </aside>
  );
};
