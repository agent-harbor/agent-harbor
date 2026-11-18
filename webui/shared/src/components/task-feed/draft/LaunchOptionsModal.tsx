/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Launch options modal for advanced task configuration.
 * Mirrors the TUI's launch options dialog with sandbox, agent,
 * and delivery settings.
 */

import {
  Show,
  For,
  createEffect,
  createMemo,
  createResource,
  createSignal,
  createUniqueId,
  onCleanup,
} from 'solid-js';

import { SchedulingSubSection } from './SchedulingSubSection.js';
import type { SchedulingVM } from '../../../viewmodel/scheduling-vm.js';
import {
  AccountPickerVM,
  accountChoiceLabel,
  type AccountPickerChoice,
} from '../../../viewmodel/account-picker-vm.js';
import { AccountPickerDialog } from '../../common/AccountPickerDialog.js';
import { buildOptionsForm } from '@agent-harbor/rest-client';
import type {
  AccountPickerItems,
  ExtraOptionSchema,
  ExtrasRequest,
  ExtrasWithEntry,
  FleetExecutor,
  FleetServer,
} from '@agent-harbor/rest-client';

/**
 * Where a task may be launched besides this machine (Self-Hosted-Fleet M14):
 * the local daemon's connected servers, and a reader of one server's
 * executors (read by the daemon over its connection). Absent, or with no
 * servers, the dialog offers no fleet target.
 */
export interface LaunchFleetSource {
  servers: FleetServer[];
  loadExecutors: (server: string) => Promise<FleetExecutor[]>;
}

/**
 * The account picker's source at task launch (WPAR-AREQ4, ACCP-AREQ2): the
 * agents of the draft, one Account row each, and a reader of what the picker
 * lists for one of them (`GET /api/v1/account-picker`). Absent, or with no
 * agent, the dialog shows no Account row.
 */
export interface LaunchAccountSource {
  /** The agent type of each agent of the draft, in the draft's order. */
  agents: string[];
  /** The picker's items for `agent`; the launch's repository policy applies. */
  load: (agent: string) => Promise<AccountPickerItems>;
}

/**
 * What a launch chose for one agent of the draft. `choice` is `null` while the
 * row is on its default; `agent` lets the launch drop a choice whose agent is
 * no longer the draft's at that position, so a pin never lands on another agent.
 */
export interface LaunchAccountChoice {
  agent: string;
  choice: AccountPickerChoice | null;
}

/**
 * The label of each Account row: `Account (claude)`, numbered (`Account
 * (claude #2)`) when the draft has the agent more than once.
 */
export function accountRowLabels(agents: readonly string[]): string[] {
  return agents.map((agent, index) => {
    const total = agents.filter(other => other === agent).length;
    if (total <= 1) return `Account (${agent})`;
    const before = agents.slice(0, index).filter(other => other === agent).length;
    return `Account (${agent} #${before + 1})`;
  });
}

/**
 * Split the dialog's required-features text (`os.linux, gpu.cuda@>=12`) into
 * one entry per feature, blanks dropped.
 */
export function parseRequiredFeatures(text: string): string[] {
  return text
    .split(/[\s,]+/)
    .map(feature => feature.trim())
    .filter(feature => feature.length > 0);
}

/**
 * One Extra the launch dialog offers as a PER-TASK session toggle (EX13/EX17).
 *
 * Only `affects_sessions = true` Extras are offered here — a `[[ui_plugins]]`-only
 * Extra (`affectsSessions === false`) is a workspace surface, not a per-task
 * session selection, so the dialog silently filters it out. The offered set is
 * sourced from the EX17 enablement list (`listExtras` / `getExtraDefaults`); each
 * entry carries its effective enablement (`enabledByDefault`) plus the EX13
 * `[[options]]` schema + resolved scope options, so the toggle can layer per-task
 * option overrides on top.
 */
export interface LaunchExtraOption {
  /** The Extra name (`extras.<name>`). */
  name: string;
  /** Human-readable title (falls back to the name). */
  title?: string;
  /** The EX10 `affects_sessions` classification; only `true` is offered here. */
  affectsSessions?: boolean;
  /** Whether the Extra is in the effective default set for this workspace/repo. */
  enabledByDefault: boolean;
  /** An optional pinned version carried into the `with` selector. */
  version?: string;
  /** The Extra's EX13 `[[options]]` schema (drives the per-task option form). */
  optionsSchema?: ExtraOptionSchema[];
  /** The resolved scope option values (shown as placeholders / defaults). */
  storedOptions?: Record<string, string>;
}

export interface LaunchOptionsModalProps {
  isOpen: boolean;
  onClose: () => void;
  onApply: (options: LaunchOptions) => void;
  /**
   * Optional Scheduling sub-section ViewModel (Phase S.8).  When supplied, a
   * Scheduling collapsible appears in the left column and the Apply button
   * label switches to "Schedule" while the sub-section is enabled.
   */
  schedulingVM?: SchedulingVM;
  /**
   * Callback invoked when the user clicks Apply while the Scheduling section
   * is enabled.  Bound to the scheduled-tasks creation REST path; falls back
   * to =onApply= for the standard launch path.
   */
  onSchedule?: (options: LaunchOptions) => void;
  /**
   * Session-affecting Extras offered as per-task toggles (EX13/EX17). Absent /
   * empty degrades gracefully — the Extras section is simply not rendered. The
   * dialog filters out any `affectsSessions === false` (`[[ui_plugins]]`-only)
   * entry, since those are workspace surfaces rather than per-task selections.
   */
  extras?: LaunchExtraOption[];
  /**
   * The fleet targets the dialog offers (Self-Hosted-Fleet M14). Absent or
   * empty: the task runs on this machine and no Fleet section is shown.
   */
  fleet?: LaunchFleetSource;
  /**
   * The account picker's source (WPAR-AREQ4): one Account row per agent of the
   * draft. Absent or with no agent, the dialog shows no Account row.
   */
  accounts?: LaunchAccountSource;
  /**
   * The **Send to** choice of the Advanced Launch Task dialog
   * (specs/WebUI-PRD.md, WHOME-AREQ4): where the home page's next message
   * goes. Absent: no Send to section (the dashboard's draft cards).
   */
  sendTo?: LaunchSendToSource;
  /** The dialog's title; "Advanced Launch Options" when absent. */
  title?: string;
}

/** One destination the Send to section offers. */
export interface LaunchSendToChoice {
  value: string;
  label: string;
}

export interface LaunchSendToSource {
  choices: LaunchSendToChoice[];
  /** The choice selected when the dialog opens. */
  initial: string;
  /** The models offered for the message; empty or absent shows no Model row. */
  models?: string[];
  /** The model selected when the dialog opens; empty for the default. */
  initialModel?: string;
}

export interface LaunchOptions {
  sandboxProfile: string;
  workingCopyMode: string;
  fsSnapshots: boolean;
  interactiveMode: boolean;
  deliveryMethod: string;
  withDesktop: boolean;
  withDesktopName: string;
  allowDesktopSharing: boolean;
  /**
   * The per-task Extra overrides assembled from the Extras toggles (EX13). This
   * is exactly the shape carried on `CreateTaskRequest.extras`: structured `with`
   * selectors (with optional per-task `options`) + `without` removals. Empty when
   * no offered Extra deviates from its default.
   */
  extras: ExtrasRequest;
  /**
   * The connected server to create the task on (Self-Hosted-Fleet M14); empty
   * for this machine.
   */
  fleetServer: string;
  /** That server's executor to place the task on; empty for the server's choice. */
  fleetExecutor: string;
  /** Executor features the task requires (`os.linux`, `gpu.cuda@>=12`). */
  fleetRequires: string[];
  /**
   * What the launch chose for each agent of the draft (the Account rows,
   * ACCP-AREQ2); empty when the dialog offers no Account row.
   */
  accountChoices: LaunchAccountChoice[];
  /** The Send to choice, when the dialog offered one (WHOME-AREQ4). */
  sendTo?: string;
  /** The model chosen for the message; empty for the default. */
  sendToModel?: string;
}

const DEFAULT_OPTIONS: LaunchOptions = {
  sandboxProfile: 'docker',
  workingCopyMode: 'copy',
  fsSnapshots: true,
  interactiveMode: true,
  deliveryMethod: 'pr',
  withDesktop: false,
  withDesktopName: '',
  allowDesktopSharing: false,
  extras: { with: [], without: [] },
  fleetServer: '',
  fleetExecutor: '',
  fleetRequires: [],
  accountChoices: [],
};

/**
 * The per-task enablement + option-override state the Extras section tracks for
 * one offered Extra. `options` holds ONLY the per-task overrides the user typed
 * (deltas layered over the resolved scope options), never the full resolved map.
 */
interface ExtraToggleState {
  enabled: boolean;
  options: Record<string, string>;
}

/**
 * Project the per-task Extras toggle state into the structured
 * {@link ExtrasRequest} carried on the task-create request (EX13):
 *
 * - a session-affecting Extra turned OFF relative to its default → `without`;
 * - one turned ON (was off by default), OR one carrying per-task option
 *   overrides, OR one with a pinned version → a structured `with` entry;
 * - an Extra left at its default with no overrides contributes nothing.
 *
 * `[[ui_plugins]]`-only Extras (`affectsSessions === false`) are never projected —
 * they are not per-task session toggles.
 */
export function buildExtrasRequest(
  offered: LaunchExtraOption[],
  state: Record<string, ExtraToggleState>,
): ExtrasRequest {
  const withEntries: ExtrasWithEntry[] = [];
  const without: string[] = [];

  for (const extra of offered) {
    if (extra.affectsSessions === false) {
      continue;
    }
    const current = state[extra.name];
    const enabled = current?.enabled ?? extra.enabledByDefault;
    const overrides = current?.options ?? {};
    const overrideKeys = Object.keys(overrides).filter(key => overrides[key] !== '');

    if (!enabled) {
      // Only a DEFAULT-enabled Extra turned off needs an explicit `without`
      // removal; a default-disabled Extra left off is already absent.
      if (extra.enabledByDefault) {
        without.push(extra.name);
      }
      continue;
    }

    const toggledOn = !extra.enabledByDefault;
    if (toggledOn || overrideKeys.length > 0 || extra.version !== undefined) {
      const entry: ExtrasWithEntry = { name: extra.name };
      if (extra.version !== undefined) {
        entry.version = extra.version;
      }
      if (overrideKeys.length > 0) {
        entry.options = Object.fromEntries(overrideKeys.map(key => [key, overrides[key]!]));
      }
      withEntries.push(entry);
    }
  }

  return { with: withEntries, without };
}

export function LaunchOptionsModal(props: LaunchOptionsModalProps) {
  const [options, setOptions] = createSignal<LaunchOptions>({ ...DEFAULT_OPTIONS });
  const [sendTo, setSendTo] = createSignal(props.sendTo?.initial ?? '');
  const [sendToModel, setSendToModel] = createSignal(props.sendTo?.initialModel ?? '');

  const updateOption = <K extends keyof LaunchOptions>(key: K, value: LaunchOptions[K]) => {
    setOptions(prev => ({ ...prev, [key]: value }));
  };

  // Per-task Extras (EX13/EX17): only session-affecting Extras are offered.
  const offeredExtras = () => (props.extras ?? []).filter(e => e.affectsSessions !== false);
  const [extrasState, setExtrasState] = createSignal<Record<string, ExtraToggleState>>({});

  const extraEnabled = (extra: LaunchExtraOption): boolean =>
    extrasState()[extra.name]?.enabled ?? extra.enabledByDefault;

  const extraOptionValue = (extra: LaunchExtraOption, key: string): string =>
    extrasState()[extra.name]?.options?.[key] ?? '';

  const setExtraEnabled = (extra: LaunchExtraOption, enabled: boolean) => {
    setExtrasState(prev => {
      const current = prev[extra.name] ?? { enabled: extra.enabledByDefault, options: {} };
      return { ...prev, [extra.name]: { ...current, enabled } };
    });
  };

  const setExtraOption = (extra: LaunchExtraOption, key: string, value: string) => {
    setExtrasState(prev => {
      const current = prev[extra.name] ?? { enabled: extra.enabledByDefault, options: {} };
      return {
        ...prev,
        [extra.name]: { ...current, options: { ...current.options, [key]: value } },
      };
    });
  };

  // Self-Hosted-Fleet M14: the fleet target, and the chosen server's
  // executors (read when a server is chosen).
  const fleetServers = () => props.fleet?.servers ?? [];
  const [requiresText, setRequiresText] = createSignal('');
  const [fleetExecutors] = createResource(
    () => options().fleetServer || undefined,
    async server => {
      try {
        return (await props.fleet?.loadExecutors(server)) ?? [];
      } catch {
        return [] as FleetExecutor[];
      }
    },
  );
  const chooseFleetServer = (server: string) => {
    setOptions(prev => ({ ...prev, fleetServer: server, fleetExecutor: '' }));
  };

  // WPAR-AREQ4: one Account row per agent of the draft. A choice is kept while
  // the agent at its position is unchanged; otherwise the row is on its default.
  const accountAgents = () => props.accounts?.agents ?? [];
  const [storedAccountChoices, setStoredAccountChoices] = createSignal<LaunchAccountChoice[]>([]);
  const accountChoices = createMemo((): LaunchAccountChoice[] =>
    accountAgents().map((agent, index) => {
      const stored = storedAccountChoices()[index];
      return { agent, choice: stored && stored.agent === agent ? stored.choice : null };
    }),
  );
  const accountLabels = createMemo(() => accountRowLabels(accountAgents()));
  const [accountPicker, setAccountPicker] = createSignal<
    { row: number; vm: AccountPickerVM } | undefined
  >(undefined);
  const accountRowButtons: Array<HTMLButtonElement | undefined> = [];
  // Which request the open picker's items are for: an answer to an earlier one
  // (the picker was closed and another opened) is dropped.
  let accountPickerGeneration = 0;

  const closeAccountPicker = (row: number) => {
    accountPickerGeneration += 1;
    setAccountPicker(undefined);
    // Focus returns to the row that opened the picker.
    queueMicrotask(() => accountRowButtons[row]?.focus());
  };

  const openAccountPicker = (row: number) => {
    const source = props.accounts;
    const entry = accountChoices()[row];
    if (!source || !entry) return;
    const generation = ++accountPickerGeneration;
    const vm = new AccountPickerVM({
      agent: entry.agent,
      current: entry.choice,
      onChoose: choice => {
        setStoredAccountChoices(() => {
          const next = [...accountChoices()];
          next[row] = { agent: entry.agent, choice };
          return next;
        });
        closeAccountPicker(row);
      },
      onClose: () => closeAccountPicker(row),
    });
    setAccountPicker({ row, vm });
    source.load(entry.agent).then(
      items => {
        if (generation === accountPickerGeneration) vm.setItems(items);
      },
      error => {
        if (generation === accountPickerGeneration) {
          vm.setError(error instanceof Error ? error.message : String(error));
        }
      },
    );
  };

  // Track Scheduling section state so the Apply button label can switch.
  const [schedulingEnabled, setSchedulingEnabled] = createSignal<boolean>(
    props.schedulingVM?.enabled ?? false,
  );
  if (props.schedulingVM) {
    const unsubscribe = props.schedulingVM.subscribe(state => setSchedulingEnabled(state.enabled));
    // SolidJS components keep their effect graph alive until the parent
    // disposes them; the modal mounts/unmounts via <Show>, so the unsubscribe
    // happens implicitly when the closure drops.  Stash on a stable handle for
    // future cleanup wiring.
    void unsubscribe;
  }

  // A modal dialog: Escape closes it without applying. Listened for on the
  // document (focus may be on the page behind), in the bubble phase so a
  // picker opened inside it handles its own Escape first, and consumed so a
  // page-level handler does not act on the same press.
  const titleId = createUniqueId();
  createEffect(() => {
    if (!props.isOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      e.preventDefault();
      props.onClose();
    };
    document.addEventListener('keydown', onKey);
    onCleanup(() => document.removeEventListener('keydown', onKey));
  });

  const handleApply = () => {
    // Fold the per-task Extras toggle state into the structured `extras` request
    // carried on the task-create request (EX13).
    const current: LaunchOptions = {
      ...options(),
      extras: buildExtrasRequest(offeredExtras(), extrasState()),
      fleetRequires: options().fleetServer ? parseRequiredFeatures(requiresText()) : [],
      accountChoices: accountChoices(),
      ...(props.sendTo ? { sendTo: sendTo(), sendToModel: sendToModel() } : {}),
    };
    if (schedulingEnabled() && props.onSchedule) {
      props.onSchedule(current);
    } else {
      props.onApply(current);
    }
    props.onClose();
  };

  return (
    <Show when={props.isOpen}>
      <div
        class="fixed inset-0 z-50 flex items-center justify-center bg-black/60"
        onClick={() => props.onClose()}
      >
        <div
          class="w-full max-w-2xl rounded-xl border border-bdr bg-surface-overlay shadow-2xl"
          role="dialog"
          aria-modal="true"
          aria-labelledby={titleId}
          onClick={e => e.stopPropagation()}
        >
          {/* Header */}
          <div class="flex items-center justify-between border-b border-bdr px-6 py-4">
            <h2 id={titleId} class="text-lg font-bold text-heading">
              {props.title ?? 'Advanced Launch Options'}
            </h2>
            <button
              onClick={() => props.onClose()}
              class="text-secondary hover:text-heading transition-colors"
              aria-label="Close"
            >
              ✕
            </button>
          </div>

          {/* Body - 2 column layout */}
          <div class="grid grid-cols-1 md:grid-cols-2 gap-6 p-6">
            {/* Left column - Options */}
            <div class="space-y-6">
              <Show when={props.sendTo}>
                {source => (
                  <OptionSection title="Send to">
                    <div class="space-y-3" data-testid="launch-send-to-section">
                      <SelectOption
                        label="Destination"
                        value={sendTo()}
                        options={source().choices.map(c => c.value)}
                        labels={source().choices.map(c => c.label)}
                        onChange={setSendTo}
                        testId="launch-send-to"
                      />
                      <Show when={(source().models ?? []).length > 0}>
                        <SelectOption
                          label="Model"
                          value={sendToModel()}
                          options={['', ...(source().models ?? [])]}
                          labels={['Default', ...(source().models ?? [])]}
                          onChange={setSendToModel}
                          testId="launch-send-to-model"
                        />
                      </Show>
                    </div>
                  </OptionSection>
                )}
              </Show>
              <OptionSection title="Sandbox & Environment">
                <SelectOption
                  label="Sandbox Profile"
                  value={options().sandboxProfile}
                  options={['docker', 'copy-on-write', 'none']}
                  labels={['Docker', 'Copy-on-Write', 'None']}
                  onChange={v => updateOption('sandboxProfile', v)}
                />
                <SelectOption
                  label="Working Copy Mode"
                  value={options().workingCopyMode}
                  options={['copy', 'in-place']}
                  labels={['Isolated Copy', 'In-Place']}
                  onChange={v => updateOption('workingCopyMode', v)}
                />
                <ToggleOption
                  label="FS Snapshots"
                  checked={options().fsSnapshots}
                  onChange={v => updateOption('fsSnapshots', v)}
                />
              </OptionSection>

              <OptionSection title="Agent Configuration">
                <ToggleOption
                  label="Interactive Mode"
                  checked={options().interactiveMode}
                  onChange={v => updateOption('interactiveMode', v)}
                />
              </OptionSection>

              <OptionSection title="Desktop">
                <ToggleOption
                  label="Enable Desktop"
                  checked={options().withDesktop}
                  onChange={v => updateOption('withDesktop', v)}
                />
                <Show when={options().withDesktop}>
                  <div class="flex items-center justify-between">
                    <span class="text-sm text-primary">Session Name (blank for auto)</span>
                    <input
                      type="text"
                      value={options().withDesktopName}
                      onInput={e => updateOption('withDesktopName', e.currentTarget.value)}
                      placeholder="auto"
                      class="w-36 rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary placeholder-muted focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                    />
                  </div>
                  <ToggleOption
                    label="Allow Shared Session"
                    checked={options().allowDesktopSharing}
                    onChange={v => updateOption('allowDesktopSharing', v)}
                  />
                </Show>
              </OptionSection>

              <Show when={accountAgents().length > 0}>
                {/* WPAR-AREQ4 / ACCP-AREQ2: one Account row per agent of the draft. */}
                <OptionSection title="Account">
                  <div class="space-y-3" data-testid="launch-account-section">
                    <For each={accountChoices()}>
                      {(entry, index) => (
                        <div class="flex items-center justify-between gap-3">
                          <span class="text-sm text-primary">{accountLabels()[index()]}</span>
                          <button
                            type="button"
                            ref={element => {
                              accountRowButtons[index()] = element;
                            }}
                            data-testid={`launch-account-row-${index()}`}
                            aria-haspopup="dialog"
                            aria-label={`${accountLabels()[index()]}: ${accountChoiceLabel(entry.choice)}`}
                            onClick={() => openAccountPicker(index())}
                            class="w-44 truncate rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-left text-sm text-primary hover:border-brand/50 focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                          >
                            {accountChoiceLabel(entry.choice)}
                          </button>
                        </div>
                      )}
                    </For>
                  </div>
                </OptionSection>
              </Show>

              <Show when={fleetServers().length > 0}>
                {/* Self-Hosted-Fleet M14: launch on a connected server. */}
                <OptionSection title="Fleet">
                  <div class="space-y-3" data-testid="launch-fleet-section">
                    <div class="flex items-center justify-between">
                      <span class="text-sm text-primary">Run on</span>
                      <select
                        data-testid="launch-fleet-server"
                        aria-label="Run on"
                        value={options().fleetServer}
                        onChange={e => chooseFleetServer(e.currentTarget.value)}
                        class="w-44 appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                      >
                        <option value="">This machine</option>
                        <For each={fleetServers()}>
                          {server => (
                            <option value={server.name}>
                              {server.state === 'online'
                                ? server.name
                                : `${server.name} (${server.state})`}
                            </option>
                          )}
                        </For>
                      </select>
                    </div>
                    <Show when={options().fleetServer}>
                      <div class="flex items-center justify-between">
                        <span class="text-sm text-primary">Executor</span>
                        <select
                          data-testid="launch-fleet-executor"
                          aria-label="Executor"
                          value={options().fleetExecutor}
                          onChange={e => updateOption('fleetExecutor', e.currentTarget.value)}
                          class="w-44 appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                        >
                          <option value="">Server's choice</option>
                          <For each={fleetExecutors() ?? []}>
                            {executor => (
                              <option value={executor.id}>
                                {(executor.capabilities?.os ?? executor.os)
                                  ? `${executor.id} (${executor.capabilities?.os ?? executor.os})`
                                  : executor.id}
                              </option>
                            )}
                          </For>
                        </select>
                      </div>
                      <div class="flex items-center justify-between">
                        <span class="text-sm text-primary">Required features</span>
                        <input
                          type="text"
                          data-testid="launch-fleet-requires"
                          aria-label="Required features"
                          value={requiresText()}
                          onInput={e => setRequiresText(e.currentTarget.value)}
                          placeholder="os.linux, gpu.cuda"
                          class="w-44 rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary placeholder-muted focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                        />
                      </div>
                    </Show>
                  </div>
                </OptionSection>
              </Show>

              <OptionSection title="Task Management">
                <SelectOption
                  label="Delivery Method"
                  value={options().deliveryMethod}
                  options={['pr', 'branch', 'patch']}
                  labels={['Pull Request', 'Branch', 'Patch']}
                  onChange={v => updateOption('deliveryMethod', v)}
                />
              </OptionSection>

              <Show when={offeredExtras().length > 0}>
                {/* EX13/EX17: per-task session-affecting Extras toggles. */}
                <OptionSection title="Extras (this task)">
                  <div class="space-y-3" data-testid="launch-extras-section">
                    <For each={offeredExtras()}>
                      {extra => (
                        <div class="space-y-2">
                          <div class="flex items-center justify-between">
                            <span class="text-sm text-primary">{extra.title ?? extra.name}</span>
                            <div
                              data-testid={`extra-toggle-${extra.name}`}
                              role="switch"
                              aria-checked={extraEnabled(extra)}
                              aria-label={extra.title ?? extra.name}
                              class={`flex h-5 w-9 cursor-pointer items-center rounded-full px-0.5 transition-colors ${extraEnabled(extra) ? 'bg-brand/60' : 'bg-surface-hover'}`}
                              onClick={() => setExtraEnabled(extra, !extraEnabled(extra))}
                            >
                              <div
                                class={`h-4 w-4 rounded-full transition-transform ${extraEnabled(extra) ? 'translate-x-4 bg-brand' : 'translate-x-0 bg-secondary'}`}
                              />
                            </div>
                          </div>
                          {/* EX13 schema-driven per-task option overrides, shown
                              only while the Extra is enabled for this task. */}
                          <Show
                            when={extraEnabled(extra) && (extra.optionsSchema?.length ?? 0) > 0}
                          >
                            <div class="space-y-2 border-l border-bdr pl-3">
                              <For each={buildOptionsForm(extra.optionsSchema ?? [])}>
                                {field => (
                                  <div class="flex items-center justify-between gap-2">
                                    <span class="text-xs text-secondary">{field.label}</span>
                                    <Show
                                      when={field.control === 'select'}
                                      fallback={
                                        <input
                                          type={field.control === 'number' ? 'number' : 'text'}
                                          data-testid={`extra-option-${extra.name}-${field.key}`}
                                          value={extraOptionValue(extra, field.key)}
                                          placeholder={
                                            extra.storedOptions?.[field.key] ?? field.default ?? ''
                                          }
                                          onInput={e =>
                                            setExtraOption(extra, field.key, e.currentTarget.value)
                                          }
                                          class="w-36 rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary placeholder-muted focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                                        />
                                      }
                                    >
                                      <select
                                        data-testid={`extra-option-${extra.name}-${field.key}`}
                                        value={
                                          extraOptionValue(extra, field.key) ||
                                          extra.storedOptions?.[field.key] ||
                                          field.default ||
                                          ''
                                        }
                                        onChange={e =>
                                          setExtraOption(extra, field.key, e.currentTarget.value)
                                        }
                                        class="w-36 appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                                      >
                                        <For each={field.choices ?? []}>
                                          {choice => <option value={choice}>{choice}</option>}
                                        </For>
                                      </select>
                                    </Show>
                                  </div>
                                )}
                              </For>
                            </div>
                          </Show>
                        </div>
                      )}
                    </For>
                  </div>
                </OptionSection>
              </Show>

              <Show when={props.schedulingVM}>
                {/* Phase S.8: cron + debounced /validate-schedule preview. */}
                <SchedulingSubSection vm={props.schedulingVM!} />
              </Show>
            </div>

            {/* Right column - Launch shortcuts */}
            <div class="space-y-4">
              <h3 class="text-sm font-bold text-secondary uppercase tracking-wide">
                Launch Shortcuts
              </h3>
              <div class="space-y-2">
                <For
                  each={[
                    { key: 't', label: 'Launch in new tab' },
                    { key: 's', label: 'Launch in split' },
                    { key: 'h', label: 'Horizontal split' },
                    { key: 'v', label: 'Vertical split' },
                  ]}
                >
                  {shortcut => (
                    <div class="flex items-center justify-between rounded-lg border border-bdr bg-surface-hover/50 px-3 py-2">
                      <span class="text-sm text-primary">{shortcut.label}</span>
                      <kbd class="rounded border border-bdr bg-surface-hover px-2 py-0.5 font-mono text-xs text-secondary">
                        {shortcut.key}
                      </kbd>
                    </div>
                  )}
                </For>
              </div>
              <div class="mt-4 border-t border-bdr pt-4">
                <h4 class="text-xs font-bold text-muted uppercase mb-2">Focus variants</h4>
                <div class="space-y-2">
                  <For
                    each={[
                      { key: 'T', label: 'New tab + focus' },
                      { key: 'S', label: 'Split + focus' },
                      { key: 'H', label: 'Horizontal + focus' },
                      { key: 'V', label: 'Vertical + focus' },
                    ]}
                  >
                    {shortcut => (
                      <div class="flex items-center justify-between rounded-lg border border-bdr bg-surface-hover/50 px-3 py-2">
                        <span class="text-sm text-primary">{shortcut.label}</span>
                        <kbd class="rounded border border-bdr bg-surface-hover px-2 py-0.5 font-mono text-xs text-secondary">
                          {shortcut.key}
                        </kbd>
                      </div>
                    )}
                  </For>
                </div>
              </div>
            </div>
          </div>

          {/* Footer */}
          <div class="flex items-center justify-between border-t border-bdr px-6 py-4">
            <div class="text-xs text-muted">
              <kbd class="text-secondary font-bold">Enter</kbd> Apply
              <span class="mx-2">•</span>
              <kbd class="text-secondary font-bold">Esc</kbd> Cancel
              <span class="mx-2">•</span>
              <kbd class="text-secondary font-bold">Space</kbd> Edit Value
            </div>
            <div class="flex gap-2">
              <button
                onClick={() => props.onClose()}
                class="rounded-lg border border-bdr bg-surface-hover px-4 py-2 text-sm text-primary hover:bg-surface-overlay transition-colors"
              >
                Cancel
              </button>
              <button
                data-testid="launch-options-apply"
                onClick={() => handleApply()}
                class="rounded-lg bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)] transition-all"
              >
                {schedulingEnabled() ? 'Schedule' : 'Apply'}
              </button>
            </div>
          </div>
        </div>
        <Show when={accountPicker()}>{open => <AccountPickerDialog vm={open().vm} />}</Show>
      </div>
    </Show>
  );
}

function OptionSection(props: { title: string; children: any }) {
  return (
    <div>
      <h3 class="mb-3 text-sm font-bold text-secondary uppercase tracking-wide">{props.title}</h3>
      <div class="space-y-3">{props.children}</div>
    </div>
  );
}

function SelectOption(props: {
  label: string;
  value: string;
  options: string[];
  labels: string[];
  onChange: (v: string) => void;
  testId?: string;
}) {
  return (
    <div class="flex items-center justify-between">
      <span class="text-sm text-primary">{props.label}</span>
      <div class="relative">
        <select
          aria-label={props.label}
          data-testid={props.testId}
          value={props.value}
          onChange={e => props.onChange(e.currentTarget.value)}
          class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer"
        >
          <For each={props.options}>
            {(opt, i) => <option value={opt}>{props.labels[i()]}</option>}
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
    </div>
  );
}

function ToggleOption(props: { label: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div class="flex items-center justify-between">
      <span class="text-sm text-primary">{props.label}</span>
      <div
        class={`flex h-5 w-9 cursor-pointer items-center rounded-full px-0.5 transition-colors ${props.checked ? 'bg-brand/60' : 'bg-surface-hover'}`}
        onClick={() => props.onChange(!props.checked)}
      >
        <div
          class={`h-4 w-4 rounded-full transition-transform ${props.checked ? 'translate-x-4 bg-brand' : 'translate-x-0 bg-secondary'}`}
        />
      </div>
    </div>
  );
}
