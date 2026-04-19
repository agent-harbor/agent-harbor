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
      return 'bg-gray-800 text-gray-400 border-gray-600';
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

  // Provision modal state
  const [showProvisionModal, setShowProvisionModal] = createSignal(false);
  const [provisionMachineClass, setProvisionMachineClass] = createSignal('');
  const [provisionOs, setProvisionOs] = createSignal('');
  const [provisionRegion, setProvisionRegion] = createSignal('');
  const [provisionName, setProvisionName] = createSignal('');
  const [provisionErrors, setProvisionErrors] = createSignal<Record<string, string>>({});
  const [provisionSubmitting, setProvisionSubmitting] = createSignal(false);

  // Action feedback
  const [actionError, setActionError] = createSignal('');

  // Derived data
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

  // ---------------------------------------------------------------------------
  // Handlers
  // ---------------------------------------------------------------------------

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

  // ---------------------------------------------------------------------------
  // Render
  // ---------------------------------------------------------------------------

  return (
    <>
      <Title>Managed Executors - Agent Harbor</Title>
      <PlatformOnly feature="managedExecutors" featureLabel="Managed Executors">
        <div class="mx-auto max-w-5xl px-4 py-8">
          {/* Header */}
          <div class="mb-6 flex items-center justify-between">
            <div>
              <h1 class="font-mono text-2xl font-bold text-gray-200">Managed Executors</h1>
              <p class="mt-1 font-mono text-sm text-gray-400">
                Provision and manage cloud executor instances
              </p>
            </div>
            <button
              type="button"
              onClick={() => setShowProvisionModal(true)}
              class="rounded-md bg-cyan-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500"
              data-testid="provision-button"
            >
              Provision Executor
            </button>
          </div>

          {/* Action error */}
          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
              {actionError()}
            </div>
          </Show>

          {/* Tabs */}
          <div class="mb-6 flex gap-1 border-b border-gray-800">
            <button
              type="button"
              class={`px-4 py-2 font-mono text-sm transition-colors ${
                activeTab() === 'active'
                  ? 'border-b-2 border-cyan-400 text-cyan-400'
                  : 'text-gray-400 hover:text-gray-200'
              }`}
              onClick={() => setActiveTab('active')}
            >
              Active Executors
            </button>
            <button
              type="button"
              class={`px-4 py-2 font-mono text-sm transition-colors ${
                activeTab() === 'history'
                  ? 'border-b-2 border-cyan-400 text-cyan-400'
                  : 'text-gray-400 hover:text-gray-200'
              }`}
              onClick={() => setActiveTab('history')}
            >
              History
            </button>
          </div>

          {/* Active Executors Tab */}
          <Show when={activeTab() === 'active'}>
            <div
              class="rounded-lg border border-gray-800 bg-[#0d1117]"
              data-testid="active-executors-table"
            >
              <table class="w-full">
                <thead>
                  <tr class="border-b border-gray-800">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Name
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Machine Class
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      OS
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Region
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Status
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Uptime
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Running Cost
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Actions
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={activeExecutors()}>
                    {executor => (
                      <tr class="border-b border-gray-800/50 last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-gray-200">
                          {executor.name ?? executor.id}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">
                          {getMachineClassName(executor.machineClass)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">{executor.os}</td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">{executor.region}</td>
                        <td class="px-4 py-3">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${statusBadgeClasses(getStatusColor(executor.status))}`}
                          >
                            {getStatusLabel(executor.status)}
                          </span>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">
                          {calculateUptime(executor.provisionedAt, executor.terminatedAt)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-200">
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
                                class="rounded px-2 py-1 font-mono text-xs text-yellow-400 transition-colors hover:bg-yellow-900/30 hover:text-yellow-300"
                              >
                                Stop
                              </button>
                            </Show>
                            <Show when={canStart(executor.status)}>
                              <button
                                type="button"
                                onClick={() => handleStart(executor.id)}
                                class="rounded px-2 py-1 font-mono text-xs text-green-400 transition-colors hover:bg-green-900/30 hover:text-green-300"
                              >
                                Start
                              </button>
                            </Show>
                            <Show when={canTerminate(executor.status)}>
                              <button
                                type="button"
                                onClick={() => handleTerminate(executor.id)}
                                class="rounded px-2 py-1 font-mono text-xs text-red-400 transition-colors hover:bg-red-900/30 hover:text-red-300"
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
                      <td colspan="8" class="px-4 py-8 text-center font-mono text-sm text-gray-500">
                        No active executors
                      </td>
                    </tr>
                  </Show>
                </tbody>
              </table>
            </div>
          </Show>

          {/* History Tab */}
          <Show when={activeTab() === 'history'}>
            <div class="rounded-lg border border-gray-800 bg-[#0d1117]" data-testid="history-table">
              <table class="w-full">
                <thead>
                  <tr class="border-b border-gray-800">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Name
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Machine Class
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      OS
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Region
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Total Runtime
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Total Cost
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={terminatedExecutors()}>
                    {executor => (
                      <tr class="border-b border-gray-800/50 last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-gray-200">
                          {executor.name ?? executor.id}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">
                          {getMachineClassName(executor.machineClass)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">{executor.os}</td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">{executor.region}</td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-400">
                          {calculateUptime(executor.provisionedAt, executor.terminatedAt)}
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-gray-200">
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
                      <td colspan="6" class="px-4 py-8 text-center font-mono text-sm text-gray-500">
                        No terminated executors
                      </td>
                    </tr>
                  </Show>
                </tbody>
              </table>
            </div>
          </Show>

          {/* Provision Modal */}
          <Show when={showProvisionModal()}>
            <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
              <div class="w-full max-w-lg rounded-lg border border-gray-800 bg-[#0d1117] p-6">
                <h2 class="mb-4 font-mono text-lg font-bold text-gray-200">Provision Executor</h2>

                <form onSubmit={handleProvision} class="space-y-4">
                  <Show when={provisionErrors()['_form']}>
                    <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
                      {provisionErrors()['_form']}
                    </div>
                  </Show>

                  {/* Machine Class */}
                  <div>
                    <label
                      for="provision-machine-class"
                      class="mb-1.5 block font-mono text-sm text-gray-200"
                    >
                      Machine Class
                    </label>
                    <select
                      id="provision-machine-class"
                      value={provisionMachineClass()}
                      onChange={e => {
                        setProvisionMachineClass(e.currentTarget.value);
                        setProvisionOs('');
                        setProvisionRegion('');
                      }}
                      class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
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
                    <Show when={provisionErrors()['machineClass']}>
                      <p class="mt-1 font-mono text-xs text-red-400">
                        {provisionErrors()['machineClass']}
                      </p>
                    </Show>
                  </div>

                  {/* OS */}
                  <div>
                    <label for="provision-os" class="mb-1.5 block font-mono text-sm text-gray-200">
                      Operating System
                    </label>
                    <select
                      id="provision-os"
                      value={provisionOs()}
                      onChange={e => setProvisionOs(e.currentTarget.value)}
                      disabled={!provisionMachineClass()}
                      class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400 disabled:opacity-50"
                    >
                      <option value="">Select OS...</option>
                      <For each={filteredOs()}>{os => <option value={os}>{os}</option>}</For>
                    </select>
                    <Show when={provisionErrors()['os']}>
                      <p class="mt-1 font-mono text-xs text-red-400">{provisionErrors()['os']}</p>
                    </Show>
                  </div>

                  {/* Region */}
                  <div>
                    <label
                      for="provision-region"
                      class="mb-1.5 block font-mono text-sm text-gray-200"
                    >
                      Region
                    </label>
                    <select
                      id="provision-region"
                      value={provisionRegion()}
                      onChange={e => setProvisionRegion(e.currentTarget.value)}
                      disabled={!provisionMachineClass()}
                      class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400 disabled:opacity-50"
                    >
                      <option value="">Select region...</option>
                      <For each={filteredRegions()}>
                        {region => <option value={region}>{region}</option>}
                      </For>
                    </select>
                    <Show when={provisionErrors()['region']}>
                      <p class="mt-1 font-mono text-xs text-red-400">
                        {provisionErrors()['region']}
                      </p>
                    </Show>
                  </div>

                  {/* Name (optional) */}
                  <div>
                    <label
                      for="provision-name"
                      class="mb-1.5 block font-mono text-sm text-gray-200"
                    >
                      Name <span class="text-gray-500">(optional)</span>
                    </label>
                    <input
                      id="provision-name"
                      type="text"
                      value={provisionName()}
                      onInput={e => setProvisionName(e.currentTarget.value)}
                      placeholder="e.g., Dev Build Server"
                      class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                    />
                  </div>

                  {/* Cost estimate */}
                  <Show when={selectedMachineClass()}>
                    <div class="rounded-md border border-gray-700 bg-gray-900/50 px-4 py-3">
                      <div class="flex items-center justify-between">
                        <span class="font-mono text-sm text-gray-400">Estimated cost</span>
                        <span class="font-mono text-sm font-semibold text-cyan-400">
                          {formatHourlyRate(selectedMachineClass()!.hourlyRateCents)}
                        </span>
                      </div>
                    </div>
                  </Show>

                  {/* Actions */}
                  <div class="flex justify-end gap-3">
                    <button
                      type="button"
                      onClick={() => {
                        setShowProvisionModal(false);
                        resetProvisionForm();
                      }}
                      class="rounded-md border border-gray-700 px-4 py-2 font-mono text-sm text-gray-400 transition-colors hover:text-gray-200"
                    >
                      Cancel
                    </button>
                    <button
                      type="submit"
                      disabled={provisionSubmitting()}
                      class="rounded-md bg-cyan-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500 disabled:opacity-50"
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
