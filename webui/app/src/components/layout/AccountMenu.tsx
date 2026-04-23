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
} from '~/viewmodel/account-menu-vm';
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
        class="w-full flex items-center justify-between px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover/50 hover:text-primary transition-colors cursor-pointer"
        onClick={() => setIsExpanded(v => !v)}
      >
        <span class="font-mono">{props.label}</span>
        <span class="text-muted">({props.count})</span>
      </button>
      <Show when={isExpanded()}>
        <div class="pl-4">
          <For each={props.executors}>
            {exec => (
              <div class="flex items-center justify-between px-3 py-1 text-[10px]">
                <span class="font-mono text-secondary">{exec.name}</span>
                <button
                  class="text-muted hover:text-brand text-[9px] font-bold uppercase tracking-wide transition-colors cursor-pointer"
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
        class="w-full flex items-center gap-2 px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover/50 transition-colors cursor-pointer"
        onClick={() => setIsExpanded(v => !v)}
      >
        <span
          class={`w-1.5 h-1.5 rounded-full ${props.manager.isOnline ? 'bg-green-400' : 'bg-gray-500'}`}
        />
        <span>Manager Agent</span>
        <span class="text-muted text-[10px]">{props.manager.isOnline ? 'online' : 'offline'}</span>
      </button>
      <Show when={isExpanded()}>
        <div class="pl-4 py-1">
          <For each={props.manager.channels}>
            {(channel: ManagerChannel) => (
              <div class="flex items-center justify-between px-3 py-1 text-[10px]">
                <div class="flex items-center gap-1.5">
                  <span
                    class={`w-1 h-1 rounded-full ${channel.status === 'online' ? 'bg-green-400' : 'bg-gray-600'}`}
                  />
                  <span class="text-secondary">{channel.network}</span>
                </div>
                <Show
                  when={channel.url}
                  fallback={
                    <button
                      class="text-muted hover:text-brand text-[9px] uppercase tracking-wide cursor-pointer"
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
                    class="text-brand text-[9px] hover:underline"
                  >
                    Open
                  </a>
                </Show>
              </div>
            )}
          </For>
          <button
            class="w-full px-3 py-1.5 text-[10px] text-brand hover:bg-surface-hover/50 text-left transition-colors cursor-pointer"
            onClick={() => props.onOnboard?.()}
          >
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
        <div class="flex items-center justify-between px-3 py-2 border-b border-white/[0.1]">
          <span class="text-xs font-semibold text-heading">{props.team.name}</span>
          <span class="text-[9px] px-1.5 py-0.5 rounded bg-brand/10 text-brand font-medium">
            {getRoleLabel(props.team.role)}
          </span>
        </div>
      </Show>

      {/* Executors by OS */}
      <div class="py-1">
        <div class="px-3 py-1 text-[9px] text-muted uppercase tracking-wide font-bold">
          Executors
        </div>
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
          <div class="px-3 py-1.5 text-[10px] text-muted italic">No executors enrolled</div>
        </Show>
      </div>

      {/* Manager Agent */}
      <div class="border-t border-white/[0.1] py-1">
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
    <div class="relative z-50">
      {/* Trigger button */}
      <button
        class="flex items-center gap-2 rounded-lg px-2 py-1.5 text-sm text-secondary hover:bg-surface-hover/50 hover:text-heading transition-colors cursor-pointer focus-visible:ring-2 focus-visible:ring-cyan-400"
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
        <div class="absolute right-0 top-full z-50 mt-1 w-64 rounded-lg border border-default bg-surface-page shadow-lg shadow-black/30 overflow-hidden">
          {/* User info (platform mode) */}
          <Show when={!isLocal() && props.data.user}>
            <div class="px-3 py-2 border-b border-white/[0.1]">
              <div class="text-sm font-medium text-heading">{props.data.user!.name}</div>
              <div class="text-[10px] text-muted">{props.data.user!.email}</div>
            </div>
          </Show>

          {/* Team sections */}
          <div class="max-h-80 overflow-y-auto">
            <For each={props.data.teams}>
              {(team, index) => (
                <div classList={{ 'border-t border-white/[0.1]': index() > 0 }}>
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
          <div class="border-t border-white/[0.1] py-1">
            <Show
              when={!isLocal()}
              fallback={
                <a
                  href="/settings"
                  class="block px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover/50 hover:text-heading transition-colors cursor-pointer"
                  onClick={() => setIsOpen(false)}
                >
                  Settings
                </a>
              }
            >
              <a
                href="/settings"
                class="block px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover/50 hover:text-heading transition-colors"
              >
                Account Settings
              </a>
              <button
                class="w-full text-left px-3 py-1.5 text-xs text-secondary hover:bg-surface-hover/50 hover:text-heading transition-colors cursor-pointer"
                onClick={() => console.log('Sign out')}
              >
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
