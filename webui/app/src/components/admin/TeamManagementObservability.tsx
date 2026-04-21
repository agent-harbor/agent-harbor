/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * TeamManagementObservability displays team-wide workspace, member,
 * subscription, and recording usage. It is intentionally view-only while the
 * backend endpoint contract is still being designed.
 */

import { For, Show, createMemo, createSignal } from 'solid-js';
import { A } from '@solidjs/router';

import {
  TeamManagementObservabilityVM,
  formatCompactNumber,
  type SubscriptionStatus,
  type TeamMemberUsageRow,
  type TeamObservabilitySnapshot,
  type TeamRecordingFolderRow,
  type TeamUsagePeriod,
} from '~/viewmodel/team-management-observability-vm';

export interface TeamManagementObservabilityProps {
  snapshot: TeamObservabilitySnapshot | null;
  onPeriodChange?: (period: TeamUsagePeriod) => void;
}

const PERIOD_OPTIONS: Array<{ value: TeamUsagePeriod; label: string }> = [
  { value: '24h', label: '24h' },
  { value: '7d', label: '7d' },
  { value: '30d', label: '30d' },
  { value: '90d', label: '90d' },
];

const ROLE_COLORS = {
  admin: 'bg-purple-900/30 text-purple-300',
  developer: 'bg-green-900/30 text-green-300',
  viewer: 'bg-gray-800 text-gray-300',
};

const SUBSCRIPTION_STATUS_COLORS: Record<SubscriptionStatus, string> = {
  active: 'bg-green-900/30 text-green-300',
  trialing: 'bg-brand/15 text-brand',
  past_due: 'bg-yellow-900/30 text-yellow-300',
  cancelled: 'bg-red-900/30 text-red-300',
};

function formatDateTime(isoString: string | null): string {
  if (!isoString) return 'Never';
  try {
    return new Date(isoString).toLocaleString('en-US', {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return isoString;
  }
}

function ProgressMeter(props: { value: number }) {
  return (
    <div class="h-2 w-full overflow-hidden rounded bg-gray-800" aria-hidden="true">
      <div
        class="h-full bg-brand"
        style={{ width: `${Math.max(2, Math.min(props.value, 100))}%` }}
      />
    </div>
  );
}

function MetricTile(props: { label: string; value: string; detail: string }) {
  return (
    <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-4">
      <div class="text-xs text-gray-500">{props.label}</div>
      <div class="mt-2 font-mono text-2xl font-semibold text-white">{props.value}</div>
      <div class="mt-1 text-xs text-gray-400">{props.detail}</div>
    </div>
  );
}

function MemberMultiSelect(props: {
  members: TeamMemberUsageRow[];
  selectedMemberIds: string[];
  onChange: (memberIds: string[]) => void;
}) {
  const isAllSelected = () => props.selectedMemberIds.includes('all');
  const selectedLabel = () => {
    if (isAllSelected() || props.selectedMemberIds.length === 0) return 'All members';
    if (props.selectedMemberIds.length === 1) {
      return (
        props.members.find(member => member.id === props.selectedMemberIds[0])?.name ?? '1 member'
      );
    }
    return `${props.selectedMemberIds.length} members`;
  };

  function toggleMember(memberId: string, checked: boolean) {
    if (memberId === 'all') {
      props.onChange(['all']);
      return;
    }

    const current = new Set(props.selectedMemberIds.filter(id => id !== 'all'));
    if (checked) {
      current.add(memberId);
    } else {
      current.delete(memberId);
    }

    props.onChange(current.size === 0 ? ['all'] : [...current]);
  }

  return (
    <details class="relative">
      <summary class="flex min-w-56 cursor-pointer list-none items-center justify-between gap-3 rounded-lg border border-gray-700 bg-gray-900 px-3 py-2 text-sm text-gray-200 hover:border-brand/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand">
        <span class="truncate">{selectedLabel()}</span>
        <svg class="h-4 w-4 text-gray-500" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M19 9l-7 7-7-7"
          />
        </svg>
      </summary>
      <div class="absolute right-0 z-30 mt-2 max-h-72 w-72 overflow-y-auto rounded-lg border border-gray-800 bg-[#0d1117] p-2 shadow-xl">
        <label class="flex cursor-pointer items-center gap-2 rounded-md px-2 py-2 text-sm text-gray-200 hover:bg-gray-800">
          <input
            type="checkbox"
            checked={isAllSelected()}
            onChange={() => toggleMember('all', true)}
            class="h-4 w-4 rounded border-gray-700 bg-gray-900 text-brand focus:ring-brand"
          />
          <span>All members</span>
        </label>
        <div class="my-1 border-t border-gray-800" />
        <For each={props.members}>
          {member => (
            <label class="flex cursor-pointer items-start gap-2 rounded-md px-2 py-2 text-sm hover:bg-gray-800">
              <input
                type="checkbox"
                checked={!isAllSelected() && props.selectedMemberIds.includes(member.id)}
                onChange={event => toggleMember(member.id, event.currentTarget.checked)}
                class="mt-0.5 h-4 w-4 rounded border-gray-700 bg-gray-900 text-brand focus:ring-brand"
              />
              <span class="min-w-0">
                <span class="block truncate text-gray-200">{member.name}</span>
                <span class="block truncate text-xs text-gray-500">{member.email}</span>
              </span>
            </label>
          )}
        </For>
      </div>
    </details>
  );
}

export function TeamManagementObservability(props: TeamManagementObservabilityProps) {
  const [selectedWorkspaceId, setSelectedWorkspaceId] = createSignal('all');
  const [selectedMemberIds, setSelectedMemberIds] = createSignal<string[]>(['all']);
  const baseVm = createMemo(() => new TeamManagementObservabilityVM(props.snapshot));

  const filteredSnapshot = createMemo(() => {
    const snapshot = props.snapshot;
    if (!snapshot) return null;

    const workspaceId = selectedWorkspaceId();
    const selectedIds = selectedMemberIds();
    const hasMemberFilter = !selectedIds.includes('all');

    const members = snapshot.members.filter(member => {
      const workspaceMatches = workspaceId === 'all' || member.workspaceIds.includes(workspaceId);
      const memberMatches = !hasMemberFilter || selectedIds.includes(member.id);
      return workspaceMatches && memberMatches;
    });
    const memberIds = new Set(members.map(member => member.id));

    const usageByAgentModel = snapshot.usageByAgentModel.filter(usage => {
      const workspaceMatches = workspaceId === 'all' || usage.workspaceId === workspaceId;
      return workspaceMatches && memberIds.has(usage.memberId);
    });

    const recordings = snapshot.recordings.filter(recording => {
      const workspaceMatches = workspaceId === 'all' || recording.workspaceId === workspaceId;
      return workspaceMatches && memberIds.has(recording.memberId);
    });

    const subscriptionIds = new Set(members.flatMap(member => member.subscriptionIds));

    return {
      ...snapshot,
      members,
      subscriptions: snapshot.subscriptions.filter(subscription =>
        subscriptionIds.has(subscription.id),
      ),
      usageByAgentModel,
      recordings,
    };
  });

  const vm = createMemo(() => new TeamManagementObservabilityVM(filteredSnapshot()));

  const filteredRecordingFolders = createMemo<TeamRecordingFolderRow[]>(() =>
    vm().recordingFolderRows.filter(folder => folder.recordingCount > 0),
  );

  return (
    <div class="space-y-6">
      <div class="flex flex-col gap-4 lg:flex-row lg:items-end lg:justify-between">
        <div>
          <p class="text-sm font-medium text-brand">Admin</p>
          <h1 class="mt-1 text-2xl font-bold text-white">Team Analytics</h1>
          <p class="mt-2 max-w-3xl text-sm text-gray-400">
            View workspace usage, member activity, subscription consumption, and session recordings
            across the team.
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-3">
          <div class="inline-flex rounded-lg border border-gray-800 bg-[#0d1117] p-1">
            <For each={PERIOD_OPTIONS}>
              {period => (
                <button
                  type="button"
                  onClick={() => props.onPeriodChange?.(period.value)}
                  class={`rounded-md px-3 py-1.5 text-sm font-medium cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand ${
                    vm().period === period.value
                      ? 'bg-brand text-black'
                      : 'text-gray-400 hover:bg-gray-800 hover:text-white'
                  }`}
                >
                  {period.label}
                </button>
              )}
            </For>
          </div>

          <select
            value={selectedWorkspaceId()}
            onChange={event => {
              setSelectedWorkspaceId(event.currentTarget.value);
              setSelectedMemberIds(['all']);
            }}
            class="rounded-lg border border-gray-700 bg-gray-900 px-3 py-2 text-sm text-gray-200 focus:border-brand/50 focus:outline-none focus:ring-1 focus:ring-brand/30"
            aria-label="Filter by workspace"
          >
            <option value="all">All workspaces</option>
            <For each={props.snapshot?.workspaces ?? []}>
              {workspace => <option value={workspace.id}>{workspace.name}</option>}
            </For>
          </select>

          <MemberMultiSelect
            members={baseVm().memberRows.filter(member => {
              if (selectedWorkspaceId() === 'all' || !props.snapshot) return true;
              const workspace = props.snapshot.workspaces.find(
                item => item.id === selectedWorkspaceId(),
              );
              return workspace ? member.workspaceNames.includes(workspace.name) : true;
            })}
            selectedMemberIds={selectedMemberIds()}
            onChange={setSelectedMemberIds}
          />
        </div>
      </div>

      <Show
        when={vm().hasData}
        fallback={
          <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-8 text-center">
            <h2 class="text-lg font-semibold text-white">No team data available</h2>
            <p class="mt-2 text-sm text-gray-400">
              The observability endpoint placeholder has not returned a snapshot yet.
            </p>
          </div>
        }
      >
        <div class="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-6">
          <MetricTile
            label="Tokens consumed"
            value={formatCompactNumber(vm().totalTokens)}
            detail={`${vm().totalSessions} recorded agent sessions`}
          />
          <MetricTile
            label="Messages"
            value={formatCompactNumber(vm().totalMessages)}
            detail="Member and agent conversation turns"
          />
          <MetricTile
            label="Lines of code"
            value={formatCompactNumber(vm().totalLinesOfCode)}
            detail="Generated or edited across sessions"
          />
          <MetricTile
            label="Active members"
            value={String(vm().activeMemberCount)}
            detail={`${vm().memberRows.length} members with access`}
          />
          <MetricTile
            label="Workspaces"
            value={String(vm().workspaceCount)}
            detail={`${props.snapshot?.workspaces.reduce((sum, workspace) => sum + workspace.repositoryCount, 0) ?? 0} repositories observed`}
          />
          <MetricTile
            label="Subscriptions"
            value={String(vm().subscriptionCount)}
            detail={`Generated ${formatDateTime(props.snapshot?.generatedAt ?? null)}`}
          />
        </div>

        <div class="grid grid-cols-1 gap-6 xl:grid-cols-[minmax(0,1.35fr)_minmax(360px,0.65fr)]">
          <section class="rounded-lg border border-gray-800 bg-[#0d1117]">
            <div class="border-b border-gray-800 px-4 py-3">
              <h2 class="text-sm font-semibold text-white">Tokens by Agent and Model</h2>
              <p class="mt-1 text-xs text-gray-500">
                Aggregated across selected workspaces for the active period.
              </p>
            </div>
            <div class="overflow-x-auto">
              <table class="min-w-full divide-y divide-gray-800 text-sm">
                <thead class="bg-gray-900/60">
                  <tr class="text-left text-xs text-gray-500">
                    <th class="px-4 py-3 font-medium">Agent</th>
                    <th class="px-4 py-3 font-medium">Model</th>
                    <th class="px-4 py-3 font-medium">Tokens</th>
                    <th class="px-4 py-3 font-medium">Share</th>
                    <th class="px-4 py-3 font-medium">Members</th>
                    <th class="px-4 py-3 font-medium">Sessions</th>
                  </tr>
                </thead>
                <tbody class="divide-y divide-gray-800">
                  <For each={vm().agentModelRows}>
                    {row => (
                      <tr class="text-gray-300">
                        <td class="px-4 py-3 font-medium text-white">{row.agentName}</td>
                        <td class="px-4 py-3 font-mono text-xs text-gray-300">{row.modelName}</td>
                        <td class="px-4 py-3 font-mono">{formatCompactNumber(row.tokenCount)}</td>
                        <td class="px-4 py-3">
                          <div class="flex min-w-32 items-center gap-3">
                            <ProgressMeter value={row.sharePercent} />
                            <span class="w-12 text-right font-mono text-xs text-gray-400">
                              {row.sharePercent}%
                            </span>
                          </div>
                        </td>
                        <td class="px-4 py-3 font-mono">{row.memberCount}</td>
                        <td class="px-4 py-3 font-mono">{row.sessionCount}</td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </div>
          </section>

          <section class="rounded-lg border border-gray-800 bg-[#0d1117]">
            <div class="border-b border-gray-800 px-4 py-3">
              <h2 class="text-sm font-semibold text-white">Subscriptions</h2>
              <p class="mt-1 text-xs text-gray-500">
                Multiple provider plans can be used by each member.
              </p>
            </div>
            <div class="divide-y divide-gray-800">
              <For each={vm().subscriptionUsageRows}>
                {subscription => (
                  <div class="space-y-3 px-4 py-4">
                    <div class="flex items-start justify-between gap-3">
                      <div>
                        <div class="font-medium text-white">
                          {subscription.provider} {subscription.planName}
                        </div>
                        <div class="mt-1 text-xs text-gray-500">
                          Renews {formatDateTime(subscription.renewsAt)}
                        </div>
                      </div>
                      <span
                        class={`rounded-md px-2 py-1 text-xs font-medium ${SUBSCRIPTION_STATUS_COLORS[subscription.status]}`}
                      >
                        {subscription.status}
                      </span>
                    </div>
                    <Show
                      when={subscription.usagePercent !== null}
                      fallback={
                        <div class="text-sm text-gray-400">
                          {formatCompactNumber(subscription.tokensConsumed)} tokens, unlimited plan
                        </div>
                      }
                    >
                      <div>
                        <div class="mb-2 flex items-center justify-between text-xs text-gray-400">
                          <span>{formatCompactNumber(subscription.tokensConsumed)} tokens</span>
                          <span>{subscription.usagePercent}%</span>
                        </div>
                        <ProgressMeter value={subscription.usagePercent ?? 0} />
                      </div>
                    </Show>
                  </div>
                )}
              </For>
            </div>
          </section>
        </div>

        <section class="rounded-lg border border-gray-800 bg-[#0d1117]">
          <div class="border-b border-gray-800 px-4 py-3">
            <h2 class="text-sm font-semibold text-white">Workspace Members</h2>
            <p class="mt-1 text-xs text-gray-500">
              Token consumption split by member, role, workspace, and subscription.
            </p>
          </div>
          <div class="overflow-x-auto">
            <table class="min-w-full divide-y divide-gray-800 text-sm">
              <thead class="bg-gray-900/60">
                <tr class="text-left text-xs text-gray-500">
                  <th class="px-4 py-3 font-medium">Member</th>
                  <th class="px-4 py-3 font-medium">Role</th>
                  <th class="px-4 py-3 font-medium">Workspaces</th>
                  <th class="px-4 py-3 font-medium">Subscriptions</th>
                  <th class="px-4 py-3 font-medium">Tokens</th>
                  <th class="px-4 py-3 font-medium">Messages</th>
                  <th class="px-4 py-3 font-medium">Lines of code</th>
                  <th class="px-4 py-3 font-medium">Share</th>
                  <th class="px-4 py-3 font-medium">Last active</th>
                </tr>
              </thead>
              <tbody class="divide-y divide-gray-800">
                <For each={vm().memberRows}>
                  {member => (
                    <tr class="text-gray-300">
                      <td class="px-4 py-3">
                        <div class="font-medium text-white">{member.name}</div>
                        <div class="mt-0.5 text-xs text-gray-500">{member.email}</div>
                      </td>
                      <td class="px-4 py-3">
                        <span
                          class={`rounded-md px-2 py-1 text-xs font-medium ${ROLE_COLORS[member.role]}`}
                        >
                          {member.role}
                        </span>
                      </td>
                      <td class="px-4 py-3 text-xs text-gray-400">
                        {member.workspaceNames.join(', ')}
                      </td>
                      <td class="px-4 py-3 text-xs text-gray-400">
                        {member.subscriptionNames.join(', ')}
                      </td>
                      <td class="px-4 py-3 font-mono">{formatCompactNumber(member.tokenCount)}</td>
                      <td class="px-4 py-3 font-mono">
                        {formatCompactNumber(member.messageCount)}
                      </td>
                      <td class="px-4 py-3 font-mono">{formatCompactNumber(member.linesOfCode)}</td>
                      <td class="px-4 py-3 font-mono text-xs text-gray-400">
                        {member.sharePercent}%
                      </td>
                      <td class="px-4 py-3 text-xs text-gray-400">
                        {formatDateTime(member.lastActiveAt)}
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </div>
        </section>

        <section class="rounded-lg border border-gray-800 bg-[#0d1117]">
          <div class="flex flex-col gap-3 border-b border-gray-800 px-4 py-3 sm:flex-row sm:items-center sm:justify-between">
            <div>
              <h2 class="text-sm font-semibold text-white">Conversation Recordings</h2>
              <p class="mt-1 text-xs text-gray-500">
                Recordings are browsed on a separate page where each member appears as a folder.
              </p>
            </div>
            <A
              href="/admin/team-analytics/recordings"
              class="inline-flex items-center justify-center rounded-lg border border-gray-700 bg-gray-900 px-3 py-2 text-sm font-medium text-gray-200 hover:border-brand/50 hover:text-brand focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand"
            >
              Open recordings browser
            </A>
          </div>
          <div class="grid grid-cols-1 gap-3 p-4 md:grid-cols-2 xl:grid-cols-3">
            <Show
              when={filteredRecordingFolders().length > 0}
              fallback={
                <div class="col-span-full rounded-lg border border-gray-800 bg-gray-900 px-4 py-8 text-center text-sm text-gray-500">
                  No recording folders match the selected members.
                </div>
              }
            >
              <For each={filteredRecordingFolders()}>
                {folder => (
                  <A
                    href={`/admin/team-analytics/recordings?member=${encodeURIComponent(folder.memberId)}`}
                    class="rounded-lg border border-gray-800 bg-gray-900 p-4 hover:border-brand/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand"
                  >
                    <div class="flex items-start gap-3">
                      <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-brand/15 text-brand">
                        <svg class="h-5 w-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                          <path
                            stroke-linecap="round"
                            stroke-linejoin="round"
                            stroke-width="2"
                            d="M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2V7z"
                          />
                        </svg>
                      </div>
                      <div>
                        <div class="font-medium text-white">{folder.memberName}</div>
                        <div class="mt-1 text-xs text-gray-500">
                          {folder.recordingCount} files, {formatCompactNumber(folder.totalTokens)}{' '}
                          tokens
                        </div>
                        <div class="mt-2 text-xs text-gray-400">
                          Latest {formatDateTime(folder.latestStartedAt)}
                        </div>
                      </div>
                    </div>
                  </A>
                )}
              </For>
            </Show>
          </div>
        </section>
      </Show>
    </div>
  );
}
