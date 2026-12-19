/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Department & Role Topology Graph (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Surface" item 1).
 *
 * Persistent agents (the Manager Agent and the oracles) sit above one column
 * per department; each column holds the department's role nodes, and each role
 * node carries its authority and spend-envelope badges and the people who hold
 * the role. Role and person nodes are buttons: activating one opens the
 * inspection drawer. When a request category is highlighted, the nodes of its
 * escalation chain carry their 1-based position ("#1" asks first), which is
 * text, not only colour, so the order survives without colour vision.
 */

import { For, Show } from 'solid-js';
import type { WorkspaceOrgChartResponse } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import {
  chainPosition,
  envelopeLabel,
  groupRolesByDepartment,
  oracleStatusLine,
  peopleHoldingRole,
  roleAuthorityLabel,
  type HighlightedChain,
  type Selection,
} from '~/viewmodel/org-chart-vm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

export interface OrgTopologyGraphProps {
  chart: WorkspaceOrgChartResponse;
  highlighted: HighlightedChain | undefined;
  selection: Selection | undefined;
  onSelect: (selection: Selection) => void;
}

export const OrgTopologyGraph = (props: OrgTopologyGraphProps) => {
  const isSelected = (kind: Selection['kind'], id: string) =>
    props.selection?.kind === kind && props.selection.id === id;

  return (
    <section aria-labelledby="org-topology-heading" data-testid="org-topology" class="space-y-4">
      <h2 id="org-topology-heading" class="text-lg font-semibold text-heading">
        {format(t`Organizational topology`)}
      </h2>

      <Show when={props.chart.oracles.length > 0}>
        <div
          class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}
          data-testid="persistent-agents"
        >
          <h3 class="mb-2 text-xs font-semibold uppercase tracking-wider text-secondary">
            {format(t`Persistent agents`)}
          </h3>
          <ul class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
            <For each={props.chart.oracles}>
              {oracle => (
                <li
                  class="rounded bg-surface-hover p-2 text-sm"
                  data-testid={`oracle-${oracle.name}`}
                >
                  <div class="flex flex-wrap items-center gap-2">
                    <span class="font-mono font-medium text-heading" dir="ltr">
                      {oracle.name}
                    </span>
                    <span class="chip chip-neutral">
                      {oracle.kind === 'manager' ? format(t`Manager Agent`) : format(t`Oracle`)}
                    </span>
                    <Show when={oracle.consensusVoter}>
                      <span class="chip chip-queued">{format(t`consensus voter`)}</span>
                    </Show>
                  </div>
                  <div
                    class="mt-1 text-xs text-secondary"
                    data-testid={`oracle-live-${oracle.name}`}
                  >
                    {oracleStatusLine(oracle, props.chart.liveSources.oracleSessions)}
                  </div>
                  <div class="mt-1 text-[11px] text-muted">
                    {(() => {
                      const sources = oracle.declaredBy.join(', ');
                      return format(
                        t({
                          comment:
                            'sources is a comma-separated list of declaration sources such as "practice:spec-index-agent".',
                        })`Declared by ${sources}`,
                      );
                    })()}
                  </div>
                </li>
              )}
            </For>
          </ul>
        </div>
      </Show>

      <Show
        when={props.chart.roles.length > 0}
        fallback={
          <p class="text-sm text-secondary" data-testid="no-roles">
            {format(t`This workspace declares no organizational roles.`)}
          </p>
        }
      >
        <div class="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          <For each={groupRolesByDepartment(props.chart.roles)}>
            {group => (
              <div
                role="group"
                aria-label={(() => {
                  const department = group.department;
                  return format(
                    t({
                      comment: 'department is the name of a department, such as "engineering".',
                    })`${department} department`,
                  );
                })()}
                class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}
                data-testid={`department-${group.department}`}
              >
                <h3 class="mb-2 text-sm font-semibold capitalize text-heading">
                  {group.department}
                </h3>
                <ul class="space-y-2">
                  <For each={group.roles}>
                    {role => {
                      const position = () =>
                        props.highlighted
                          ? chainPosition(props.highlighted.roles, role.id)
                          : undefined;
                      return (
                        <li
                          class="rounded-md border p-2"
                          classList={{
                            'border-brand-primary bg-brand-light': position() !== undefined,
                            'border-transparent bg-surface-hover': position() === undefined,
                            'ring-2 ring-brand-primary': isSelected('role', role.id),
                          }}
                          data-testid={`role-node-${role.id}`}
                          data-highlighted={position() !== undefined ? 'true' : 'false'}
                        >
                          <button
                            type="button"
                            class="w-full text-start focus-ring"
                            aria-pressed={isSelected('role', role.id)}
                            onClick={() => props.onSelect({ kind: 'role', id: role.id })}
                          >
                            <span class="block text-sm font-medium text-heading" dir="auto">
                              {role.title ?? role.id}
                            </span>
                            <span class="block font-mono text-[11px] text-muted" dir="ltr">
                              {role.id}
                            </span>
                          </button>
                          <div class="mt-1 flex flex-wrap gap-1 text-[11px]">
                            <Show when={position() !== undefined}>
                              <span
                                class="chip chip-brand"
                                data-testid={`chain-position-role-${role.id}`}
                              >
                                {(() => {
                                  const rank = position() ?? 0;
                                  return format(
                                    t({
                                      comment:
                                        'rank is the 1-based place of this role in the escalation chain: #1 is asked first.',
                                    })`#${rank} in escalation`,
                                  );
                                })()}
                              </span>
                            </Show>
                            <span
                              class="chip chip-success"
                              data-testid={`authority-badge-${role.id}`}
                            >
                              {roleAuthorityLabel(role)}
                            </span>
                            <span
                              class="chip chip-warning"
                              data-testid={`envelope-badge-${role.id}`}
                            >
                              {envelopeLabel(role.spendEnvelope)}
                            </span>
                          </div>
                          <ul
                            class="mt-2 flex flex-wrap gap-1"
                            aria-label={(() => {
                              const roleId = role.id;
                              return format(t`People holding ${roleId}`);
                            })()}
                          >
                            <For each={peopleHoldingRole(props.chart.people, role.id)}>
                              {person => {
                                const personPosition = () =>
                                  props.highlighted
                                    ? chainPosition(props.highlighted.people, person.id)
                                    : undefined;
                                return (
                                  <li>
                                    <button
                                      type="button"
                                      class="rounded-full border border-bdr-subtle px-2 py-0.5 text-xs text-secondary hover:text-heading focus-ring"
                                      classList={{
                                        'bg-brand-primary/20 text-heading': isSelected(
                                          'person',
                                          person.id,
                                        ),
                                        'border-brand-primary': personPosition() !== undefined,
                                      }}
                                      aria-pressed={isSelected('person', person.id)}
                                      data-testid={`person-node-${person.id}`}
                                      onClick={() =>
                                        props.onSelect({ kind: 'person', id: person.id })
                                      }
                                    >
                                      {person.name ?? person.id}
                                      <Show when={personPosition() !== undefined}>
                                        <span class="ms-1 font-semibold text-brand">
                                          #{personPosition()}
                                        </span>
                                      </Show>
                                    </button>
                                  </li>
                                );
                              }}
                            </For>
                          </ul>
                        </li>
                      );
                    }}
                  </For>
                </ul>
              </div>
            )}
          </For>
        </div>
      </Show>
    </section>
  );
};
