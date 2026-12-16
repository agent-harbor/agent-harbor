/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Launch options modal for advanced task configuration.
 * Mirrors the TUI's launch options dialog with sandbox, agent,
 * and delivery settings.
 */

import { Show, For, createMemo, createResource, createSignal, onCleanup } from 'solid-js';

import { format, t } from '../../../l10n';
import { cancelLabel } from '../../task-details/cards/card-labels.js';
import { branchLabel, noRepositoryLabel, repositoryLabel } from './draftCardUtils.js';
import { FieldRow, INPUT_BASE, SECTION_LABEL, SELECT, TEXT_INPUT } from './FieldRow.js';
import { SchedulingSubSection } from './SchedulingSubSection.js';
import type { SchedulingVM } from '../../../viewmodel/scheduling-vm.js';
import {
  AccountPickerVM,
  accountChoiceLabel,
  type AccountPickerChoice,
} from '../../../viewmodel/account-picker-vm.js';
import { AccountPickerDialog } from '../../common/AccountPickerDialog.js';
import { Modal } from '../../common/Modal.js';
import { Switch } from '../../common/Switch.js';
import { buildOptionsForm } from '@agent-harbor/rest-client';
import type {
  AccountPickerItems,
  ExtensionOptionSchema,
  ExtensionsRequest,
  ExtensionsWithEntry,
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
  /**
   * Why the connected servers could not be read (POP-29's designed error
   * state); absent when they were. The section still offers this machine.
   */
  error?: string;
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
    if (total <= 1) {
      return format(t({ comment: 'agent: the agent type, e.g. claude' })`Account (${agent})`);
    }
    const number = agents.slice(0, index).filter(other => other === agent).length + 1;
    return format(
      t({
        comment:
          'agent: the agent type, e.g. claude; number: which of the draft’s agents of that type (2, 3, ...)',
      })`Account (${agent} #${number})`,
    );
  });
}

/** The required-features field's placeholder: feature names, which are never translated. */
const REQUIRED_FEATURES_EXAMPLE = 'os.linux, gpu.cuda';
/** The branch field's placeholder when the repository names no default branch: a branch name. */
const DEFAULT_BRANCH_EXAMPLE = 'main';

/** "Apply": the dialog's primary action and its key hint. */
const applyLabel = (): string => format(t({ ctx: 'verb' })`Apply`);
/** "Send to": the section and its segmented control. */
const sendToLabel = (): string => format(t`Send to`);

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
 * One Extension the launch dialog offers as a PER-TASK session toggle (EX13/EX17).
 *
 * Only `affects_sessions = true` Extensions are offered here — a `[[ui_plugins]]`-only
 * Extension (`affectsSessions === false`) is a workspace surface, not a per-task
 * session selection, so the dialog silently filters it out. The offered set is
 * sourced from the EX17 enablement list (`listExtensions` / `getExtensionDefaults`); each
 * entry carries its effective enablement (`enabledByDefault`) plus the EX13
 * `[[options]]` schema + resolved scope options, so the toggle can layer per-task
 * option overrides on top.
 */
export interface LaunchExtensionOption {
  /** The Extension name (`extensions.<name>`). */
  name: string;
  /** Human-readable title (falls back to the name). */
  title?: string;
  /** The EX10 `affects_sessions` classification; only `true` is offered here. */
  affectsSessions?: boolean;
  /** Whether the Extension is in the effective default set for this workspace/repo. */
  enabledByDefault: boolean;
  /** An optional pinned version carried into the `with` selector. */
  version?: string;
  /** The Extension's EX13 `[[options]]` schema (drives the per-task option form). */
  optionsSchema?: ExtensionOptionSchema[];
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
  onSchedule?: (options: LaunchOptions) => void | Promise<void>;
  /**
   * Session-affecting Extensions offered as per-task toggles (EX13/EX17). Absent /
   * empty degrades gracefully — the Extensions section is simply not rendered. The
   * dialog filters out any `affectsSessions === false` (`[[ui_plugins]]`-only)
   * entry, since those are workspace surfaces rather than per-task selections.
   */
  extensions?: LaunchExtensionOption[];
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
   * The **Send to** choice of the Advanced Launch dialog
   * (specs/WebUI-PRD.md, WHOME-AREQ4): where the home page's next message
   * goes. Absent: no Send to section (the dashboard's draft cards).
   */
  sendTo?: LaunchSendToSource;
}

/**
 * The Scheduling section of a launch (POP-29; specs/WebUI-PRD.md § Scheduling
 * sub-section): its ViewModel and what **Schedule** does. A rejected promise
 * keeps the dialog open with the reason under the section.
 */
export interface LaunchSchedulingSource {
  vm: SchedulingVM;
  onSchedule: (options: LaunchOptions) => void | Promise<void>;
}

/** One destination the Send to section offers. */
export interface LaunchSendToChoice {
  value: string;
  label: string;
  /** The segment's text when the label is long ("Auto"); the label is its tooltip. */
  short?: string;
}

export interface LaunchSendToSource {
  choices: LaunchSendToChoice[];
  /** The choice selected when the dialog opens. */
  initial: string;
  /** The models offered for the message; empty or absent shows no Model row. */
  models?: string[];
  /** The model selected when the dialog opens; empty for the default. */
  initialModel?: string;
  /**
   * What a **Coding task** needs (WHOME-AREQ4: "the agents, repository and
   * branch of a coding task"). Absent: the dialog says a coding task cannot be
   * launched from here.
   */
  codingTask?: LaunchCodingTaskSource;
  /** The coding task chosen earlier, when the dialog is opened again. */
  initialCodingTask?: LaunchCodingTaskChoice;
}

/** The Send to value that is a coding task: Account, Fleet and Scheduling apply to it. */
export const CODING_TASK_SEND_TO = 'coding-task';

/** A repository a coding task may run in; `id` `none` is a task with no repository. */
export interface LaunchRepositoryChoice {
  id: string;
  name: string;
  /** The Git URL the task request carries; absent for `none`. */
  url?: string;
  /** Offered as the branch when the operator types none. */
  defaultBranch?: string;
}

/** The repository id of a task that runs in no repository. */
export const NO_REPOSITORY_ID = 'none';

export interface LaunchCodingTaskSource {
  /** The agent types offered, the catalog's order (the first is the default). */
  agents: string[];
  /** The repositories offered; "No repository" is always offered first. */
  repositories: LaunchRepositoryChoice[];
  /** The account picker's items for `agent` in `repoUrl` (WPAR-AREQ4); absent: no Account row. */
  loadAccounts?: (agent: string, repoUrl?: string) => Promise<AccountPickerItems>;
}

/** The coding task the dialog chose. */
export interface LaunchCodingTaskChoice {
  agent: string;
  /** A {@link LaunchRepositoryChoice} id. */
  repository: string;
  /** Empty: the repository's default branch. */
  branch: string;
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
   * The per-task Extension overrides assembled from the Extensions toggles (EX13). This
   * is exactly the shape carried on `CreateTaskRequest.extensions`: structured `with`
   * selectors (with optional per-task `options`) + `without` removals. Empty when
   * no offered Extension deviates from its default.
   */
  extensions: ExtensionsRequest;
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
  /** The coding task's agent, repository and branch, when Send to is a coding task. */
  codingTask?: LaunchCodingTaskChoice;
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
  extensions: { with: [], without: [] },
  fleetServer: '',
  fleetExecutor: '',
  fleetRequires: [],
  accountChoices: [],
};

/**
 * The per-task enablement + option-override state the Extensions section tracks for
 * one offered Extension. `options` holds ONLY the per-task overrides the user typed
 * (deltas layered over the resolved scope options), never the full resolved map.
 */
interface ExtensionToggleState {
  enabled: boolean;
  options: Record<string, string>;
}

/**
 * Project the per-task Extensions toggle state into the structured
 * {@link ExtensionsRequest} carried on the task-create request (EX13):
 *
 * - a session-affecting Extension turned OFF relative to its default → `without`;
 * - one turned ON (was off by default), OR one carrying per-task option
 *   overrides, OR one with a pinned version → a structured `with` entry;
 * - an Extension left at its default with no overrides contributes nothing.
 *
 * `[[ui_plugins]]`-only Extensions (`affectsSessions === false`) are never projected —
 * they are not per-task session toggles.
 */
export function buildExtensionsRequest(
  offered: LaunchExtensionOption[],
  state: Record<string, ExtensionToggleState>,
): ExtensionsRequest {
  const withEntries: ExtensionsWithEntry[] = [];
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
      // Only a DEFAULT-enabled Extension turned off needs an explicit `without`
      // removal; a default-disabled Extension left off is already absent.
      if (extra.enabledByDefault) {
        without.push(extra.name);
      }
      continue;
    }

    const toggledOn = !extra.enabledByDefault;
    if (toggledOn || overrideKeys.length > 0 || extra.version !== undefined) {
      const entry: ExtensionsWithEntry = { name: extra.name };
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

  // WHOME-AREQ4: the coding task's agent, repository and branch.
  const codingSource = () => props.sendTo?.codingTask;
  const [codingAgent, setCodingAgent] = createSignal(
    props.sendTo?.initialCodingTask?.agent ?? props.sendTo?.codingTask?.agents[0] ?? '',
  );
  const [codingRepository, setCodingRepository] = createSignal(
    props.sendTo?.initialCodingTask?.repository ?? NO_REPOSITORY_ID,
  );
  const [codingBranch, setCodingBranch] = createSignal(
    props.sendTo?.initialCodingTask?.branch ?? '',
  );
  const codingRepositories = (): LaunchRepositoryChoice[] => [
    { id: NO_REPOSITORY_ID, name: noRepositoryLabel() },
    ...(codingSource()?.repositories ?? []).filter(repo => repo.id !== NO_REPOSITORY_ID),
  ];
  const chosenRepository = () => codingRepositories().find(repo => repo.id === codingRepository());
  /** Account, Fleet and Scheduling apply to a task: the dashboard's draft, or Send to a coding task. */
  const appliesToTask = () => !props.sendTo || sendTo() === CODING_TASK_SEND_TO;

  const updateOption = <K extends keyof LaunchOptions>(key: K, value: LaunchOptions[K]) => {
    setOptions(prev => ({ ...prev, [key]: value }));
  };

  // Per-task Extensions (EX13/EX17): only session-affecting Extensions are offered.
  const offeredExtensions = () => (props.extensions ?? []).filter(e => e.affectsSessions !== false);
  const [extensionsState, setExtensionsState] = createSignal<Record<string, ExtensionToggleState>>(
    {},
  );

  const extraEnabled = (extra: LaunchExtensionOption): boolean =>
    extensionsState()[extra.name]?.enabled ?? extra.enabledByDefault;

  const extraOptionValue = (extra: LaunchExtensionOption, key: string): string =>
    extensionsState()[extra.name]?.options?.[key] ?? '';

  const setExtensionEnabled = (extra: LaunchExtensionOption, enabled: boolean) => {
    setExtensionsState(prev => {
      const current = prev[extra.name] ?? { enabled: extra.enabledByDefault, options: {} };
      return { ...prev, [extra.name]: { ...current, enabled } };
    });
  };

  const setExtensionOption = (extra: LaunchExtensionOption, key: string, value: string) => {
    setExtensionsState(prev => {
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
  const accountAgents = (): string[] => {
    if (props.accounts) return props.accounts.agents;
    // On the home page the coding task's one agent has the one Account row.
    if (props.sendTo && sendTo() === CODING_TASK_SEND_TO && codingSource()?.loadAccounts) {
      return codingAgent() ? [codingAgent()] : [];
    }
    return [];
  };
  const loadAccountItems = (agent: string): Promise<AccountPickerItems> | undefined => {
    if (props.accounts) return props.accounts.load(agent);
    const load = codingSource()?.loadAccounts;
    return load?.(agent, chosenRepository()?.url);
  };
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
    const entry = accountChoices()[row];
    if (!entry) return;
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
    const pending = loadAccountItems(entry.agent);
    if (!pending) return;
    pending.then(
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
    // The VM outlives the dialog (the draft card keeps it), so the dialog
    // unsubscribes when it is disposed.
    const unsubscribe = props.schedulingVM.subscribe(state => setSchedulingEnabled(state.enabled));
    onCleanup(unsubscribe);
  }

  const scheduling = () => schedulingEnabled() && appliesToTask();

  const [scheduleError, setScheduleError] = createSignal<string>();
  const [scheduleBusy, setScheduleBusy] = createSignal(false);

  const handleApply = () => {
    // Fold the per-task Extensions toggle state into the structured `extensions` request
    // carried on the task-create request (EX13).
    const current: LaunchOptions = {
      ...options(),
      extensions: buildExtensionsRequest(offeredExtensions(), extensionsState()),
      fleetRequires: options().fleetServer ? parseRequiredFeatures(requiresText()) : [],
      accountChoices: accountChoices(),
      ...(props.sendTo ? { sendTo: sendTo(), sendToModel: sendToModel() } : {}),
      ...(props.sendTo && sendTo() === CODING_TASK_SEND_TO && codingSource()
        ? {
            codingTask: {
              agent: codingAgent(),
              repository: codingRepository(),
              branch: codingBranch().trim(),
            },
          }
        : {}),
    };
    if (scheduling() && props.onSchedule) {
      if (scheduleBusy()) return;
      setScheduleError(undefined);
      const pending = props.onSchedule(current);
      if (pending instanceof Promise) {
        // The dialog stays open until the server keeps the scheduled task, and
        // says why when it does not.
        setScheduleBusy(true);
        pending.then(
          () => {
            setScheduleBusy(false);
            props.onClose();
          },
          (error: unknown) => {
            setScheduleBusy(false);
            setScheduleError(error instanceof Error ? error.message : String(error));
          },
        );
        return;
      }
    } else {
      props.onApply(current);
    }
    props.onClose();
  };

  return (
    <Show when={props.isOpen}>
      <Modal
        title={format(t`Advanced Launch Options`)}
        onClose={() => props.onClose()}
        size="md"
        bodyClass="grid grid-cols-1 gap-6 p-5 md:grid-cols-[minmax(0,1fr)_13rem]"
        footerStart={
          <>
            <kbd class="kbd">{format(t({ ctx: 'keyboard key' })`Enter`)}</kbd> {applyLabel()}
            <span class="mx-2">•</span>
            <kbd class="kbd">{format(t({ ctx: 'keyboard key' })`Esc`)}</kbd> {cancelLabel()}
            <span class="mx-2">•</span>
            <kbd class="kbd">{format(t({ ctx: 'keyboard key' })`Space`)}</kbd>{' '}
            {format(t`Edit Value`)}
          </>
        }
        footer={
          <>
            <button type="button" class="btn btn-secondary" onClick={() => props.onClose()}>
              {cancelLabel()}
            </button>
            <button
              type="button"
              class="btn btn-primary"
              data-testid="launch-options-apply"
              disabled={scheduleBusy()}
              aria-busy={scheduleBusy() ? 'true' : undefined}
              onClick={() => handleApply()}
            >
              {scheduling() ? format(t({ ctx: 'verb' })`Schedule`) : applyLabel()}
            </button>
          </>
        }
        after={<Show when={accountPicker()}>{open => <AccountPickerDialog vm={open().vm} />}</Show>}
      >
        {/* Left column - Options */}
        <div class="space-y-6">
          <Show when={props.sendTo}>
            {source => (
              <OptionSection title={sendToLabel()}>
                <div class="space-y-3" data-testid="launch-send-to-section">
                  {/* The destinations side by side, the shared segmented
                      control (POP-29), the section's full width. */}
                  <div
                    class="segmented flex w-full"
                    role="radiogroup"
                    aria-label={sendToLabel()}
                    data-testid="launch-send-to"
                  >
                    <For each={source().choices}>
                      {choice => (
                        <button
                          type="button"
                          role="radio"
                          class="segmented-item"
                          aria-checked={sendTo() === choice.value}
                          title={choice.label}
                          data-testid={`launch-send-to-${choice.value}`}
                          onClick={() => setSendTo(choice.value)}
                        >
                          {choice.short ?? choice.label}
                        </button>
                      )}
                    </For>
                  </div>
                  <Show when={(source().models ?? []).length > 0}>
                    <SelectOption
                      label={format(t`Model`)}
                      value={sendToModel()}
                      options={['', ...(source().models ?? [])]}
                      labels={[
                        format(t({ ctx: 'model choice' })`Default`),
                        ...(source().models ?? []),
                      ]}
                      onChange={setSendToModel}
                      testId="launch-send-to-model"
                    />
                  </Show>
                  <Show when={sendTo() === CODING_TASK_SEND_TO}>
                    <Show
                      when={source().codingTask}
                      fallback={
                        <p
                          class="text-xs text-secondary"
                          data-testid="launch-coding-task-unavailable"
                        >
                          {format(
                            t`A coding task cannot be launched from this page: no agent catalog was read. Use the dashboard's task card.`,
                          )}
                        </p>
                      }
                    >
                      {coding => (
                        <div class="space-y-3" data-testid="launch-coding-task">
                          <Show
                            when={coding().agents.length > 0}
                            fallback={
                              <p
                                class="text-xs text-secondary"
                                data-testid="launch-coding-task-no-agents"
                              >
                                {format(
                                  t`No agent is configured on this server, so a coding task cannot start.`,
                                )}
                              </p>
                            }
                          >
                            <SelectOption
                              label={format(t`Agent`)}
                              value={codingAgent()}
                              options={coding().agents}
                              labels={coding().agents}
                              onChange={setCodingAgent}
                              testId="launch-coding-agent"
                            />
                          </Show>
                          <SelectOption
                            label={repositoryLabel()}
                            value={codingRepository()}
                            options={codingRepositories().map(repo => repo.id)}
                            labels={codingRepositories().map(repo => repo.name)}
                            onChange={setCodingRepository}
                            testId="launch-coding-repository"
                          />
                          <Show when={codingRepository() !== NO_REPOSITORY_ID}>
                            <FieldRow label={branchLabel()}>
                              <input
                                type="text"
                                aria-label={branchLabel()}
                                data-testid="launch-coding-branch"
                                value={codingBranch()}
                                onInput={e => setCodingBranch(e.currentTarget.value)}
                                placeholder={
                                  chosenRepository()?.defaultBranch ?? DEFAULT_BRANCH_EXAMPLE
                                }
                                class={TEXT_INPUT}
                              />
                            </FieldRow>
                          </Show>
                        </div>
                      )}
                    </Show>
                  </Show>
                </div>
              </OptionSection>
            )}
          </Show>
          <OptionSection title={format(t`Sandbox & Environment`)}>
            <SelectOption
              label={format(t`Sandbox Profile`)}
              value={options().sandboxProfile}
              options={['docker', 'copy-on-write', 'none']}
              labels={[
                format(t({ ctx: 'sandbox profile' })`Docker`),
                format(t({ ctx: 'sandbox profile' })`Copy-on-Write`),
                format(t({ ctx: 'sandbox profile' })`None`),
              ]}
              onChange={v => updateOption('sandboxProfile', v)}
            />
            <SelectOption
              label={format(t`Working Copy Mode`)}
              value={options().workingCopyMode}
              options={['copy', 'in-place']}
              labels={[format(t`Isolated Copy`), format(t`In-Place`)]}
              onChange={v => updateOption('workingCopyMode', v)}
            />
            <ToggleOption
              label={format(t`FS Snapshots`)}
              checked={options().fsSnapshots}
              onChange={v => updateOption('fsSnapshots', v)}
            />
          </OptionSection>

          <OptionSection title={format(t`Agent Configuration`)}>
            <ToggleOption
              label={format(t`Interactive Mode`)}
              checked={options().interactiveMode}
              onChange={v => updateOption('interactiveMode', v)}
            />
          </OptionSection>

          <OptionSection title={format(t({ ctx: 'remote desktop' })`Desktop`)}>
            <ToggleOption
              label={format(t`Enable Desktop`)}
              checked={options().withDesktop}
              onChange={v => updateOption('withDesktop', v)}
            />
            <Show when={options().withDesktop}>
              <FieldRow label={format(t`Session name`)}>
                <input
                  type="text"
                  aria-label={format(t`Session name`)}
                  value={options().withDesktopName}
                  onInput={e => updateOption('withDesktopName', e.currentTarget.value)}
                  placeholder={format(t`auto (leave blank)`)}
                  class={TEXT_INPUT}
                />
              </FieldRow>
              <ToggleOption
                label={format(t`Allow Shared Session`)}
                checked={options().allowDesktopSharing}
                onChange={v => updateOption('allowDesktopSharing', v)}
              />
            </Show>
          </OptionSection>

          <Show when={appliesToTask() && accountAgents().length > 0}>
            {/* WPAR-AREQ4 / ACCP-AREQ2: one Account row per agent of the draft. */}
            <OptionSection title={format(t({ ctx: 'noun' })`Account`)}>
              <div class="space-y-3" data-testid="launch-account-section">
                <For each={accountChoices()}>
                  {(entry, index) => (
                    <FieldRow label={accountLabels()[index()] ?? ''}>
                      <button
                        type="button"
                        ref={element => {
                          accountRowButtons[index()] = element;
                        }}
                        data-testid={`launch-account-row-${index()}`}
                        aria-haspopup="dialog"
                        aria-label={(() => {
                          const row = accountLabels()[index()] ?? '';
                          const choice = accountChoiceLabel(entry.choice);
                          return format(
                            t({
                              comment:
                                'row: the Account row, e.g. Account (claude); choice: the account or strategy chosen',
                            })`${row}: ${choice}`,
                          );
                        })()}
                        onClick={() => openAccountPicker(index())}
                        class={`${TEXT_INPUT} truncate text-start hover:border-brand/50`}
                      >
                        {accountChoiceLabel(entry.choice)}
                      </button>
                    </FieldRow>
                  )}
                </For>
              </div>
            </OptionSection>
          </Show>

          <Show when={appliesToTask() && props.fleet}>
            {/* Self-Hosted-Fleet M14: launch on a connected server. With none
                connected (or the list unreadable) the section still says where
                the task runs (POP-29's designed states). */}
            <OptionSection title={format(t({ ctx: 'noun' })`Fleet`)}>
              <div class="space-y-3" data-testid="launch-fleet-section">
                <FieldRow label={format(t`Run on`)}>
                  <select
                    data-testid="launch-fleet-server"
                    aria-label={format(t`Run on`)}
                    value={options().fleetServer}
                    onChange={e => chooseFleetServer(e.currentTarget.value)}
                    disabled={fleetServers().length === 0}
                    class={SELECT}
                  >
                    <option value="">{format(t`This machine`)}</option>
                    <For each={fleetServers()}>
                      {server => (
                        <option value={server.name}>
                          {server.state === 'online'
                            ? server.name
                            : (() => {
                                const name = server.name;
                                const state = server.state;
                                return format(
                                  t({
                                    comment:
                                      'name: a connected fleet server; state: its connection state, e.g. offline',
                                  })`${name} (${state})`,
                                );
                              })()}
                        </option>
                      )}
                    </For>
                  </select>
                </FieldRow>
                <Show when={props.fleet?.error}>
                  {error => (
                    <p
                      class="text-xs text-status-error-text"
                      role="alert"
                      data-testid="launch-fleet-error"
                    >
                      {(() => {
                        const reason = error();
                        return format(
                          t({
                            comment:
                              'reason: why the connected servers could not be read (server text)',
                          })`The connected servers could not be read: ${reason}. The task runs on this machine.`,
                        );
                      })()}
                    </p>
                  )}
                </Show>
                <Show when={!props.fleet?.error && fleetServers().length === 0}>
                  <p class="text-xs text-secondary" data-testid="launch-fleet-none">
                    {format(t`No server is connected to this machine, so the task runs here.`)}
                  </p>
                </Show>
                <Show when={options().fleetServer}>
                  <FieldRow label={format(t`Executor`)}>
                    <select
                      data-testid="launch-fleet-executor"
                      aria-label={format(t`Executor`)}
                      value={options().fleetExecutor}
                      onChange={e => updateOption('fleetExecutor', e.currentTarget.value)}
                      class={SELECT}
                    >
                      <option value="">{format(t`Server's choice`)}</option>
                      <For each={fleetExecutors() ?? []}>
                        {executor => (
                          <option value={executor.id}>
                            {(() => {
                              const os = executor.capabilities?.os ?? executor.os;
                              if (!os) return executor.id;
                              const id = executor.id;
                              return format(
                                t({
                                  comment:
                                    'id: a fleet executor id; os: its operating system, e.g. linux',
                                })`${id} (${os})`,
                              );
                            })()}
                          </option>
                        )}
                      </For>
                    </select>
                  </FieldRow>
                  <FieldRow label={format(t`Required features`)}>
                    <input
                      type="text"
                      data-testid="launch-fleet-requires"
                      aria-label={format(t`Required features`)}
                      value={requiresText()}
                      onInput={e => setRequiresText(e.currentTarget.value)}
                      placeholder={REQUIRED_FEATURES_EXAMPLE}
                      class={TEXT_INPUT}
                    />
                  </FieldRow>
                </Show>
              </div>
            </OptionSection>
          </Show>

          <OptionSection title={format(t`Task Management`)}>
            <SelectOption
              label={format(t`Delivery Method`)}
              value={options().deliveryMethod}
              options={['pr', 'branch', 'patch']}
              labels={[
                format(t({ ctx: 'delivery method' })`Pull Request`),
                format(t({ ctx: 'delivery method' })`Branch`),
                format(t({ ctx: 'delivery method' })`Patch`),
              ]}
              onChange={v => updateOption('deliveryMethod', v)}
            />
          </OptionSection>

          <Show when={appliesToTask() && props.schedulingVM}>
            {/* Phase S.8: cron + debounced /validate-schedule preview; POP-29
                puts it after Task Management. */}
            <SchedulingSubSection vm={props.schedulingVM!} />
            <Show when={scheduleError()}>
              {error => (
                <p
                  class="mt-2 text-xs text-status-error-text"
                  role="alert"
                  data-testid="launch-schedule-error"
                >
                  {(() => {
                    const reason = error();
                    return format(
                      t({
                        comment: 'reason: why the server did not keep the scheduled task',
                      })`Not scheduled: ${reason}`,
                    );
                  })()}
                </p>
              )}
            </Show>
          </Show>

          <Show when={offeredExtensions().length > 0}>
            {/* EX13/EX17: per-task session-affecting Extensions toggles. */}
            <OptionSection title={format(t`Extensions (this task)`)}>
              <div class="space-y-3" data-testid="launch-extensions-section">
                <For each={offeredExtensions()}>
                  {extra => (
                    <div class="space-y-2">
                      <FieldRow label={extra.title ?? extra.name}>
                        <Switch
                          testId={`extra-toggle-${extra.name}`}
                          checked={extraEnabled(extra)}
                          label={extra.title ?? extra.name}
                          onChange={on => setExtensionEnabled(extra, on)}
                        />
                      </FieldRow>
                      {/* EX13 schema-driven per-task option overrides, shown
                              only while the Extension is enabled for this task. */}
                      <Show when={extraEnabled(extra) && (extra.optionsSchema?.length ?? 0) > 0}>
                        <div class="space-y-2 border-s border-bdr ps-3">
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
                                        setExtensionOption(extra, field.key, e.currentTarget.value)
                                      }
                                      class={`w-36 ${INPUT_BASE}`}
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
                                      setExtensionOption(extra, field.key, e.currentTarget.value)
                                    }
                                    class="w-36 py-1.5 ps-3 text-sm"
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
        </div>

        {/* Right column - Launch shortcuts */}
        <div class="space-y-4">
          <h3 class={SECTION_LABEL}>{format(t`Launch Shortcuts`)}</h3>
          <div class="space-y-1">
            <For
              each={[
                { key: 't', label: format(t`Launch in new tab`) },
                { key: 's', label: format(t`Launch in split`) },
                { key: 'h', label: format(t`Horizontal split`) },
                { key: 'v', label: format(t`Vertical split`) },
              ]}
            >
              {shortcut => (
                <div class="flex items-center justify-between py-1">
                  <span class="text-sm text-primary">{shortcut.label}</span>
                  <kbd class="kbd">{shortcut.key}</kbd>
                </div>
              )}
            </For>
          </div>
          <div class="mt-4 border-t border-bdr pt-4">
            <h4 class={`${SECTION_LABEL} mb-2`}>{format(t`Focus variants`)}</h4>
            <div class="space-y-1">
              <For
                each={[
                  { key: 'T', label: format(t`New tab + focus`) },
                  { key: 'S', label: format(t`Split + focus`) },
                  { key: 'H', label: format(t`Horizontal + focus`) },
                  { key: 'V', label: format(t`Vertical + focus`) },
                ]}
              >
                {shortcut => (
                  <div class="flex items-center justify-between py-1">
                    <span class="text-sm text-primary">{shortcut.label}</span>
                    <kbd class="kbd">{shortcut.key}</kbd>
                  </div>
                )}
              </For>
            </div>
          </div>
        </div>
      </Modal>
    </Show>
  );
}

function OptionSection(props: { title: string; children: any }) {
  return (
    <div>
      <h3 class={`${SECTION_LABEL} mb-3`}>{props.title}</h3>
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
    <FieldRow label={props.label}>
      <select
        aria-label={props.label}
        data-testid={props.testId}
        value={props.value}
        onChange={e => props.onChange(e.currentTarget.value)}
        class={SELECT}
      >
        <For each={props.options}>
          {(opt, i) => <option value={opt}>{props.labels[i()]}</option>}
        </For>
      </select>
    </FieldRow>
  );
}

function ToggleOption(props: { label: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <FieldRow label={props.label}>
      <Switch checked={props.checked} label={props.label} onChange={props.onChange} />
    </FieldRow>
  );
}
