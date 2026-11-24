/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AccountMenu — Header dropdown for executors, manager agent, and account info.
 *
 * - Local mode: hamburger icon → executors by OS, manager status/channels
 * - Platform mode: user avatar → per-team sections with executors and manager
 */

import { createSignal, For, Show } from 'solid-js';

import {
  type AccountMenuData,
  type Team,
  type Executor,
  type ManagerStatus,
  type ManagerChannel,
  groupExecutorsByOs,
  getRoleLabel,
} from '@agent-harbor/webui-shared/viewmodel/account-menu-vm';
import { barIconToneClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import { ChannelOnboardingWizard } from './ChannelOnboardingWizard';

// =============================================================================
// Props
// =============================================================================

export interface AccountMenuProps {
  data: AccountMenuData;
}

// =============================================================================
// Sub-components
// =============================================================================

function ExecutorOsGroup(props: {
  os: string;
  label: string;
  count: number;
  executors: Executor[];
}) {
  const [isExpanded, setIsExpanded] = createSignal(false);

  return (
    <div>
      <button
        class="popup-item justify-between"
        onClick={() => setIsExpanded(v => !v)}
        aria-expanded={isExpanded()}
      >
        <span>{props.label}</span>
        <span class="popup-item-meta tabular-nums">({props.count})</span>
      </button>
      <Show when={isExpanded()}>
        <div class="pl-4">
          <For each={props.executors}>
            {exec => (
              <div class="flex min-h-7 items-center justify-between gap-2 px-2.5 text-xs">
                <span class="truncate font-mono text-secondary">{exec.name}</span>
                <button
                  class="shrink-0 rounded px-1.5 py-1 text-[11px] font-medium text-muted transition-colors hover:text-brand cursor-pointer"
                  onClick={() => {
                    void navigator.clipboard.writeText(exec.id);
                  }}
                  title={`Copy ID: ${exec.id}`}
                >
                  Copy ID
                </button>
              </div>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}

function ManagerSection(props: { manager: ManagerStatus; onOnboard?: () => void }) {
  const [isExpanded, setIsExpanded] = createSignal(false);

  return (
    <div>
      <button
        class="popup-item"
        onClick={() => setIsExpanded(v => !v)}
        aria-expanded={isExpanded()}
      >
        <span
          class={`w-1.5 h-1.5 rounded-full ${props.manager.isOnline ? 'bg-status-success' : 'bg-status-neutral'}`}
        />
        <span>Manager Agent</span>
        <span class="popup-item-meta">{props.manager.isOnline ? 'online' : 'offline'}</span>
      </button>
      <Show when={isExpanded()}>
        <div class="pl-4">
          <For each={props.manager.channels}>
            {(channel: ManagerChannel) => (
              <div class="flex min-h-7 items-center justify-between gap-2 px-2.5 text-xs">
                <div class="flex items-center gap-1.5">
                  <span
                    class={`w-1 h-1 rounded-full ${channel.status === 'online' ? 'bg-status-success' : 'bg-status-neutral'}`}
                  />
                  <span class="text-secondary">{channel.network}</span>
                </div>
                <Show
                  when={channel.url}
                  fallback={
                    <button
                      class="rounded px-1.5 py-1 text-[11px] font-medium text-muted hover:text-brand cursor-pointer"
                      onClick={() => {
                        void navigator.clipboard.writeText(channel.handle);
                      }}
                    >
                      Copy
                    </button>
                  }
                >
                  <a
                    href={channel.url}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="px-1.5 py-1 text-[11px] font-medium text-brand hover:underline"
                  >
                    Open
                  </a>
                </Show>
              </div>
            )}
          </For>
          <button class="popup-item text-brand cursor-pointer" onClick={() => props.onOnboard?.()}>
            + Onboard to new channel
          </button>
        </div>
      </Show>
    </div>
  );
}

function TeamSection(props: { team: Team; showHeader: boolean; onOnboard?: () => void }) {
  const osGroups = () => groupExecutorsByOs(props.team.executors);

  return (
    <div>
      <Show when={props.showHeader}>
        <div class="flex items-center justify-between px-3.5 py-2 border-b border-bdr-subtle">
          <span class="text-[13px] font-semibold text-heading">{props.team.name}</span>
          <span class="text-[11px] px-1.5 py-0.5 rounded bg-brand/10 text-brand font-medium">
            {getRoleLabel(props.team.role)}
          </span>
        </div>
      </Show>

      {/* Executors by OS */}
      <div class="popup-list">
        <div class="popup-section-label">Executors</div>
        <For each={osGroups()}>
          {group => (
            <ExecutorOsGroup
              os={group.os}
              label={group.label}
              count={group.count}
              executors={group.executors}
            />
          )}
        </For>
        <Show when={osGroups().length === 0}>
          <div class="popup-item-meta px-2.5 py-1.5">No executors enrolled</div>
        </Show>
      </div>

      {/* Manager Agent */}
      <div class="popup-list border-t border-bdr-subtle">
        <ManagerSection
          manager={props.team.manager}
          {...(props.onOnboard ? { onOnboard: props.onOnboard } : {})}
        />
      </div>
    </div>
  );
}

// =============================================================================
// Component
// =============================================================================

export function AccountMenu(props: AccountMenuProps) {
  const [isOpen, setIsOpen] = createSignal(false);
  const [showWizard, setShowWizard] = createSignal(false);

  const isLocal = () => props.data.mode === 'local';

  return (
    <div class="relative z-50 h-fit">
      {/* Trigger button. The wrapper is as tall as the trigger (h-fit: a
          stretching flex parent would push the menu down), so the menu opens
          4 px under it, end-aligned (POP-11). */}
      <button
        class={`flex cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-sm ${barIconToneClass(isOpen())}`}
        onClick={() => setIsOpen(v => !v)}
        aria-expanded={isOpen()}
        aria-haspopup="menu"
      >
        <Show
          when={!isLocal() && props.data.user}
          fallback={
            <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="1.5"
                d="M4 6h16M4 12h16M4 18h16"
              />
            </svg>
          }
        >
          <span class="flex h-6 w-6 items-center justify-center rounded-full bg-brand/20 text-xs font-bold text-brand">
            {props.data.user!.name[0]!.toUpperCase()}
          </span>
          <span class="text-xs font-medium hidden sm:inline">{props.data.user!.name}</span>
        </Show>
      </button>

      {/* Dropdown */}
      <Show when={isOpen()}>
        <div class="fixed inset-0 z-40" onClick={() => setIsOpen(false)} aria-hidden="true" />
        {/* The whole menu is at most 70 vh (POP-8): the user header and the
            footer links stay, and the teams scroll between them. */}
        <div class="popup-surface absolute right-0 top-full z-50 mt-1 flex max-h-[70vh] w-64 max-w-[calc(100vw-1rem)] flex-col overflow-hidden">
          {/* User info (platform mode) */}
          <Show when={!isLocal() && props.data.user}>
            <div class="flex-none px-3.5 py-2 border-b border-bdr-subtle">
              <div class="text-[13px] font-medium text-heading">{props.data.user!.name}</div>
              <div class="popup-item-meta">{props.data.user!.email}</div>
            </div>
          </Show>

          {/* Team sections */}
          <div class="popup-scroll flex-1">
            <For each={props.data.teams}>
              {(team, index) => (
                <div classList={{ 'border-t border-bdr-subtle': index() > 0 }}>
                  <TeamSection
                    team={team}
                    showHeader={!isLocal()}
                    onOnboard={() => {
                      setIsOpen(false);
                      setShowWizard(true);
                    }}
                  />
                </div>
              )}
            </For>
          </div>

          {/* Footer links */}
          <div class="popup-list flex-none border-t border-bdr-subtle">
            <Show
              when={!isLocal()}
              fallback={
                <a
                  href="/settings"
                  class="popup-item cursor-pointer"
                  onClick={() => setIsOpen(false)}
                >
                  Settings
                </a>
              }
            >
              <a href="/settings" class="popup-item">
                Account Settings
              </a>
              <button class="popup-item cursor-pointer" onClick={() => console.log('Sign out')}>
                Sign Out
              </button>
            </Show>
          </div>
        </div>
      </Show>

      {/* Channel onboarding wizard */}
      <ChannelOnboardingWizard
        isOpen={showWizard()}
        onClose={() => setShowWizard(false)}
        onConnect={channel => {
          console.log('Channel connected:', channel);
          setShowWizard(false);
        }}
      />
    </div>
  );
}
