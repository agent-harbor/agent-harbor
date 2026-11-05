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
        Organizational topology
      </h2>

      <Show when={props.chart.oracles.length > 0}>
        <div
          class="rounded-lg border border-bdr-subtle bg-surface-hover/20 p-3"
          data-testid="persistent-agents"
        >
          <h3 class="mb-2 text-xs font-semibold uppercase tracking-wider text-secondary">
            Persistent agents
          </h3>
          <ul class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
            <For each={props.chart.oracles}>
              {oracle => (
                <li
                  class="rounded border border-bdr-subtle p-2 text-sm"
                  data-testid={`oracle-${oracle.name}`}
                >
                  <div class="flex flex-wrap items-center gap-2">
                    <span class="font-mono font-medium text-heading">{oracle.name}</span>
                    <span class="rounded bg-surface-hover px-1.5 py-0.5 text-[10px] uppercase text-secondary">
                      {oracle.kind === 'manager' ? 'Manager Agent' : 'Oracle'}
                    </span>
                    <Show when={oracle.consensusVoter}>
                      <span class="rounded bg-purple-900/30 px-1.5 py-0.5 text-[10px] text-purple-300">
                        consensus voter
                      </span>
                    </Show>
                  </div>
                  <div
                    class="mt-1 text-xs text-secondary"
                    data-testid={`oracle-live-${oracle.name}`}
                  >
                    {oracleStatusLine(oracle, props.chart.liveSources.oracleSessions)}
                  </div>
                  <div class="mt-1 text-[11px] text-muted">
                    Declared by {oracle.declaredBy.join(', ')}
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
            This workspace declares no organizational roles.
          </p>
        }
      >
        <div class="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          <For each={groupRolesByDepartment(props.chart.roles)}>
            {group => (
              <div
                role="group"
                aria-label={`${group.department} department`}
                class="rounded-lg border border-bdr-subtle p-3"
                data-testid={`department-${group.department}`}
              >
                <h3 class="mb-2 font-mono text-sm font-semibold uppercase tracking-wide text-heading">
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
                            'border-cyan-400 bg-cyan-500/10': position() !== undefined,
                            'border-bdr-subtle': position() === undefined,
                            'ring-2 ring-brand-primary': isSelected('role', role.id),
                          }}
                          data-testid={`role-node-${role.id}`}
                          data-highlighted={position() !== undefined ? 'true' : 'false'}
                        >
                          <button
                            type="button"
                            class="w-full text-left focus-visible:ring-2 focus-visible:ring-cyan-400"
                            aria-pressed={isSelected('role', role.id)}
                            onClick={() => props.onSelect({ kind: 'role', id: role.id })}
                          >
                            <span class="block text-sm font-medium text-heading">
                              {role.title ?? role.id}
                            </span>
                            <span class="block font-mono text-[11px] text-muted">{role.id}</span>
                          </button>
                          <div class="mt-1 flex flex-wrap gap-1 text-[11px]">
                            <Show when={position() !== undefined}>
                              <span
                                class="rounded bg-cyan-500/30 px-1.5 py-0.5 font-semibold text-cyan-300"
                                data-testid={`chain-position-role-${role.id}`}
                              >
                                #{position()} in escalation
                              </span>
                            </Show>
                            <span
                              class="rounded bg-green-900/30 px-1.5 py-0.5 text-green-300"
                              data-testid={`authority-badge-${role.id}`}
                            >
                              {roleAuthorityLabel(role)}
                            </span>
                            <span
                              class="rounded bg-yellow-900/30 px-1.5 py-0.5 text-yellow-400"
                              data-testid={`envelope-badge-${role.id}`}
                            >
                              {envelopeLabel(role.spendEnvelope)}
                            </span>
                          </div>
                          <ul
                            class="mt-2 flex flex-wrap gap-1"
                            aria-label={`People holding ${role.id}`}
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
                                      class="rounded-full border border-bdr-subtle px-2 py-0.5 text-xs text-secondary hover:text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
                                      classList={{
                                        'bg-brand-primary/20 text-heading': isSelected(
                                          'person',
                                          person.id,
                                        ),
                                        'border-cyan-400': personPosition() !== undefined,
                                      }}
                                      aria-pressed={isSelected('person', person.id)}
                                      data-testid={`person-node-${person.id}`}
                                      onClick={() =>
                                        props.onSelect({ kind: 'person', id: person.id })
                                      }
                                    >
                                      {person.name ?? person.id}
                                      <Show when={personPosition() !== undefined}>
                                        <span class="ml-1 font-semibold text-cyan-300">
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
