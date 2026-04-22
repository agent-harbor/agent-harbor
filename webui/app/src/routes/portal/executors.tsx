/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Managed Executors Page (M11)
 *
 * Two-tab layout: Active Executors and History. Users can provision new
 * executors, stop/start/terminate active ones, and review terminated
 * executor history with total runtime and cost.
 */

import { createSignal, createMemo, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  getStatusColor,
  getStatusLabel,
  canStop,
  canStart,
  canTerminate,
  calculateUptime,
  calculateRunningCost,
  formatMachineClassSpec,
  formatHourlyRate,
  validateProvisionForm,
  type ExecutorTab,
} from '@agent-harbor/platform/src/viewmodel/executors-vm';
import { formatCurrency } from '@agent-harbor/platform/src/viewmodel/billing-vm';
import { apiClient } from '~/lib/api';
import type { ManagedExecutor, MachineClass, ProvisionExecutorRequest } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once org context is wired
// =============================================================================

const MOCK_ORG_ID = 'org-1';

const MOCK_MACHINE_CLASSES: MachineClass[] = [
  {
    id: 'mc-small',
    name: 'Small',
    vcpus: 2,
    ramGb: 4,
    storageGb: 50,
    storageType: 'SSD',
    hourlyRateCents: 25,
    availableOs: ['ubuntu-22.04', 'debian-12'],
    availableRegions: ['us-east-1', 'eu-west-1'],
  },
  {
    id: 'mc-medium',
    name: 'Medium',
    vcpus: 4,
    ramGb: 16,
    storageGb: 100,
    storageType: 'SSD',
    hourlyRateCents: 50,
    availableOs: ['ubuntu-22.04', 'debian-12', 'ubuntu-24.04'],
    availableRegions: ['us-east-1', 'us-west-2', 'eu-west-1'],
  },
  {
    id: 'mc-large',
    name: 'Large',
    vcpus: 8,
    ramGb: 32,
    storageGb: 500,
    storageType: 'NVMe',
    hourlyRateCents: 200,
    availableOs: ['ubuntu-22.04', 'ubuntu-24.04'],
    availableRegions: ['us-east-1', 'us-west-2'],
  },
];

const INITIAL_EXECUTORS: ManagedExecutor[] = [
  {
    id: 'exec-1',
    machineClass: 'mc-medium',
    os: 'ubuntu-22.04',
    region: 'us-east-1',
    name: 'Dev Build Server',
    status: 'running',
    provisionedAt: '2026-04-16T08:00:00Z',
    terminatedAt: null,
    hourlyRateCents: 50,
    createdAt: '2026-04-16T07:55:00Z',
  },
  {
    id: 'exec-2',
    machineClass: 'mc-small',
    os: 'debian-12',
    region: 'eu-west-1',
    name: null,
    status: 'provisioning',
    provisionedAt: null,
    terminatedAt: null,
    hourlyRateCents: 25,
    createdAt: '2026-04-16T12:00:00Z',
  },
  {
    id: 'exec-3',
    machineClass: 'mc-large',
    os: 'ubuntu-22.04',
    region: 'us-west-2',
    name: 'CI Runner',
    status: 'stopped',
    provisionedAt: '2026-04-15T10:00:00Z',
    terminatedAt: null,
    hourlyRateCents: 200,
    createdAt: '2026-04-15T09:50:00Z',
  },
  {
    id: 'exec-4',
    machineClass: 'mc-small',
    os: 'ubuntu-22.04',
    region: 'us-east-1',
    name: 'Test Runner',
    status: 'terminated',
    provisionedAt: '2026-04-14T09:00:00Z',
    terminatedAt: '2026-04-14T17:30:00Z',
    hourlyRateCents: 25,
    createdAt: '2026-04-14T08:55:00Z',
  },
];

// =============================================================================
// Helpers
// =============================================================================

function statusBadgeClasses(color: string): string {
  switch (color) {
    case 'green':
      return 'bg-green-900/40 text-green-400 border-green-700';
    case 'yellow':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    case 'red':
      return 'bg-red-900/40 text-red-400 border-red-700';
    default:
      return 'bg-surface-hover text-secondary border-default';
  }
}

function getMachineClassName(classId: string): string {
  const mc = MOCK_MACHINE_CLASSES.find(m => m.id === classId);
  return mc ? mc.name : classId;
}

// =============================================================================
// Component
// =============================================================================

export default function ExecutorsRoute() {
  const [activeTab, setActiveTab] = createSignal<ExecutorTab>('active');
  const [executors, setExecutors] = createSignal<ManagedExecutor[]>(INITIAL_EXECUTORS);
  const [machineClasses] = createSignal<MachineClass[]>(MOCK_MACHINE_CLASSES);
  const [showProvisionModal, setShowProvisionModal] = createSignal(false);
  const [provisionMachineClass, setProvisionMachineClass] = createSignal('');
  const [provisionOs, setProvisionOs] = createSignal('');
  const [provisionRegion, setProvisionRegion] = createSignal('');
  const [provisionName, setProvisionName] = createSignal('');
  const [provisionErrors, setProvisionErrors] = createSignal<Record<string, string>>({});
  const [provisionSubmitting, setProvisionSubmitting] = createSignal(false);
  const [actionError, setActionError] = createSignal('');

  const activeExecutors = createMemo(() => executors().filter(e => e.status !== 'terminated'));
  const terminatedExecutors = createMemo(() => executors().filter(e => e.status === 'terminated'));
  const selectedMachineClass = createMemo(() =>
    machineClasses().find(mc => mc.id === provisionMachineClass()),
  );
  const filteredOs = createMemo(() => {
    const mc = selectedMachineClass();
    return mc ? mc.availableOs : [];
  });
  const filteredRegions = createMemo(() => {
    const mc = selectedMachineClass();
    return mc ? mc.availableRegions : [];
  });

  function resetProvisionForm() {
    setProvisionMachineClass('');
    setProvisionOs('');
    setProvisionRegion('');
    setProvisionName('');
    setProvisionErrors({});
  }

  async function handleProvision(e: Event) {
    e.preventDefault();
    setProvisionErrors({});
    const errors = validateProvisionForm({
      machineClass: provisionMachineClass(),
      os: provisionOs(),
      region: provisionRegion(),
    });
    if (Object.keys(errors).length > 0) {
      setProvisionErrors(errors);
      return;
    }
    setProvisionSubmitting(true);
    try {
      const request: ProvisionExecutorRequest = {
        machineClass: provisionMachineClass(),
        os: provisionOs(),
        region: provisionRegion(),
      };
      const nameValue = provisionName();
      if (nameValue) {
        request.name = nameValue;
      }
      const executor = await apiClient.provisionExecutor(MOCK_ORG_ID, request);
      setExecutors(prev => [...prev, executor]);
      setShowProvisionModal(false);
      resetProvisionForm();
    } catch (err: unknown) {
      setProvisionErrors({
        _form: err instanceof Error ? err.message : 'Failed to provision executor',
      });
    } finally {
      setProvisionSubmitting(false);
    }
  }

  async function handleStop(executorId: string) {
    setActionError('');
    try {
      await apiClient.stopExecutor(MOCK_ORG_ID, executorId);
      setExecutors(prev =>
        prev.map(e => (e.id === executorId ? { ...e, status: 'stopped' as const } : e)),
      );
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to stop executor');
    }
  }
  async function handleStart(executorId: string) {
    setActionError('');
    try {
      await apiClient.startExecutor(MOCK_ORG_ID, executorId);
      setExecutors(prev =>
        prev.map(e => (e.id === executorId ? { ...e, status: 'running' as const } : e)),
      );
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to start executor');
    }
  }
  async function handleTerminate(executorId: string) {
    setActionError('');
    try {
      await apiClient.terminateExecutor(MOCK_ORG_ID, executorId);
      setExecutors(prev =>
        prev.map(e =>
          e.id === executorId
            ? { ...e, status: 'terminated' as const, terminatedAt: new Date().toISOString() }
            : e,
        ),
      );
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to terminate executor');
    }
  }

  return (
    <>
      <Title>Managed Executors - Agent Harbor</Title>
      <PlatformOnly feature="managedExecutors" featureLabel="Managed Executors">
        <div class="mx-auto max-w-5xl px-4 py-8">
          <div class="mb-6 flex items-center justify-between">
            <div>
              <h1 class="font-mono text-2xl font-bold text-primary">Managed Executors</h1>
              <p class="mt-1 font-mono text-sm text-secondary">
                Provision and manage cloud executor instances
              </p>
            </div>
            <button
              type="button"
              onClick={() => setShowProvisionModal(true)}
              class="rounded-md bg-brand-primary px-4 py-2 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover"
              data-testid="provision-button"
            >
              Provision Executor
            </button>
          </div>

          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
              {actionError()}
            </div>
          </Show>

          <div class="mb-6 flex gap-1 border-b border-default">
            <button
              type="button"
              class={`px-4 py-2 font-mono text-sm transition-colors ${activeTab() === 'active' ? 'border-b-2 border-brand-primary text-brand-primary' : 'text-secondary hover:text-primary'}`}
              onClick={() => setActiveTab('active')}
            >
              Active Executors
            </button>
            <button
              type="button"
              class={`px-4 py-2 font-mono text-sm transition-colors ${activeTab() === 'history' ? 'border-b-2 border-brand-primary text-brand-primary' : 'text-secondary hover:text-primary'}`}
              onClick={() => setActiveTab('history')}
            >
              History
            </button>
          </div>

          <Show when={activeTab() === 'active'}>
            <div
              class="rounded-lg border border-default bg-surface-card"
              data-testid="active-executors-table"
            >
              <table class="w-full">
                <thead>
                  <tr class="border-b border-default">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Name
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Machine Class
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      OS
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Region
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Status
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Uptime
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Running Cost
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Actions
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={activeExecutors()}>
                    {executor => (
                      <tr class="border-b border-subtle last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-primary">
                          {executor.name ?? executor.id}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {getMachineClassName(executor.machineClass)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">{executor.os}</td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {executor.region}
                        </td>
                        <td class="px-4 py-3">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${statusBadgeClasses(getStatusColor(executor.status))}`}
                          >
                            {getStatusLabel(executor.status)}
                          </span>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {calculateUptime(executor.provisionedAt, executor.terminatedAt)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-primary">
                          {formatCurrency(
                            calculateRunningCost(
                              executor.provisionedAt,
                              executor.hourlyRateCents,
                              executor.terminatedAt,
                            ),
                          )}
                        </td>
                        <td class="px-4 py-3">
                          <div class="flex items-center gap-2">
                            <Show when={canStop(executor.status)}>
                              <button
                                type="button"
                                onClick={() => handleStop(executor.id)}
                                class="rounded px-2 py-1 font-mono text-xs text-status-warning transition-colors hover:bg-yellow-900/30"
                              >
                                Stop
                              </button>
                            </Show>
                            <Show when={canStart(executor.status)}>
                              <button
                                type="button"
                                onClick={() => handleStart(executor.id)}
                                class="rounded px-2 py-1 font-mono text-xs text-status-success transition-colors hover:bg-green-900/30"
                              >
                                Start
                              </button>
                            </Show>
                            <Show when={canTerminate(executor.status)}>
                              <button
                                type="button"
                                onClick={() => handleTerminate(executor.id)}
                                class="rounded px-2 py-1 font-mono text-xs text-status-error transition-colors hover:bg-red-900/30"
                              >
                                Terminate
                              </button>
                            </Show>
                          </div>
                        </td>
                      </tr>
                    )}
                  </For>
                  <Show when={activeExecutors().length === 0}>
                    <tr>
                      <td colspan="8" class="px-4 py-8 text-center font-mono text-sm text-muted">
                        No active executors
                      </td>
                    </tr>
                  </Show>
                </tbody>
              </table>
            </div>
          </Show>

          <Show when={activeTab() === 'history'}>
            <div
              class="rounded-lg border border-default bg-surface-card"
              data-testid="history-table"
            >
              <table class="w-full">
                <thead>
                  <tr class="border-b border-default">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Name
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Machine Class
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      OS
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Region
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Total Runtime
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Total Cost
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={terminatedExecutors()}>
                    {executor => (
                      <tr class="border-b border-subtle last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-primary">
                          {executor.name ?? executor.id}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {getMachineClassName(executor.machineClass)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">{executor.os}</td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {executor.region}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {calculateUptime(executor.provisionedAt, executor.terminatedAt)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-primary">
                          {formatCurrency(
                            calculateRunningCost(
                              executor.provisionedAt,
                              executor.hourlyRateCents,
                              executor.terminatedAt,
                            ),
                          )}
                        </td>
                      </tr>
                    )}
                  </For>
                  <Show when={terminatedExecutors().length === 0}>
                    <tr>
                      <td colspan="6" class="px-4 py-8 text-center font-mono text-sm text-muted">
                        No terminated executors
                      </td>
                    </tr>
                  </Show>
                </tbody>
              </table>
            </div>
          </Show>

          <Show when={showProvisionModal()}>
            <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
              <div class="w-full max-w-lg rounded-lg border border-default bg-surface-card p-6">
                <h2 class="mb-4 font-mono text-lg font-bold text-primary">Provision Executor</h2>
                <form onSubmit={handleProvision} class="space-y-4">
                  <Show when={provisionErrors()['_form']}>
                    <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                      {provisionErrors()['_form']}
                    </div>
                  </Show>
                  <div>
                    <label
                      for="provision-machine-class"
                      class="mb-1.5 block font-mono text-sm text-primary"
                    >
                      Machine Class
                    </label>
                    <div class="relative">
                      <select
                        id="provision-machine-class"
                        value={provisionMachineClass()}
                        onChange={e => {
                          setProvisionMachineClass(e.currentTarget.value);
                          setProvisionOs('');
                          setProvisionRegion('');
                        }}
                        class="appearance-none cursor-pointer w-full rounded-md border border-default bg-surface-overlay px-3 py-2 pr-8 font-mono text-sm text-primary focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                      >
                        <option value="">Select machine class...</option>
                        <For each={machineClasses()}>
                          {mc => (
                            <option value={mc.id}>
                              {mc.name} -- {formatMachineClassSpec(mc)} (
                              {formatHourlyRate(mc.hourlyRateCents)})
                            </option>
                          )}
                        </For>
                      </select>
                      <svg
                        class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                        fill="none"
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                        aria-hidden="true"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M19 9l-7 7-7-7"
                        />
                      </svg>
                    </div>
                    <Show when={provisionErrors()['machineClass']}>
                      <p class="mt-1 font-mono text-xs text-status-error">
                        {provisionErrors()['machineClass']}
                      </p>
                    </Show>
                  </div>
                  <div>
                    <label for="provision-os" class="mb-1.5 block font-mono text-sm text-primary">
                      Operating System
                    </label>
                    <div class="relative">
                      <select
                        id="provision-os"
                        value={provisionOs()}
                        onChange={e => setProvisionOs(e.currentTarget.value)}
                        disabled={!provisionMachineClass()}
                        class="appearance-none cursor-pointer w-full rounded-md border border-default bg-surface-overlay px-3 py-2 pr-8 font-mono text-sm text-primary focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary disabled:opacity-50"
                      >
                        <option value="">Select OS...</option>
                        <For each={filteredOs()}>{os => <option value={os}>{os}</option>}</For>
                      </select>
                      <svg
                        class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                        fill="none"
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                        aria-hidden="true"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M19 9l-7 7-7-7"
                        />
                      </svg>
                    </div>
                    <Show when={provisionErrors()['os']}>
                      <p class="mt-1 font-mono text-xs text-status-error">
                        {provisionErrors()['os']}
                      </p>
                    </Show>
                  </div>
                  <div>
                    <label
                      for="provision-region"
                      class="mb-1.5 block font-mono text-sm text-primary"
                    >
                      Region
                    </label>
                    <div class="relative">
                      <select
                        id="provision-region"
                        value={provisionRegion()}
                        onChange={e => setProvisionRegion(e.currentTarget.value)}
                        disabled={!provisionMachineClass()}
                        class="appearance-none cursor-pointer w-full rounded-md border border-default bg-surface-overlay px-3 py-2 pr-8 font-mono text-sm text-primary focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary disabled:opacity-50"
                      >
                        <option value="">Select region...</option>
                        <For each={filteredRegions()}>
                          {region => <option value={region}>{region}</option>}
                        </For>
                      </select>
                      <svg
                        class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                        fill="none"
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                        aria-hidden="true"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M19 9l-7 7-7-7"
                        />
                      </svg>
                    </div>
                    <Show when={provisionErrors()['region']}>
                      <p class="mt-1 font-mono text-xs text-status-error">
                        {provisionErrors()['region']}
                      </p>
                    </Show>
                  </div>
                  <div>
                    <label for="provision-name" class="mb-1.5 block font-mono text-sm text-primary">
                      Name <span class="text-muted">(optional)</span>
                    </label>
                    <input
                      id="provision-name"
                      type="text"
                      value={provisionName()}
                      onInput={e => setProvisionName(e.currentTarget.value)}
                      placeholder="e.g., Dev Build Server"
                      class="w-full rounded-md border border-default bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                    />
                  </div>
                  <Show when={selectedMachineClass()}>
                    <div class="rounded-md border border-default bg-surface-overlay/50 px-4 py-3">
                      <div class="flex items-center justify-between">
                        <span class="font-mono text-sm text-secondary">Estimated cost</span>
                        <span class="font-mono text-sm font-semibold text-brand-primary">
                          {formatHourlyRate(selectedMachineClass()!.hourlyRateCents)}
                        </span>
                      </div>
                    </div>
                  </Show>
                  <div class="flex justify-end gap-3">
                    <button
                      type="button"
                      onClick={() => {
                        setShowProvisionModal(false);
                        resetProvisionForm();
                      }}
                      class="rounded-md border border-default px-4 py-2 font-mono text-sm text-secondary transition-colors hover:text-primary"
                    >
                      Cancel
                    </button>
                    <button
                      type="submit"
                      disabled={provisionSubmitting()}
                      class="rounded-md bg-brand-primary px-4 py-2 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover disabled:opacity-50"
                    >
                      {provisionSubmitting() ? 'Provisioning...' : 'Provision'}
                    </button>
                  </div>
                </form>
              </div>
            </div>
          </Show>
        </div>
      </PlatformOnly>
    </>
  );
}
