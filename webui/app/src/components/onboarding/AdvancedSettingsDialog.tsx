/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Non-mandatory "Advanced settings" trigger button and modal dialog shared by
 * every step of Agent Harbor's onboarding wizards (WebUI `OnboardingPageView`
 * and Electron Desktop App onboarding wizard; specs/User-Onboarding.md).
 *
 * Contains a tree-organized third-party session import control:
 * - Root node: parent checkbox (checked / indeterminate / unchecked) with
 *   expand/collapse chevron and status summary ("Import all" by default).
 * - Expandable children: one checkbox per canonical third-party agent
 *   supported by `crates/ah-cli/src/session_import.rs`.
 */

import { For, Show, createEffect, type JSX } from 'solid-js';

import { Modal } from '@agent-harbor/webui-shared/components/common/Modal';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { OnboardingAdvancedSettingsVM } from './session-import-settings';

/** Subtle sliders icon for the Advanced settings button. */
function SlidersIcon(): JSX.Element {
  return (
    <svg
      class="h-3.5 w-3.5 shrink-0"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M2.5 4h11M2.5 8h11M2.5 12h11" />
      <circle cx="5.5" cy="4" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="10.5" cy="8" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="6.5" cy="12" r="1.4" fill="currentColor" stroke="none" />
    </svg>
  );
}

/** Disclosure chevron matching FleetDialog's tree convention. */
function TreeChevron(props: { open: boolean }): JSX.Element {
  return (
    <svg
      class={`h-3.5 w-3.5 shrink-0 text-secondary transition-transform duration-fast ${
        props.open ? 'rotate-90' : ''
      }`}
      viewBox="0 0 12 12"
      fill="none"
      stroke="currentColor"
      stroke-width="1.6"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      data-chevron={props.open ? 'open' : 'closed'}
    >
      <path d="M4.5 2.5 8 6l-3.5 3.5" />
    </svg>
  );
}

/** Subtle counter-clockwise reset icon for "Reset to Import all". */
function ResetIcon(): JSX.Element {
  return (
    <svg
      class="h-3.5 w-3.5 shrink-0"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M3.25 6.25A5.25 5.25 0 1 1 4.2 11.4" />
      <path d="M3 2.75v3.5h3.5" />
    </svg>
  );
}

export interface AdvancedSettingsButtonProps {
  vm: OnboardingAdvancedSettingsVM;
  class?: string;
}

/**
 * Subtle, unobtrusive, non-mandatory "Advanced settings" button displayed on
 * every page/step of the onboarding wizard.
 */
export function AdvancedSettingsButton(props: AdvancedSettingsButtonProps): JSX.Element {
  return (
    <button
      type="button"
      data-advanced-settings-trigger=""
      data-testid="onboarding-advanced-settings-button"
      class={`focus-ring inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-bdr-subtle bg-surface-card/80 px-2.5 py-1.5 text-xs font-medium text-secondary backdrop-blur-sm transition-colors duration-fast hover:border-bdr-interactive hover:bg-surface-hover hover:text-primary ${
        props.class ?? ''
      }`}
      onClick={() => props.vm.open()}
    >
      <SlidersIcon />
      <span>{format(t`Advanced settings`)}</span>
      <Show when={props.vm.isCustomized()}>
        <span
          class="h-1.5 w-1.5 rounded-full bg-brand-primary"
          data-testid="onboarding-advanced-settings-customized-dot"
          aria-hidden="true"
        />
      </Show>
    </button>
  );
}

export interface AdvancedSettingsDialogProps {
  vm: OnboardingAdvancedSettingsVM;
}

/**
 * Modal dialog opened by "Advanced settings" containing the tree-organized
 * third-party session import control (defaulting to "Import all").
 */
export function AdvancedSettingsDialog(props: AdvancedSettingsDialogProps): JSX.Element {
  let parentCheckboxEl: HTMLInputElement | undefined;

  createEffect(() => {
    const open = props.vm.isOpen();
    const indeterminate = props.vm.parentCheckState() === 'some';
    if (open && parentCheckboxEl) {
      parentCheckboxEl.indeterminate = indeterminate;
    }
  });

  const summaryBadge = () => {
    const state = props.vm.parentCheckState();
    if (state === 'all') {
      return {
        label: format(t`Import all`),
        toneClass: 'bg-surface-overlay text-brand-primary border-brand-primary/40',
      };
    }
    if (state === 'none') {
      return {
        label: format(t`Off`),
        toneClass: 'bg-surface-hover text-secondary border-bdr',
      };
    }
    const count = props.vm.selectedCount();
    const total = props.vm.totalCount();
    return {
      label: format(
        t({
          comment: 'Selected count out of total supported third-party agents.',
        })`${count} of ${total}`,
      ),
      toneClass: 'bg-surface-hover text-primary border-bdr-interactive',
    };
  };

  return (
    <Show when={props.vm.isOpen()}>
      <Modal
        title={format(t`Advanced settings`)}
        subtitle={format(t`Optional preferences applied when onboarding finishes.`)}
        onClose={() => props.vm.close()}
        size="md"
        testId="onboarding-advanced-settings-dialog"
        backdropTestId="onboarding-advanced-settings-backdrop"
        closeTestId="onboarding-advanced-settings-close"
        footerStart={
          <Show
            when={props.vm.isCustomized()}
            fallback={
              <span class="text-xs text-secondary">
                {format(t`Default: import sessions from all supported agents.`)}
              </span>
            }
          >
            <button
              type="button"
              class="focus-ring inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-bdr-interactive bg-surface-overlay px-2.5 py-1 text-xs font-medium text-brand-primary transition-colors duration-fast hover:border-brand-primary hover:bg-surface-hover"
              data-testid="session-import-reset"
              onClick={() => props.vm.resetToDefault()}
            >
              <ResetIcon />
              <span>{format(t`Reset to Import all`)}</span>
            </button>
          </Show>
        }
        footer={
          <button
            type="button"
            class="btn btn-primary"
            data-testid="advanced-settings-done"
            onClick={() => props.vm.close()}
          >
            {format(t`Done`)}
          </button>
        }
      >
        <div class="flex flex-col gap-3">
          <p class="m-0 text-[11px] font-semibold tracking-wide text-secondary uppercase">
            {format(t`Session history`)}
          </p>

          <div
            role="group"
            aria-label={format(t`Third-party session import settings`)}
            class="rounded-lg border border-bdr bg-surface-card"
            data-testid="session-import-tree"
          >
            <div class="flex flex-col">
              {/* Root node header: chevron, checkbox, title, and status pill on one crisp centerline */}
              <div class="flex flex-col gap-1 px-3 py-3">
                <div class="flex items-center gap-2">
                  <button
                    type="button"
                    aria-expanded={props.vm.expanded()}
                    aria-controls="session-import-tree-children"
                    aria-label={
                      props.vm.expanded()
                        ? format(t`Collapse third-party agents`)
                        : format(t`Expand third-party agents`)
                    }
                    data-testid="session-import-tree-toggle"
                    class="focus-ring flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded text-secondary transition-colors duration-fast hover:bg-surface-hover hover:text-primary"
                    onClick={() => props.vm.toggleExpanded()}
                  >
                    <TreeChevron open={props.vm.expanded()} />
                  </button>

                  <label class="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 select-none">
                    <input
                      ref={el => {
                        parentCheckboxEl = el;
                        el.indeterminate = props.vm.parentCheckState() === 'some';
                      }}
                      type="checkbox"
                      checked={props.vm.parentCheckState() === 'all'}
                      aria-checked={
                        props.vm.parentCheckState() === 'some'
                          ? 'mixed'
                          : props.vm.parentCheckState() === 'all'
                      }
                      data-testid="session-import-select-all"
                      class="focus-ring h-4 w-4 shrink-0 cursor-pointer rounded border-bdr-interactive accent-[var(--action-primary)]"
                      onChange={() => props.vm.toggleAll()}
                    />
                    <span class="truncate text-sm font-medium text-heading">
                      {format(t`Import existing third-party agent sessions`)}
                    </span>
                  </label>

                  <button
                    type="button"
                    aria-expanded={props.vm.expanded()}
                    aria-controls="session-import-tree-children"
                    data-testid="session-import-summary"
                    class={`focus-ring shrink-0 cursor-pointer rounded-full border px-2.5 py-0.5 text-[11px] font-medium whitespace-nowrap transition-colors duration-fast hover:brightness-105 ${
                      summaryBadge().toneClass
                    }`}
                    onClick={() => props.vm.toggleExpanded()}
                    title={format(t`Show or hide individual third-party agents`)}
                  >
                    {summaryBadge().label}
                  </button>
                </div>

                <p class="m-0 pl-13.5 text-xs leading-relaxed text-pretty text-secondary">
                  {format(
                    t`Bring prior conversations from local coding agents into your workspace sidebar.`,
                  )}
                </p>
              </div>

              {/* Expandable child nodes: individual supported third-party agents */}
              <Show when={props.vm.expanded()}>
                <div
                  id="session-import-tree-children"
                  role="group"
                  aria-label={format(t`Supported third-party agents`)}
                  data-testid="session-import-tree-children"
                  class="border-t border-bdr px-3 pt-2.5 pb-3"
                >
                  <div class="ml-3 border-l border-bdr pl-4">
                    <ul class="m-0 grid list-none grid-cols-1 gap-x-3 gap-y-1 p-0 sm:grid-cols-2">
                      <For each={props.vm.agents()}>
                        {agent => (
                          <li class="m-0 p-0">
                            <label
                              data-testid={`session-import-agent-row-${agent.id}`}
                              class="flex cursor-pointer items-center gap-2.5 rounded-md px-2 py-1.5 text-sm text-primary transition-colors duration-fast select-none hover:bg-surface-hover"
                            >
                              <input
                                type="checkbox"
                                checked={props.vm.isAgentSelected(agent.id)}
                                data-testid={`session-import-agent-${agent.id}`}
                                class="focus-ring h-4 w-4 shrink-0 cursor-pointer rounded border-bdr-interactive accent-[var(--action-primary)]"
                                onChange={() => props.vm.toggleAgent(agent.id)}
                              />
                              <span class="truncate">{agent.label}</span>
                            </label>
                          </li>
                        )}
                      </For>
                    </ul>
                  </div>
                </div>
              </Show>
            </div>
          </div>
        </div>
      </Modal>
    </Show>
  );
}
