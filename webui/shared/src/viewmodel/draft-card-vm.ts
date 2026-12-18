/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DraftCard ViewModel
 *
 * Pure presentation ViewModel for the DraftTaskCard component. Encapsulates
 * all display logic: prompt display (truncation, placeholder), save status
 * mapping, agent selection display, validation state (empty prompt, no agents,
 * can execute), focus/edit state, and selection styling.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from draft data plus external focus/selection state. Can be tested
 * entirely without a browser or DOM.
 *
 * **Usage**:
 * ```typescript
 * const vm = new DraftCardVM({
 *   draft: myDraft,
 *   isSelected: false,
 *   prompt: 'Build a REST API',
 *   saveStatus: 'saved',
 *   selectedRepository: { id: '1', name: 'my-repo', url: '...' },
 *   selectedBranch: 'main',
 *   agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 2 }],
 *   canSubmit: true,
 *   isSubmitting: false,
 * });
 *
 * vm.prompt;                // 'Build a REST API'
 * vm.saveStatus;            // 'saved' (enum - View maps to colors/text)
 * vm.isPromptEmpty;         // false
 * vm.hasAgentsSelected;     // true
 * vm.totalAgentInstances;   // 2
 * vm.canSubmit;             // true
 * ```
 */

import type { CreateTaskRequest, DraftTask } from '../api.js';
import type { SaveStatusType } from '../components/task-feed/draft/SaveStatus.js';
import type {
  AgentSelection,
  DraftRepository,
} from '../components/task-feed/draft/draftCardUtils.js';
import type {
  LaunchExtensionOption,
  LaunchOptions,
  LaunchFleetSource,
  LaunchAccountSource,
  LaunchSchedulingSource,
} from '../components/task-feed/draft/LaunchOptionsModal.js';
import { format, t, tn } from '../l10n';
import type { DraftSaveState } from '../state/types/index.js';
import type { SpecSuggestionItem } from './spec-suggestions-vm.js';

/** `Prompt is required`: the validation message of an empty prompt (both forms). */
function promptRequiredLabel(): string {
  return format(t`Prompt is required`);
}

// =============================================================================
// Spec Suggestions Props (sub-interface for DraftCardViewProps)
// =============================================================================

/**
 * Props for the spec suggestions panel, passed through from DraftContext
 * to the view via the ViewModel.
 */
export interface SpecSuggestionsProps {
  items: SpecSuggestionItem[];
  status: 'idle' | 'searching' | 'results' | 'error';
  error: string;
  hasManualOverrides: boolean;
  isPanelVisible: boolean;
  isCollapsed: boolean;
  selectedCount: number;
  totalCount: number;
  onToggleCollapse: () => void;
  onCycleFileState: (filePath: string) => void;
  onClearOverrides: () => void;
}

// =============================================================================
// Pure helper functions
// =============================================================================

// NOTE: Save status → display mapping (colors, text, icons) belongs in the View layer.
// The ViewModel exposes only the enum value `saveStatus: SaveStatusType`.
// See: components/task-feed/draft/SaveStatus.tsx for the View-layer mapping.

/** Maximum number of characters shown in the prompt before truncation. */
const PROMPT_TRUNCATION_LENGTH = 100;

/**
 * Truncates a prompt string to a maximum length, appending ellipsis if needed.
 *
 * @param prompt - The full prompt text
 * @param maxLength - Maximum character length before truncation (default: 100)
 * @returns The possibly-truncated prompt string
 */
export const truncateDraftPrompt = (
  prompt: string,
  maxLength = PROMPT_TRUNCATION_LENGTH,
): string => {
  if (prompt.length > maxLength) {
    return `${prompt.slice(0, maxLength)}...`;
  }
  return prompt;
};

/**
 * Counts total agent instances across all selections.
 *
 * @param selections - Array of agent selections with instance counts
 * @returns Total number of agent instances
 */
export const countTotalAgentInstances = (selections: AgentSelection[]): number =>
  selections.reduce((total, selection) => total + selection.instances, 0);

/**
 * Formats agent selections into a human-readable summary string.
 *
 * Examples:
 * - No agents: 'No agents selected'
 * - Single agent: 'Claude 3.5 Sonnet (x2)'
 * - Multiple agents: '2 models, 3 instances'
 *
 * @param selections - Array of agent selections
 * @returns Human-readable summary of agent selections
 */
export const formatAgentSummary = (selections: AgentSelection[]): string => {
  if (selections.length === 0) {
    return format(t`No agents selected`);
  }

  const totalInstances = countTotalAgentInstances(selections);

  if (selections.length === 1) {
    const sel = selections[0]!;
    if (totalInstances <= 1) return sel.model;
    const model = sel.model;
    const instances = String(sel.instances);
    return format(
      t({
        comment: 'model: the model name; instances: how many instances of it run',
      })`${model} (×${instances})`,
    );
  }

  // Both counts are at least 2 here. The plural follows the instances; a
  // language whose "models" also inflects by count needs a two-selector typed ID.
  const count = totalInstances;
  const models = selections.length;
  return format(
    tn(
      '{$models} models, {$count} instance',
      '{$models} models, {$count} instances',
      { count, models },
      {
        comment:
          'models: how many models are selected (2 or more); count: their instances in total',
      },
    ),
  );
};

export type DraftTaskEntryMode = 'timeline' | 'task-entry' | 'reply-active';

export interface DraftTaskEntryFormState {
  prompt: string;
  workspacePath: string;
  branch: string;
  agentType: string;
  agentVersion: string;
  model: string;
  agentCount: number;
  title?: string;
}

export interface DraftTaskEntryLaunchDefaults {
  workingCopyMode?: string;
  acpStdioLaunchCommand?: NonNullable<CreateTaskRequest['agents'][number]['acpStdioLaunchCommand']>;
  llmProvider?: CreateTaskRequest['llmProvider'];
  taskExecutor?: CreateTaskRequest['taskExecutor'];
  labels?: Record<string, string>;
}

const DEFAULT_TASK_ENTRY_OUTPUT: CreateTaskRequest['output'] = {
  format: 'stream-json',
  flavor: 'ah',
  nonInteractive: true,
};

const DEFAULT_TASK_ENTRY_RUNTIME: CreateTaskRequest['runtime'] = {
  type: 'local',
};

function taskTitleFromPrompt(prompt: string): string {
  const firstLine = prompt.trim().split(/\r?\n/, 1)[0]?.trim();
  if (firstLine && firstLine.length > 0) {
    return firstLine.length > 80 ? `${firstLine.slice(0, 80)}...` : firstLine;
  }
  return 'New task';
}

function normalizedAgentCount(value: number): number {
  return Number.isFinite(value) ? Math.max(1, Math.trunc(value)) : 1;
}

export function draftTaskEntryValidationErrors(state: DraftTaskEntryFormState): string[] {
  const errors: string[] = [];
  if (state.prompt.trim().length === 0) {
    errors.push(promptRequiredLabel());
  }
  if (state.workspacePath.trim().length === 0) {
    errors.push(format(t`Workspace is required`));
  }
  if (state.agentType.trim().length === 0) {
    errors.push(format(t`Agent is required`));
  }
  if (state.model.trim().length === 0) {
    errors.push(format(t`Model is required`));
  }
  if (!Number.isFinite(state.agentCount) || state.agentCount < 1) {
    errors.push(format(t`Agent count must be at least 1`));
  }
  return errors;
}

export function draftTaskEntryCanSubmit(
  state: DraftTaskEntryFormState,
  isSubmitting = false,
): boolean {
  return !isSubmitting && draftTaskEntryValidationErrors(state).length === 0;
}

export function buildDraftTaskEntryCreateTaskRequest(
  state: DraftTaskEntryFormState,
  defaults: DraftTaskEntryLaunchDefaults = {},
): CreateTaskRequest {
  const validationErrors = draftTaskEntryValidationErrors(state);
  if (validationErrors.length > 0) {
    throw new Error(validationErrors.join('; '));
  }

  const prompt = state.prompt.trim();
  const title = state.title?.trim() || taskTitleFromPrompt(prompt);
  const model = state.model.trim();
  const agentType = state.agentType.trim();
  const agent: CreateTaskRequest['agents'][number] = {
    type: agentType,
    version: state.agentVersion.trim() || 'latest',
    count: normalizedAgentCount(state.agentCount),
    settings: { model },
  };
  if (agentType.toLowerCase() === 'acp' && defaults.acpStdioLaunchCommand !== undefined) {
    agent.acpStdioLaunchCommand = defaults.acpStdioLaunchCommand;
  }

  const branch = state.branch.trim();
  const repo: CreateTaskRequest['repo'] = {
    mode: 'none',
    ...(branch.length > 0 ? { branch } : {}),
  };
  const labels = {
    'agentHarbor.source': 'vscode',
    agentHarborTaskTitle: title,
    'agentHarbor.taskTitle': title,
    ...(defaults.labels ?? {}),
  };
  const request: CreateTaskRequest = {
    prompt,
    repo,
    runtime: DEFAULT_TASK_ENTRY_RUNTIME,
    workspace_path: state.workspacePath.trim(),
    working_copy_mode: defaults.workingCopyMode ?? 'in_place',
    agents: [agent],
    output: DEFAULT_TASK_ENTRY_OUTPUT,
    taskExecutor: defaults.taskExecutor ?? { engine: 'agent-harbor' },
    labels,
  };

  if (defaults.llmProvider !== undefined) {
    request.llmProvider = {
      ...defaults.llmProvider,
      model,
    };
  }

  return request;
}

export interface DraftTaskEntryVMConfig {
  state: DraftTaskEntryFormState;
  defaults?: DraftTaskEntryLaunchDefaults;
  isSubmitting?: boolean;
}

export class DraftTaskEntryVM {
  private config: DraftTaskEntryVMConfig;

  constructor(config: DraftTaskEntryVMConfig) {
    this.config = config;
  }

  update(updates: Partial<DraftTaskEntryVMConfig>): void {
    this.config = { ...this.config, ...updates };
  }

  get validationErrors(): string[] {
    return draftTaskEntryValidationErrors(this.config.state);
  }

  get canSubmit(): boolean {
    return draftTaskEntryCanSubmit(this.config.state, this.config.isSubmitting ?? false);
  }

  get submitButtonText(): string {
    return this.config.isSubmitting ? format(t`Creating...`) : format(t`Create Task`);
  }

  get payload(): CreateTaskRequest {
    return buildDraftTaskEntryCreateTaskRequest(this.config.state, this.config.defaults);
  }
}

// =============================================================================
// ViewModel Props Interface (output to View)
// =============================================================================

/**
 * Props interface for the DraftTaskCardView component.
 *
 * This is the contract between the ViewModel and the View. Every value the View
 * needs to render is explicitly listed here -- no raw DraftTask object, no context
 * reads, no side effects. The View is a pure function of these props.
 */
export interface DraftCardViewProps {
  /** Draft unique identifier */
  draftId: string;

  // -- Prompt display --

  /** Current prompt text (live, may differ from saved) */
  prompt: string;

  /** Truncated prompt text for display (if not in edit mode) */
  truncatedPrompt: string;

  /** Whether the prompt is empty (whitespace-only counts as empty) */
  isPromptEmpty: boolean;

  /** Placeholder text for the prompt textarea */
  promptPlaceholder: string;

  // -- Save status --

  /** Current save status (enum). View layer maps this to colors/text/icons. */
  saveStatus: SaveStatusType;

  // -- Agent selection --

  /** Currently selected agent configurations */
  agentSelections: AgentSelection[];

  /** Whether at least one agent is selected */
  hasAgentsSelected: boolean;

  /** Total number of agent instances across all selections */
  totalAgentInstances: number;

  /** Human-readable summary of agent selections */
  agentSummary: string;

  // -- Repository / Branch --

  /** Available repositories to choose from */
  availableRepositories: DraftRepository[];

  /** Available branch names to choose from */
  availableBranches: string[];

  /** Available model names to choose from */
  availableModels: string[];

  /** Currently selected repository, or null */
  selectedRepository: DraftRepository | null;

  /** Currently selected branch name */
  selectedBranch: string;

  // -- Validation / Submit --

  /** Whether the form can be submitted (prompt + repo + branch + agents) */
  canSubmit: boolean;

  /** Whether a submission is in progress */
  isSubmitting: boolean;

  /** Submit button display text */
  submitButtonText: string;

  // -- Selection / Focus --

  /** Whether this card is currently selected (keyboard navigation) */
  isSelected: boolean;

  // -- Callbacks --

  /** Called when the prompt textarea value changes */
  onPromptInput: (value: string) => void;

  /** Called when a key is pressed in the prompt textarea */
  onPromptKeyDown: (event: KeyboardEvent) => void;

  /** Called when the prompt textarea receives focus */
  onPromptFocus: () => void;

  /** Called to register the prompt textarea element for programmatic focus */
  registerPromptTextarea: (element: HTMLTextAreaElement) => void;

  /** Called when the repository selection changes */
  onRepositoryChange: (repository: DraftRepository | null) => void;

  /** Called when the branch selection changes */
  onBranchChange: (branch: string | null) => void;

  /** Called when the agent selections change */
  onAgentSelectionsChange: (selections: AgentSelection[]) => void;

  /** Called when the submit (Go) button is clicked */
  onSubmit: () => void;

  /** Called when the remove (X) button is clicked */
  onRemove: () => void;

  // -- Validation --

  /** Validation error messages to display (empty array = no errors) */
  validationErrors: string[];

  // -- Launch options (EX13/EX17 per-task Extensions) --

  /**
   * Session-affecting Extensions offered as per-task toggles in the launch dialog
   * (EX13/EX17). Passed straight to the {@link LaunchOptionsModal}; empty when no
   * offered Extension is available, which degrades to the modal simply not rendering
   * the Extensions section.
   */
  launchExtensions: LaunchExtensionOption[];

  /**
   * The fleet targets the launch dialog offers (Self-Hosted-Fleet M14);
   * absent when this machine is the only target.
   */
  launchFleet?: LaunchFleetSource;

  /**
   * The account picker's source for the launch dialog's Account rows, one per
   * agent of the draft (WPAR-AREQ4); absent when no row is offered.
   */
  launchAccounts?: LaunchAccountSource;

  /**
   * The launch dialog's Scheduling section (POP-29, Phase S.8): its ViewModel
   * and what Schedule does; absent: no Scheduling section.
   */
  launchScheduling?: LaunchSchedulingSource;

  /**
   * Called when the launch dialog is applied. The supplied {@link LaunchOptions}
   * carry the structured per-task `extensions` request the consumer threads onto the
   * `CreateTaskRequest` for this task.
   */
  onApplyLaunchOptions: (options: LaunchOptions) => void;

  // -- Spec suggestions --

  /** Spec suggestions panel state and callbacks */
  specSuggestions: SpecSuggestionsProps;
}

// =============================================================================
// ViewModel Configuration (input)
// =============================================================================

/**
 * How far the user has engaged with one draft form. It decides when the
 * form's validation messages show (specs/WebUI-PRD.md "Task Entry Card"):
 * an untouched form shows none.
 */
export interface DraftCardInteraction {
  /** The user edited the prompt, the models or the repository of this draft. */
  edited?: boolean;
  /** The user tried to launch the draft while it could not be submitted. */
  submitAttempted?: boolean;
}

/**
 * Configuration for constructing a DraftCardVM.
 *
 * These are the external inputs from the Connected wrapper: draft data
 * plus live state from contexts and auto-save hooks.
 */
export interface DraftCardVMConfig {
  /** The draft task data */
  draft: DraftTask;

  /** Whether this card is currently selected (from keyboard navigation state) */
  isSelected: boolean;

  /** Current prompt text (from auto-save hook, may differ from draft.prompt) */
  prompt: string;

  /** Current save status (from auto-save hook) */
  saveStatus: SaveStatusType;

  /** Available repositories to choose from */
  availableRepositories: DraftRepository[];

  /** Available branch names to choose from */
  availableBranches: string[];

  /** Available model names to choose from */
  availableModels: string[];

  /** Currently selected repository (derived from draft data) */
  selectedRepository: DraftRepository | null;

  /** Currently selected branch */
  selectedBranch: string;

  /** Currently selected agent configurations */
  agentSelections: AgentSelection[];

  /** Whether the form can be submitted */
  canSubmit: boolean;

  /** Whether a submission is currently in progress */
  isSubmitting: boolean;

  /**
   * How far the user has engaged with this form. Absent means untouched, which
   * shows no validation messages.
   */
  interaction?: DraftCardInteraction;

  // -- Callbacks --

  /** Called when the prompt textarea value changes */
  onPromptInput: (value: string) => void;

  /** Called when a key is pressed in the prompt textarea */
  onPromptKeyDown: (event: KeyboardEvent) => void;

  /** Called when the prompt textarea receives focus */
  onPromptFocus: () => void;

  /** Called to register the prompt textarea element */
  registerPromptTextarea: (element: HTMLTextAreaElement) => void;

  /** Called when the repository selection changes */
  onRepositoryChange: (repository: DraftRepository | null) => void;

  /** Called when the branch selection changes */
  onBranchChange: (branch: string | null) => void;

  /** Called when the agent selections change */
  onAgentSelectionsChange: (selections: AgentSelection[]) => void;

  /** Called when the submit (Go) button is clicked */
  onSubmit: () => void;

  /** Called when the remove (X) button is clicked */
  onRemove: () => void;

  // -- Launch options (EX13/EX17 per-task Extensions) --

  /**
   * Session-affecting Extensions offered as per-task toggles in the launch dialog.
   * Optional — defaults to an empty list (the modal simply omits the Extensions
   * section) so a caller that does not surface Extensions keeps working unchanged.
   */
  launchExtensions?: LaunchExtensionOption[];

  /** The fleet targets the launch dialog offers (Self-Hosted-Fleet M14). */
  launchFleet?: LaunchFleetSource;

  /** The account picker's source for the launch dialog's Account rows (WPAR-AREQ4). */
  launchAccounts?: LaunchAccountSource;

  /** The launch dialog's Scheduling section and its Schedule action (POP-29). */
  launchScheduling?: LaunchSchedulingSource;

  /**
   * Called when the launch dialog is applied (carries the per-task Extensions).
   * Optional — defaults to a no-op for callers that do not wire the launch path.
   */
  onApplyLaunchOptions?: (options: LaunchOptions) => void;

  // -- Spec suggestions --

  /** Spec suggestions panel state and callbacks */
  specSuggestions: SpecSuggestionsProps;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the DraftTaskCard component.
 *
 * Encapsulates all display logic for a draft card: prompt truncation,
 * save status mapping, agent selection display, validation state, and
 * selection styling. Produces a `DraftCardViewProps` that the View can
 * render without any business logic.
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class DraftCardVM {
  private config: DraftCardVMConfig;

  /**
   * Creates a new DraftCardVM.
   *
   * @param config - External state needed to compute view props
   */
  constructor(config: DraftCardVMConfig) {
    this.config = config;
  }

  /**
   * Updates the VM configuration (e.g. when reactive state changes).
   *
   * @param updates - Partial configuration updates
   */
  update(updates: Partial<DraftCardVMConfig>): void {
    this.config = { ...this.config, ...updates };
  }

  // -- Derived getters --

  /** Draft unique identifier. */
  get draftId(): string {
    return this.config.draft.id;
  }

  /** Current prompt text (live, from auto-save hook). */
  get prompt(): string {
    return this.config.prompt;
  }

  /** Prompt text truncated for display. */
  get truncatedPrompt(): string {
    return truncateDraftPrompt(this.config.prompt);
  }

  /** Whether the prompt is empty or whitespace-only. */
  get isPromptEmpty(): boolean {
    return this.config.prompt.trim().length === 0;
  }

  /** Placeholder text for the prompt textarea. */
  get promptPlaceholder(): string {
    return format(t`Describe what you want the agent to do...`);
  }

  // -- Save status --

  /** Current save status (enum). View layer maps this to colors/text/icons. */
  get saveStatus(): SaveStatusType {
    return this.config.saveStatus;
  }

  // -- Agent selection --

  /** Currently selected agent configurations. */
  get agentSelections(): AgentSelection[] {
    return this.config.agentSelections;
  }

  /** Whether at least one agent is selected. */
  get hasAgentsSelected(): boolean {
    return countTotalAgentInstances(this.config.agentSelections) > 0;
  }

  /** Total number of agent instances across all selections. */
  get totalAgentInstances(): number {
    return countTotalAgentInstances(this.config.agentSelections);
  }

  /** Human-readable summary of agent selections. */
  get agentSummary(): string {
    return formatAgentSummary(this.config.agentSelections);
  }

  // -- Repository / Branch / Models (available options) --

  /** Available repositories to choose from. */
  get availableRepositories(): DraftRepository[] {
    return this.config.availableRepositories;
  }

  /** Available branch names to choose from. */
  get availableBranches(): string[] {
    return this.config.availableBranches;
  }

  /** Available model names to choose from. */
  get availableModels(): string[] {
    return this.config.availableModels;
  }

  // -- Repository / Branch (selected) --

  /** Currently selected repository, or null. */
  get selectedRepository(): DraftRepository | null {
    return this.config.selectedRepository;
  }

  /** Currently selected branch name. */
  get selectedBranch(): string {
    return this.config.selectedBranch;
  }

  // -- Validation / Submit --

  /** Whether the form can be submitted. */
  get canSubmit(): boolean {
    return this.config.canSubmit;
  }

  /** Whether a submission is in progress. */
  get isSubmitting(): boolean {
    return this.config.isSubmitting;
  }

  /** Submit button display text. */
  get submitButtonText(): string {
    return this.config.isSubmitting ? '...' : format(t({ ctx: 'verb: launch the draft' })`Go`);
  }

  // -- Validation --

  /**
   * Whether validation messages show: only once the user has edited the form
   * or tried to launch it. A freshly opened form is not in error.
   */
  get showsValidation(): boolean {
    const interaction = this.config.interaction;
    return Boolean(interaction?.edited || interaction?.submitAttempted);
  }

  /** Validation error messages to display (empty until {@link showsValidation}). */
  get validationErrors(): string[] {
    if (!this.showsValidation) {
      return [];
    }
    const errors: string[] = [];
    if (this.isPromptEmpty) {
      errors.push(promptRequiredLabel());
    }
    if (!this.hasAgentsSelected) {
      errors.push(format(t`Select at least one model`));
    }
    if (!this.selectedRepository) {
      errors.push(format(t`Select a repository`));
    }
    return errors;
  }

  // -- Selection / Focus --

  /** Whether this card is currently selected. */
  get isSelected(): boolean {
    return this.config.isSelected;
  }

  // -- Callbacks (pass-through) --

  /** Prompt input handler. */
  get onPromptInput(): (value: string) => void {
    return this.config.onPromptInput;
  }

  /** Prompt keydown handler. */
  get onPromptKeyDown(): (event: KeyboardEvent) => void {
    return this.config.onPromptKeyDown;
  }

  /** Prompt focus handler. */
  get onPromptFocus(): () => void {
    return this.config.onPromptFocus;
  }

  /** Textarea registration handler. */
  get registerPromptTextarea(): (element: HTMLTextAreaElement) => void {
    return this.config.registerPromptTextarea;
  }

  /** Repository change handler. */
  get onRepositoryChange(): (repository: DraftRepository | null) => void {
    return this.config.onRepositoryChange;
  }

  /** Branch change handler. */
  get onBranchChange(): (branch: string | null) => void {
    return this.config.onBranchChange;
  }

  /** Agent selections change handler. */
  get onAgentSelectionsChange(): (selections: AgentSelection[]) => void {
    return this.config.onAgentSelectionsChange;
  }

  /** Submit handler. */
  get onSubmit(): () => void {
    return this.config.onSubmit;
  }

  /** Remove handler. */
  get onRemove(): () => void {
    return this.config.onRemove;
  }

  // -- Launch options (EX13/EX17 per-task Extensions) --

  /** Session-affecting Extensions offered as per-task toggles in the launch dialog. */
  get launchExtensions(): LaunchExtensionOption[] {
    return this.config.launchExtensions ?? [];
  }

  /** The fleet targets the launch dialog offers, if any. */
  get launchFleet(): LaunchFleetSource | undefined {
    return this.config.launchFleet;
  }

  /** The account picker's source for the launch dialog's Account rows, if any. */
  get launchAccounts(): LaunchAccountSource | undefined {
    return this.config.launchAccounts;
  }

  /** The launch dialog's Scheduling section, if any. */
  get launchScheduling(): LaunchSchedulingSource | undefined {
    return this.config.launchScheduling;
  }

  /** Launch-dialog apply handler (carries the per-task Extensions). Defaults no-op. */
  get onApplyLaunchOptions(): (options: LaunchOptions) => void {
    return this.config.onApplyLaunchOptions ?? (() => {});
  }

  // -- Spec suggestions (pass-through) --

  /** Spec suggestions panel state and callbacks. */
  get specSuggestions(): SpecSuggestionsProps {
    return this.config.specSuggestions;
  }

  // -- Convenience: produce the full props object --

  /**
   * Produces the complete DraftCardViewProps for the View component.
   *
   * This is a convenience method that assembles all getters into a single
   * plain object. Useful for passing to the View in the Connected wrapper.
   */
  get viewProps(): DraftCardViewProps {
    return {
      draftId: this.draftId,
      prompt: this.prompt,
      truncatedPrompt: this.truncatedPrompt,
      isPromptEmpty: this.isPromptEmpty,
      promptPlaceholder: this.promptPlaceholder,
      saveStatus: this.saveStatus,
      agentSelections: this.agentSelections,
      hasAgentsSelected: this.hasAgentsSelected,
      totalAgentInstances: this.totalAgentInstances,
      agentSummary: this.agentSummary,
      availableRepositories: this.availableRepositories,
      availableBranches: this.availableBranches,
      availableModels: this.availableModels,
      selectedRepository: this.selectedRepository,
      selectedBranch: this.selectedBranch,
      canSubmit: this.canSubmit,
      isSubmitting: this.isSubmitting,
      submitButtonText: this.submitButtonText,
      isSelected: this.isSelected,
      onPromptInput: this.onPromptInput,
      onPromptKeyDown: this.onPromptKeyDown,
      onPromptFocus: this.onPromptFocus,
      registerPromptTextarea: this.registerPromptTextarea,
      onRepositoryChange: this.onRepositoryChange,
      onBranchChange: this.onBranchChange,
      onAgentSelectionsChange: this.onAgentSelectionsChange,
      onSubmit: this.onSubmit,
      onRemove: this.onRemove,
      validationErrors: this.validationErrors,
      launchExtensions: this.launchExtensions,
      ...(this.launchFleet !== undefined ? { launchFleet: this.launchFleet } : {}),
      ...(this.launchAccounts !== undefined ? { launchAccounts: this.launchAccounts } : {}),
      ...(this.launchScheduling !== undefined ? { launchScheduling: this.launchScheduling } : {}),
      onApplyLaunchOptions: this.onApplyLaunchOptions,
      specSuggestions: this.specSuggestions,
    };
  }
}

// =============================================================================
// Factory Functions
// =============================================================================

/**
 * Options for creating a DraftCardVM from store state.
 * Provides the callbacks that connect the ViewModel to application actions.
 */
export interface DraftCardVMFactoryOptions {
  /** Whether this card is currently selected (keyboard navigation) */
  isSelected: boolean;

  /** Available repositories to choose from */
  availableRepositories: DraftRepository[];

  /** Available branch names to choose from */
  availableBranches: string[];

  /** Available model names to choose from */
  availableModels: string[];

  /** Agent selections for this draft */
  agentSelections: AgentSelection[];

  /** Whether the form can be submitted */
  canSubmit: boolean;

  /** Whether submission is in progress */
  isSubmitting: boolean;

  /** How far the user has engaged with this form; absent means untouched. */
  interaction?: DraftCardInteraction;

  // Callbacks
  onPromptInput: (value: string) => void;
  onPromptKeyDown: (event: KeyboardEvent) => void;
  onPromptFocus: () => void;
  registerPromptTextarea: (element: HTMLTextAreaElement) => void;
  onRepositoryChange: (repository: DraftRepository | null) => void;
  onBranchChange: (branch: string | null) => void;
  onAgentSelectionsChange: (selections: AgentSelection[]) => void;
  onSubmit: () => void;
  onRemove: () => void;

  /** Session-affecting Extensions offered as per-task toggles in the launch dialog. */
  launchExtensions?: LaunchExtensionOption[];

  /** Called when the launch dialog is applied (carries the per-task Extensions). */
  onApplyLaunchOptions?: (options: LaunchOptions) => void;

  /** Spec suggestions panel state and callbacks */
  specSuggestions: SpecSuggestionsProps;
}

/**
 * Creates a DraftCardVM from a draft and its save state.
 *
 * This factory function is the standard way to create a ViewModel from store state.
 * It extracts the repository and status information and constructs a properly
 * configured ViewModel.
 *
 * **Usage in Components**:
 * ```typescript
 * // In a SolidJS component or connected wrapper
 * const vm = createMemo(() => createDraftCardVMFromState(
 *   store.getDraft(draftId)!,
 *   store.getDraftSaveState(draftId)!,
 *   { isSelected: isSelected(), agentSelections: selections(), ... }
 * ));
 * ```
 *
 * **Usage in Tests**:
 * ```typescript
 * const vm = createDraftCardVMFromState(
 *   store.getDraft('draft-1')!,
 *   store.getDraftSaveState('draft-1')!,
 *   testOptions
 * );
 * expect(vm.saveStatus).toBe('saved'); // Enum, View maps to colors/text
 * ```
 *
 * @param draft - The draft task data from the store
 * @param saveState - The save state (status, lastError, etc.) from the store
 * @param options - Callbacks and additional state for the ViewModel
 * @returns A configured DraftCardVM instance
 */
export function createDraftCardVMFromState(
  draft: DraftTask,
  saveState: DraftSaveState,
  options: DraftCardVMFactoryOptions,
): DraftCardVM {
  const selectedRepository: DraftRepository | null =
    draft.repo && draft.repo.url
      ? {
          id: draft.repo.url,
          name: draft.repo.url.split('/').pop()?.replace('.git', '') ?? 'repo',
          url: draft.repo.url,
        }
      : null;

  const config: DraftCardVMConfig = {
    draft,
    isSelected: options.isSelected,
    prompt: draft.prompt,
    saveStatus: saveState.status,
    availableRepositories: options.availableRepositories,
    availableBranches: options.availableBranches,
    availableModels: options.availableModels,
    selectedRepository,
    selectedBranch: draft.repo?.branch ?? '',
    agentSelections: options.agentSelections,
    canSubmit: options.canSubmit,
    isSubmitting: options.isSubmitting,
    ...(options.interaction !== undefined ? { interaction: options.interaction } : {}),
    onPromptInput: options.onPromptInput,
    onPromptKeyDown: options.onPromptKeyDown,
    onPromptFocus: options.onPromptFocus,
    registerPromptTextarea: options.registerPromptTextarea,
    onRepositoryChange: options.onRepositoryChange,
    onBranchChange: options.onBranchChange,
    onAgentSelectionsChange: options.onAgentSelectionsChange,
    onSubmit: options.onSubmit,
    onRemove: options.onRemove,
    ...(options.launchExtensions !== undefined
      ? { launchExtensions: options.launchExtensions }
      : {}),
    ...(options.onApplyLaunchOptions !== undefined
      ? { onApplyLaunchOptions: options.onApplyLaunchOptions }
      : {}),
    specSuggestions: options.specSuggestions,
  };

  return new DraftCardVM(config);
}
