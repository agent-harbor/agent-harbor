/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace **Department Connectors** tab (Department SaaS Connectors
 * M6, `specs/Department-SaaS-Connectors.md` "WebUI Surface"). It lists the
 * `saas-connector` and `department-preset` Extensions grouped by department,
 * each connector card showing its vault credential health badge (operator
 * decision R, from `GET /api/v1/extensions/{name}/credential-status`), its
 * access-policy mode, allowed egress hosts and tool tiers, and below them the
 * queue of held write-gated tool calls as proposal cards with their role
 * spend envelope and, on a pending card, **Approve & Execute** / **Reject
 * with Feedback** (operator decision Q).
 *
 * Each connector card opens its **Configure Credentials** wizard
 * (`components/portal/ConfigureCredentialsWizard.tsx`, decision H): the
 * `ah credentials add` command of every declared credential and a Re-check
 * that reloads the badge. The catalog is read-only and the page seals
 * nothing.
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
  type DecideConnectorProposals,
  type ListConnectorProposals,
  type ProposalQueueFilter,
} from '~/viewmodel/connector-proposal-card-vm';
import {
  loadCredentialHealth,
  type CredentialHealth,
  type CredentialHealthBadge,
  type GetExtensionCredentialStatus,
} from '~/viewmodel/connector-credential-health-vm';
import { ConnectorProposalCardView } from './ConnectorProposalCard';
import { ConfigureCredentialsWizard } from '../portal/ConfigureCredentialsWizard';

/** What the tab reads and sends; the default is the live REST client. */
export interface DepartmentConnectorsTabServices extends DepartmentConnectorsServices {
  listConnectorProposals: ListConnectorProposals;
  getExtensionCredentialStatus: GetExtensionCredentialStatus;
  /** Approve & Execute / Reject with Feedback (operator decision Q). */
  decideConnectorProposals: DecideConnectorProposals;
}

/** The live services: the REST client. */
export const liveDepartmentConnectorsServices: DepartmentConnectorsTabServices = {
  listSaasConnectors: () => apiClient.listSaasConnectors(),
  listDepartmentPresets: () => apiClient.listDepartmentPresets(),
  getExtensionCredentialStatus: name => apiClient.getExtensionCredentialStatus(name),
  listConnectorProposals: query =>
    apiClient.listConnectorProposals(query.status ? { status: query.status } : {}),
  decideConnectorProposals: {
    approve: (id, request) => apiClient.approveConnectorProposal(id, request),
    reject: (id, note) => apiClient.rejectConnectorProposal(id, note),
  },
};

const MODE_CLASS: Record<string, string> = {
  'read-only': 'bg-status-success-bg text-status-success-text',
  'write-gated': 'bg-status-waiting-bg text-status-waiting-text',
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

const BADGE_CLASS: Record<CredentialHealthBadge, string> = {
  Connected: 'bg-status-success-bg text-status-success-text',
  'Token Expired': 'bg-status-waiting-bg text-status-waiting-text',
  'Needs Setup': 'bg-status-error-bg text-status-error-text',
};

/** The vault credential health badge, or why there is none. */
function CredentialHealthView(props: {
  name: string;
  health: CredentialHealth | undefined;
  /** The executor credentials the catalog declares, by name. */
  executorCredentials: string[];
}) {
  const badge = () => (props.health?.kind === 'badge' ? props.health.badge : undefined);
  const reason = () => (props.health?.kind === 'unavailable' ? props.health.reason : undefined);
  const rows = () =>
    props.health?.kind === 'badge' || props.health?.kind === 'unavailable'
      ? props.health.credentials
      : [];
  // A server from before `role` reports session credentials only: the
  // executor credentials the catalog declares and its answer omits.
  const unreported = () =>
    props.health?.kind === 'badge'
      ? props.executorCredentials.filter(
          name => !rows().some(row => row.role === 'executor' && row.name === name),
        )
      : [];
  return (
    <div class="mt-2 text-xs" data-testid={`credential-health-${props.name}`}>
      <Show when={props.health === undefined || props.health.kind === 'loading'}>
        <span class="text-muted">Checking credentials…</span>
      </Show>
      {/* A current server lists the executor credentials too, so an empty
          answer is "nothing to set up". A server from before `role` lists
          session credentials only: a connector with only executor
          credentials (QuickBooks, operator option 4) then still has some to
          seal. */}
      <Show when={props.health?.kind === 'none-declared' && props.executorCredentials.length === 0}>
        <span class="text-muted">No credentials needed</span>
      </Show>
      <Show when={props.health?.kind === 'none-declared' && props.executorCredentials.length > 0}>
        <span class="text-muted" data-testid={`credential-executor-only-${props.name}`}>
          No session credentials; executor credentials to seal (this server does not report their
          status): see Configure Credentials
        </span>
      </Show>
      <Show when={badge()}>
        {current => (
          <span
            class={`rounded-full px-2 py-0.5 ${BADGE_CLASS[current()]}`}
            data-testid={`credential-badge-${props.name}`}
          >
            {current()}
          </span>
        )}
      </Show>
      <Show when={reason()}>
        {text => (
          <span
            class="text-status-waiting-text"
            data-testid={`credential-unavailable-${props.name}`}
          >
            Credential status unavailable: {text()}
          </span>
        )}
      </Show>
      <Show when={rows().length > 0}>
        <ul class="mt-1 space-y-0.5 font-mono text-[11px] text-secondary">
          <For each={rows()}>
            {row => (
              <li>
                {row.name} ({row.kind}, {row.role}): {row.state}
                <Show when={row.service}>{service => <span> · service {service()}</span>}</Show>
                <Show when={row.expiresAt}>
                  {expiry => <span> · token expires {expiry()}</span>}
                </Show>
                <Show when={row.intersectedHosts && row.intersectedHosts.length > 0}>
                  <span> · released to {row.intersectedHosts!.join(', ')}</span>
                </Show>
                <Show when={row.problem}>
                  {problem => <span class="text-status-waiting-text"> · {problem()}</span>}
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Show when={unreported().length > 0}>
        <p
          class="mt-1 text-[11px] text-status-waiting-text"
          data-testid={`credential-executor-unreported-${props.name}`}
        >
          This server does not report the executor credentials ({unreported().join(', ')}): see
          Configure Credentials
        </p>
      </Show>
    </div>
  );
}

function ConnectorCardView(props: {
  card: ConnectorCard;
  getCredentialStatus: GetExtensionCredentialStatus;
}) {
  const card = () => props.card;
  const [health, { refetch }] = createResource(
    () => card().name,
    name => loadCredentialHealth(props.getCredentialStatus, name),
  );
  const [wizardOpen, setWizardOpen] = createSignal(false);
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
      <CredentialHealthView
        name={card().name}
        health={health.latest}
        executorCredentials={card().executorCredentials.map(credential => credential.name)}
      />
      <button
        type="button"
        class="btn btn-secondary btn-sm mt-2"
        aria-expanded={wizardOpen()}
        aria-controls={`configure-credentials-${card().name}`}
        onClick={() => setWizardOpen(open => !open)}
        data-testid={`configure-credentials-open-${card().name}`}
      >
        Configure Credentials
      </button>
      <Show when={wizardOpen()}>
        <ConfigureCredentialsWizard
          card={card()}
          health={health.latest}
          rechecking={health.loading}
          onRecheck={() => void refetch()}
          onClose={() => setWizardOpen(false)}
        />
      </Show>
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
              tone="bg-status-waiting-bg text-status-waiting-text"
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
              tone="bg-status-error-bg text-status-error-text"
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
      class="rounded-xl border border-brand-primary/40 bg-surface-overlay p-4"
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

function GroupView(props: {
  group: DepartmentGroup;
  getCredentialStatus: GetExtensionCredentialStatus;
}) {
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
        <For each={props.group.connectors}>
          {card => (
            <ConnectorCardView card={card} getCredentialStatus={props.getCredentialStatus} />
          )}
        </For>
      </div>
    </section>
  );
}

function ProposalQueue(props: { list: ListConnectorProposals; decide: DecideConnectorProposals }) {
  const [filter, setFilter] = createSignal<ProposalQueueFilter>('pending');
  const [queue, { refetch }] = createResource(filter, current =>
    loadProposalQueue(props.list, current),
  );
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
            class="rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-xs text-heading focus-visible:ring-2 focus-visible:ring-brand-primary"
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
              <p role="alert" class="text-xs text-status-error-text">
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
                {card => (
                  <ConnectorProposalCardView
                    card={card}
                    decide={props.decide}
                    onSettled={reload => {
                      if (reload) void refetch();
                    }}
                  />
                )}
              </For>
            </div>
          );
        }}
      </Show>
    </section>
  );
}

export function DepartmentConnectors(props: { services?: DepartmentConnectorsTabServices }) {
  const services = () => props.services ?? liveDepartmentConnectorsServices;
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
          <p role="alert" class="text-sm text-status-error-text">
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
                <ul
                  class="space-y-0.5 text-xs text-status-waiting-text"
                  data-testid="catalog-problems"
                >
                  <For each={state().problems}>{problem => <li>{problem}</li>}</For>
                </ul>
              </Show>
              <For
                each={state().groups}
                fallback={<p class="text-sm text-secondary">No department connectors offered.</p>}
              >
                {group => (
                  <GroupView
                    group={group}
                    getCredentialStatus={name => services().getExtensionCredentialStatus(name)}
                  />
                )}
              </For>
            </>
          )}
        </Show>
      </Show>
      <ProposalQueue
        list={query => services().listConnectorProposals(query)}
        decide={services().decideConnectorProposals}
      />
    </div>
  );
}
