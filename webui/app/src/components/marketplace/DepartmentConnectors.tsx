/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace **Department Connectors** tab (Department SaaS Connectors
 * M6, `specs/Department-SaaS-Connectors.md` "WebUI Surface"). It lists the
 * `saas-connector` and `department-preset` Extensions grouped by department,
 * each connector card showing its access-policy mode, allowed egress hosts
 * and tool tiers, and below them the queue of held write-gated tool calls as
 * read-only proposal cards.
 *
 * Everything here is read-only. Not built, because operator decisions govern
 * them: the vault credential health badge and the "remaining role spend
 * envelope" (decision R), the **Configure Credentials** wizard (decisions H
 * and F), and Approve / Reject actions (decision Q).
 */

import { createResource, createSignal, For, Show } from 'solid-js';
import { apiClient } from '~/lib/api';
import {
  loadDepartmentConnectors,
  type ConnectorCard,
  type DepartmentConnectorsServices,
  type DepartmentGroup,
  type PresetCard,
} from '~/viewmodel/department-connectors-vm';
import {
  loadProposalQueue,
  PROPOSAL_QUEUE_FILTERS,
  type ListConnectorProposals,
  type ProposalQueueFilter,
} from '~/viewmodel/connector-proposal-card-vm';
import { ConnectorProposalCardView } from './ConnectorProposalCard';

/** What the tab reads; the default is the live REST client. */
export interface DepartmentConnectorsTabServices extends DepartmentConnectorsServices {
  listConnectorProposals: ListConnectorProposals;
}

const liveServices: DepartmentConnectorsTabServices = {
  listSaasConnectors: () => apiClient.listSaasConnectors(),
  listDepartmentPresets: () => apiClient.listDepartmentPresets(),
  listConnectorProposals: query =>
    apiClient.listConnectorProposals(query.status ? { status: query.status } : {}),
};

const MODE_CLASS: Record<string, string> = {
  'read-only': 'bg-emerald-400/15 text-emerald-400',
  'write-gated': 'bg-amber-400/15 text-amber-400',
};

function Chips(props: { items: string[]; testId?: string; tone?: string; empty?: string }) {
  return (
    <span class="flex flex-wrap gap-1" data-testid={props.testId}>
      <For
        each={props.items}
        fallback={<span class="text-[11px] text-muted">{props.empty ?? 'none'}</span>}
      >
        {item => (
          <span
            class={`rounded px-1.5 py-0.5 font-mono text-[11px] ${props.tone ?? 'bg-surface-hover text-secondary'}`}
          >
            {item}
          </span>
        )}
      </For>
    </span>
  );
}

function ConnectorCardView(props: { card: ConnectorCard }) {
  const card = () => props.card;
  const mode = () => card().accessMode;
  const titleId = () => `connector-${card().name}-title`;
  return (
    <article
      class="rounded-xl border border-bdr-subtle bg-surface-overlay p-4"
      aria-labelledby={titleId()}
      data-testid={`connector-card-${card().name}`}
    >
      <div class="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h4 id={titleId()} class="text-sm font-medium text-heading">
            {card().title}
          </h4>
          <p class="mt-0.5 font-mono text-[11px] text-muted">
            {card().name} · v{card().version} · {card().department}
            {card().source === 'installed' ? ' · installed' : ' · built-in'}
          </p>
        </div>
        <span
          class={`rounded-full px-2 py-0.5 font-mono text-xs ${MODE_CLASS[mode().mode ?? ''] ?? 'bg-surface-hover text-secondary'}`}
          data-testid={`access-mode-${card().name}`}
          title={
            mode().selectable
              ? `Selected by the ${mode().option} option: ${mode().values.join(' or ')}`
              : 'Fixed by the manifest'
          }
        >
          {mode().mode ?? 'mode not declared'}
          {mode().selectable ? ' (default)' : ''}
        </span>
      </div>
      <p class="mt-1 text-xs text-secondary">{card().description}</p>
      <dl class="mt-2 space-y-1.5 text-xs">
        <div>
          <dt class="text-muted">Allowed egress hosts</dt>
          <dd>
            <Chips items={card().allowedEgressHosts} testId={`egress-${card().name}`} />
          </dd>
        </div>
        <div>
          <dt class="text-muted">Read-only tools ({card().readOnlyTools.length})</dt>
          <dd>
            <Chips items={card().readOnlyTools} testId={`read-tools-${card().name}`} />
          </dd>
        </div>
        <div>
          <dt class="text-muted">Write-gated tools ({card().writeGatedTools.length})</dt>
          <dd>
            <Chips
              items={card().writeGatedTools.map(tool => `${tool.tool} → ${tool.approvalCategory}`)}
              testId={`write-tools-${card().name}`}
              tone="bg-amber-400/10 text-amber-400"
            />
          </dd>
        </div>
        <div>
          <dt class="text-muted">Forbidden tools</dt>
          <dd>
            <Chips
              items={[
                ...card().forbiddenTools,
                ...(card().forbidsAllOtherTools ? ['every other tool'] : []),
              ]}
              testId={`forbidden-tools-${card().name}`}
              tone="bg-red-400/10 text-red-400"
            />
          </dd>
        </div>
      </dl>
    </article>
  );
}

function PresetCardView(props: { card: PresetCard }) {
  const card = () => props.card;
  return (
    <article
      class="rounded-xl border border-cyan-400/40 bg-surface-overlay p-4"
      aria-label={`Preset ${card().title}`}
      data-testid={`preset-card-${card().name}`}
    >
      <p class="text-sm font-medium text-heading">
        {card().title} <span class="font-mono text-[11px] text-muted">--with {card().name}</span>
      </p>
      <p class="mt-1 text-xs text-secondary">{card().description}</p>
      <p class="mt-2 text-[11px] text-muted">Enables:</p>
      <Chips
        items={card().members.map(member =>
          member.listed ? (member.title ?? member.name) : `${member.name} (not offered)`,
        )}
        testId={`preset-members-${card().name}`}
      />
    </article>
  );
}

function GroupView(props: { group: DepartmentGroup }) {
  const headingId = () => `department-group-${props.group.id}`;
  return (
    <section
      aria-labelledby={headingId()}
      class="space-y-2"
      data-testid={`department-group-${props.group.id}`}
    >
      <h3 id={headingId()} class="text-sm font-semibold text-heading">
        {props.group.title}{' '}
        <span class="font-mono text-[11px] font-normal text-muted">
          {props.group.departments.join(', ')}
        </span>
      </h3>
      <For each={props.group.presets}>{card => <PresetCardView card={card} />}</For>
      <div class="grid gap-2 md:grid-cols-2">
        <For each={props.group.connectors}>{card => <ConnectorCardView card={card} />}</For>
      </div>
    </section>
  );
}

function ProposalQueue(props: { list: ListConnectorProposals }) {
  const [filter, setFilter] = createSignal<ProposalQueueFilter>('pending');
  const [queue] = createResource(filter, current => loadProposalQueue(props.list, current));
  return (
    <section aria-labelledby="proposal-queue-title" class="space-y-2" data-testid="proposal-queue">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 id="proposal-queue-title" class="text-sm font-semibold text-heading">
            Held write-gated tool calls
          </h3>
          <p class="text-xs text-secondary">
            Each call runs only once it is approved, exactly as shown.
          </p>
        </div>
        <label class="flex items-center gap-2 text-xs text-secondary">
          Status
          <select
            value={filter()}
            onChange={event => setFilter(event.currentTarget.value as ProposalQueueFilter)}
            class="rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-xs text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
          >
            <For each={PROPOSAL_QUEUE_FILTERS}>
              {option => <option value={option}>{option}</option>}
            </For>
          </select>
        </label>
      </div>
      {/* Keyed: each load produces a new state object, and the branch below
          is chosen from it, so the children re-render for every load. */}
      <Show
        when={queue()}
        keyed
        fallback={<p class="text-xs text-secondary">Loading proposals…</p>}
      >
        {current => {
          if (current.kind === 'unavailable') {
            return (
              <p class="text-xs text-secondary" data-testid="proposal-queue-unavailable">
                This server does not serve connector proposals; they are held only by a single-user
                server.
              </p>
            );
          }
          if (current.kind === 'error') {
            return (
              <p role="alert" class="text-xs text-red-400">
                {current.message}
              </p>
            );
          }
          return (
            <div class="space-y-2">
              <For
                each={current.cards}
                fallback={
                  <p class="text-xs text-secondary" data-testid="proposal-queue-empty">
                    No {filter() === 'all' ? '' : `${filter()} `}proposals.
                  </p>
                }
              >
                {card => <ConnectorProposalCardView card={card} />}
              </For>
            </div>
          );
        }}
      </Show>
    </section>
  );
}

export function DepartmentConnectors(props: { services?: DepartmentConnectorsTabServices }) {
  const services = () => props.services ?? liveServices;
  const [catalog] = createResource(() => loadDepartmentConnectors(services()));
  return (
    <div class="space-y-6" data-testid="department-connectors">
      <p class="text-sm text-secondary">
        Department SaaS connectors and presets, grouped by department. Enable one for a session with{' '}
        <span class="font-mono text-heading">--with &lt;name&gt;</span>. Every tool a connector does
        not list as read-only or write-gated is refused.
      </p>
      <Show
        when={!catalog.error}
        fallback={
          <p role="alert" class="text-sm text-red-400">
            {catalog.error instanceof Error
              ? catalog.error.message
              : 'Failed to load the connector catalog'}
          </p>
        }
      >
        <Show when={catalog()} fallback={<p class="text-sm text-secondary">Loading connectors…</p>}>
          {state => (
            <>
              <Show when={state().problems.length > 0}>
                <ul class="space-y-0.5 text-xs text-amber-400" data-testid="catalog-problems">
                  <For each={state().problems}>{problem => <li>{problem}</li>}</For>
                </ul>
              </Show>
              <For
                each={state().groups}
                fallback={<p class="text-sm text-secondary">No department connectors offered.</p>}
              >
                {group => <GroupView group={group} />}
              </For>
            </>
          )}
        </Show>
      </Show>
      <ProposalQueue list={query => services().listConnectorProposals(query)} />
    </div>
  );
}
