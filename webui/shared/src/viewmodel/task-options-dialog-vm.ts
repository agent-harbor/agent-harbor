/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-1: Task Options Dialog ViewModel
 *
 * Coordinates the task launch dialog, managing form state, validation, and
 * submission across multiple selector components. This ViewModel orchestrates
 * the RepositorySelectorVM, BranchSelectorVM, and ModelSelectorVM to provide
 * a unified interface for task launch configuration.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic (validation, save state, launch coordination) is synchronous state
 * management. External services (auto-save persistence, validation requests)
 * are expected to be driven externally with results passed back into the ViewModel.
 *
 * **Usage**:
 * ```typescript
 * const dialog = new TaskOptionsDialogVM({
 *   onSave: (data) => saveToBackend(data),
 *   onValidate: (data) => validateForm(data),
 *   onLaunch: (data) => launchTask(data),
 * });
 *
 * dialog.open();                           // Show dialog
 * dialog.setDescription('Fix bug #123');   // Update description
 * dialog.setSelectedRepository(repo);      // Set repository
 * dialog.setSelectedBranch('main');        // Set branch
 * dialog.setSelectedModels(selections);    // Set model selections
 * dialog.launch();                         // Launch task
 * ```
 */

import { format, t, tn } from '../l10n';
import type { SelectorRepository } from './repository-selector-vm.js';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Auto-save state for the dialog form.
 *
 * Semantic enum for save state - View layer maps to visual indicators.
 *
 * - unsaved: Form has changes that haven't been saved
 * - saving: Save operation is in progress
 * - saved: All changes have been saved
 * - error: Save operation failed
 */
export type SaveState = 'unsaved' | 'saving' | 'saved' | 'error';

/**
 * Validation state for the complete form.
 *
 * Semantic enum for overall form validation status.
 *
 * - idle: No validation performed yet
 * - validating: Validation is in progress
 * - valid: All form fields pass validation
 * - invalid: One or more fields fail validation
 */
export type FormValidationState = 'idle' | 'validating' | 'valid' | 'invalid';

/**
 * Data structure for saving/loading dialog state.
 */
export interface TaskOptionsData {
  /** Task description text */
  description: string;
  /** Selected repository */
  repository: SelectorRepository | null;
  /** Selected branch */
  branch: string | null;
  /** Selected models with instance counts */
  models: Map<string, number>;
}

/**
 * Configuration for the task options dialog ViewModel.
 */
export interface TaskOptionsDialogConfig {
  /** Callback to save form data (auto-save) */
  onSave?: (data: TaskOptionsData) => void;
  /** Callback to request form validation */
  onValidate?: (data: TaskOptionsData) => void;
  /** Callback to launch the task */
  onLaunch?: (data: TaskOptionsData) => void;
  /** Callback when dialog opens */
  onOpen?: () => void;
  /** Callback when dialog closes */
  onClose?: () => void;
  /** Minimum description length for validation (default: 1) */
  minDescriptionLength?: number;
  /** Maximum description length for validation (default: 10000) */
  maxDescriptionLength?: number;
  /** Auto-save debounce delay in milliseconds (default: 500) */
  autoSaveDelayMs?: number;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Validates a task description.
 *
 * @param description - Description text to validate
 * @param minLength - Minimum required length
 * @param maxLength - Maximum allowed length
 * @returns Error message if invalid, null if valid
 */
export function validateDescription(
  description: string,
  minLength: number,
  maxLength: number,
): string | null {
  const trimmed = description.trim();

  if (trimmed.length < minLength) {
    if (minLength === 1) {
      return format(t`Description is required`);
    }
    // `count` selects the plural form; `min` is the same number as text, so
    // it renders without digit grouping, as the English always has.
    const count = minLength;
    const min = String(minLength);
    return format(
      tn(
        'Description must be at least {$min} character',
        'Description must be at least {$min} characters',
        { count, min },
        { comment: 'min: the minimum description length (count is the same number)' },
      ),
    );
  }

  if (trimmed.length > maxLength) {
    // As above: `max` renders the limit without digit grouping (10000).
    const count = maxLength;
    const max = String(maxLength);
    return format(
      tn(
        'Description must be at most {$max} character',
        'Description must be at most {$max} characters',
        { count, max },
        { comment: 'max: the maximum description length (count is the same number)' },
      ),
    );
  }

  return null;
}

/**
 * Calculates the total number of agent instances from model selections.
 *
 * @param models - Map of model ID to instance count
 * @returns Total number of instances
 */
export function calculateTotalAgents(models: Map<string, number>): number {
  let total = 0;
  for (const count of models.values()) {
    total += count;
  }
  return total;
}

/**
 * Generates the appropriate launch button text based on agent count.
 *
 * @param agentCount - Total number of agent instances
 * @returns "Launch Agent" for 1 agent, "Launch Agents" for multiple or zero
 */
export function getLaunchButtonText(agentCount: number): string {
  const count = agentCount;
  return format(tn('Launch Agent', 'Launch Agents', { count }, { ctx: 'button' }));
}

/**
 * Checks if all required fields are populated for launch.
 *
 * @param description - Task description
 * @param repository - Selected repository
 * @param branch - Selected branch
 * @param models - Selected models map
 * @param descriptionError - Current description validation error
 * @returns True if all required fields are valid and populated
 */
export function canLaunchTask(
  description: string,
  repository: SelectorRepository | null,
  branch: string | null,
  models: Map<string, number>,
  descriptionError: string | null,
): boolean {
  // Description must be valid
  if (descriptionError !== null) {
    return false;
  }

  // Description must not be empty after trimming
  if (description.trim().length === 0) {
    return false;
  }

  // Repository must be selected
  if (repository === null) {
    return false;
  }

  // Branch must be selected
  if (branch === null) {
    return false;
  }

  // At least one model must be selected
  if (models.size === 0) {
    return false;
  }

  // At least one instance must be configured
  const totalAgents = calculateTotalAgents(models);
  if (totalAgents === 0) {
    return false;
  }

  return true;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Task Options Dialog.
 *
 * Manages state for the task launch configuration dialog:
 * - Dialog open/close state
 * - Task description with validation
 * - Repository selection (coordinated with RepositorySelectorVM)
 * - Branch selection (coordinated with BranchSelectorVM)
 * - Model selection (coordinated with ModelSelectorVM)
 * - Auto-save state machine
 * - Form validation coordination
 * - Launch action with validation
 *
 * This ViewModel exposes semantic state (enums, booleans) rather than
 * presentation values. The View layer handles mapping to colors, CSS classes,
 * and icons.
 */
export class TaskOptionsDialogVM {
  private config: TaskOptionsDialogConfig;
  private _isOpen: boolean = false;
  private _description: string = '';
  private _descriptionError: string | null = null;
  private _saveState: SaveState = 'saved';
  private _saveError: string | null = null;
  private _selectedRepository: SelectorRepository | null = null;
  private _selectedBranch: string | null = null;
  private _selectedModels: Map<string, number> = new Map();
  private _validationState: FormValidationState = 'idle';
  private _isLaunching: boolean = false;
  private _launchError: string | null = null;
  private readonly _minDescriptionLength: number;
  private readonly _maxDescriptionLength: number;

  /**
   * Creates a new TaskOptionsDialogVM instance.
   *
   * @param config - Configuration with callbacks and limits
   */
  constructor(config: TaskOptionsDialogConfig = {}) {
    this.config = config;
    this._minDescriptionLength = config.minDescriptionLength ?? 1;
    this._maxDescriptionLength = config.maxDescriptionLength ?? 10000;
  }

  // ---------------------------------------------------------------------------
  // Dialog State Management
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the dialog is currently open.
   */
  get isOpen(): boolean {
    return this._isOpen;
  }

  /**
   * Opens the dialog.
   *
   * Triggers onOpen callback if configured.
   */
  open(): void {
    if (this._isOpen) {
      return;
    }

    this._isOpen = true;
    this._launchError = null;

    if (this.config.onOpen) {
      this.config.onOpen();
    }
  }

  /**
   * Closes the dialog.
   *
   * Triggers onClose callback if configured.
   * Does not reset form state - use reset() if needed.
   */
  close(): void {
    if (!this._isOpen) {
      return;
    }

    this._isOpen = false;
    this._launchError = null;

    if (this.config.onClose) {
      this.config.onClose();
    }
  }

  /**
   * Toggles the dialog open/close state.
   */
  toggle(): void {
    if (this._isOpen) {
      this.close();
    } else {
      this.open();
    }
  }

  // ---------------------------------------------------------------------------
  // Description Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current task description.
   */
  get description(): string {
    return this._description;
  }

  /**
   * Gets the description validation error, if any.
   */
  get descriptionError(): string | null {
    return this._descriptionError;
  }

  /**
   * Sets the task description.
   *
   * Validates the description and updates save state to unsaved.
   *
   * @param description - New description text
   */
  setDescription(description: string): void {
    this._description = description;
    this._descriptionError = validateDescription(
      description,
      this._minDescriptionLength,
      this._maxDescriptionLength,
    );

    // Mark as unsaved when description changes
    this.markUnsaved();
  }

  /**
   * Gets the current description length.
   */
  get descriptionLength(): number {
    return this._description.length;
  }

  /**
   * Gets the trimmed description length.
   */
  get trimmedDescriptionLength(): number {
    return this._description.trim().length;
  }

  /**
   * Gets the minimum description length.
   */
  get minDescriptionLength(): number {
    return this._minDescriptionLength;
  }

  /**
   * Gets the maximum description length.
   */
  get maxDescriptionLength(): number {
    return this._maxDescriptionLength;
  }

  /**
   * Whether the description is at the maximum length.
   */
  get isDescriptionAtMaxLength(): boolean {
    return this._description.length >= this._maxDescriptionLength;
  }

  // ---------------------------------------------------------------------------
  // Repository Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the currently selected repository.
   */
  get selectedRepository(): SelectorRepository | null {
    return this._selectedRepository;
  }

  /**
   * Sets the selected repository.
   *
   * When repository changes, clears the branch selection since branches
   * are repository-specific.
   *
   * @param repository - Repository to select, or null to clear
   */
  setSelectedRepository(repository: SelectorRepository | null): void {
    const changed = this._selectedRepository?.id !== repository?.id;
    this._selectedRepository = repository;

    // Clear branch when repository changes
    if (changed) {
      this._selectedBranch = null;
      this.markUnsaved();
    }
  }

  /**
   * Whether a repository is selected.
   */
  get hasRepository(): boolean {
    return this._selectedRepository !== null;
  }

  // ---------------------------------------------------------------------------
  // Branch Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the currently selected branch.
   */
  get selectedBranch(): string | null {
    return this._selectedBranch;
  }

  /**
   * Sets the selected branch.
   *
   * @param branch - Branch name to select, or null to clear
   */
  setSelectedBranch(branch: string | null): void {
    if (this._selectedBranch !== branch) {
      this._selectedBranch = branch;
      this.markUnsaved();
    }
  }

  /**
   * Whether a branch is selected.
   */
  get hasBranch(): boolean {
    return this._selectedBranch !== null;
  }

  // ---------------------------------------------------------------------------
  // Model Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the currently selected models with their instance counts.
   *
   * Returns a copy to prevent external mutation.
   */
  get selectedModels(): Map<string, number> {
    return new Map(this._selectedModels);
  }

  /**
   * Sets the selected models.
   *
   * @param models - Map of model ID to instance count
   */
  setSelectedModels(models: Map<string, number>): void {
    // Check if the selections actually changed
    const changed = !mapsAreEqual(this._selectedModels, models);

    if (changed) {
      this._selectedModels = new Map(models);
      this.markUnsaved();
    }
  }

  /**
   * Gets the total number of agent instances across all selected models.
   */
  get totalAgents(): number {
    return calculateTotalAgents(this._selectedModels);
  }

  /**
   * Gets the number of distinct models selected.
   */
  get selectedModelCount(): number {
    return this._selectedModels.size;
  }

  /**
   * Whether any models are selected.
   */
  get hasModels(): boolean {
    return this._selectedModels.size > 0 && this.totalAgents > 0;
  }

  // ---------------------------------------------------------------------------
  // Save State Management (Auto-Save)
  // ---------------------------------------------------------------------------

  /**
   * Gets the current save state.
   */
  get saveState(): SaveState {
    return this._saveState;
  }

  /**
   * Gets the save error message, if any.
   *
   * Only meaningful when saveState is 'error'.
   */
  get saveError(): string | null {
    return this._saveError;
  }

  /**
   * Marks the form as having unsaved changes.
   *
   * Internal method called when any field changes.
   */
  private markUnsaved(): void {
    // Don't reset to unsaved if currently saving
    if (this._saveState !== 'saving') {
      this._saveState = 'unsaved';
      this._saveError = null;
    }
  }

  /**
   * Starts a save operation.
   *
   * Transitions from unsaved to saving state.
   * Returns false if no save is needed (already saved or saving).
   *
   * @returns True if save was initiated
   */
  startSave(): boolean {
    if (this._saveState === 'saved' || this._saveState === 'saving') {
      return false;
    }

    this._saveState = 'saving';
    this._saveError = null;

    if (this.config.onSave) {
      this.config.onSave(this.getFormData());
    }

    return true;
  }

  /**
   * Marks the save operation as complete.
   *
   * If form was modified during save (saveState is 'unsaved'), stays unsaved.
   */
  completeSave(): void {
    // Only transition to saved if we're still in saving state
    // (form wasn't modified during save)
    if (this._saveState === 'saving') {
      this._saveState = 'saved';
      this._saveError = null;
    }
  }

  /**
   * Marks the save operation as failed.
   *
   * @param error - Error message describing the failure
   */
  failSave(error?: string): void {
    this._saveState = 'error';
    this._saveError = error ?? format(t`Failed to save changes`);
  }

  /**
   * Whether there are unsaved changes.
   */
  get hasUnsavedChanges(): boolean {
    return this._saveState === 'unsaved';
  }

  /**
   * Whether a save is currently in progress.
   */
  get isSaving(): boolean {
    return this._saveState === 'saving';
  }

  /**
   * Whether the save operation failed.
   */
  get hasSaveError(): boolean {
    return this._saveState === 'error';
  }

  // ---------------------------------------------------------------------------
  // Validation
  // ---------------------------------------------------------------------------

  /**
   * Gets the overall form validation state.
   */
  get validationState(): FormValidationState {
    return this._validationState;
  }

  /**
   * Starts form validation.
   *
   * Triggers onValidate callback if configured.
   */
  validate(): void {
    this._validationState = 'validating';

    if (this.config.onValidate) {
      this.config.onValidate(this.getFormData());
    }
  }

  /**
   * Sets the validation state.
   *
   * Called externally after validation completes.
   *
   * @param state - New validation state
   */
  setValidationState(state: FormValidationState): void {
    this._validationState = state;
  }

  /**
   * Whether validation is currently in progress.
   */
  get isValidating(): boolean {
    return this._validationState === 'validating';
  }

  /**
   * Whether the form is valid.
   */
  get isValid(): boolean {
    return this._validationState === 'valid';
  }

  /**
   * Whether the form is invalid.
   */
  get isInvalid(): boolean {
    return this._validationState === 'invalid';
  }

  // ---------------------------------------------------------------------------
  // Launch
  // ---------------------------------------------------------------------------

  /**
   * Whether the form can be launched.
   *
   * Checks all required fields are populated and valid.
   */
  get canLaunch(): boolean {
    // Can't launch while already launching
    if (this._isLaunching) {
      return false;
    }

    return canLaunchTask(
      this._description,
      this._selectedRepository,
      this._selectedBranch,
      this._selectedModels,
      this._descriptionError,
    );
  }

  /**
   * Gets the appropriate launch button text.
   *
   * Returns "Launch Agent" for 1 agent, "Launch Agents" for multiple.
   */
  get launchButtonText(): string {
    return getLaunchButtonText(this.totalAgents);
  }

  /**
   * Whether a launch operation is in progress.
   */
  get isLaunching(): boolean {
    return this._isLaunching;
  }

  /**
   * Gets the launch error message, if any.
   */
  get launchError(): string | null {
    return this._launchError;
  }

  /**
   * Launches the task with current form data.
   *
   * Validates that all required fields are populated.
   * Triggers onLaunch callback if configured.
   *
   * @returns True if launch was initiated, false if form is invalid
   */
  launch(): boolean {
    if (!this.canLaunch) {
      return false;
    }

    this._isLaunching = true;
    this._launchError = null;

    if (this.config.onLaunch) {
      this.config.onLaunch(this.getFormData());
    }

    return true;
  }

  /**
   * Marks the launch operation as complete.
   *
   * @param success - Whether the launch succeeded
   * @param error - Error message if launch failed
   */
  completeLaunch(success: boolean, error?: string): void {
    this._isLaunching = false;

    if (success) {
      this._launchError = null;
      // Optionally close dialog on successful launch
    } else {
      this._launchError = error ?? format(t`Failed to launch task`);
    }
  }

  /**
   * Whether the launch operation failed.
   */
  get hasLaunchError(): boolean {
    return this._launchError !== null;
  }

  // ---------------------------------------------------------------------------
  // Form Data
  // ---------------------------------------------------------------------------

  /**
   * Gets the current form data as a structured object.
   */
  getFormData(): TaskOptionsData {
    return {
      description: this._description,
      repository: this._selectedRepository,
      branch: this._selectedBranch,
      models: new Map(this._selectedModels),
    };
  }

  /**
   * Loads form data from a structured object.
   *
   * @param data - Form data to load
   */
  loadFormData(data: TaskOptionsData): void {
    this._description = data.description;
    this._descriptionError = validateDescription(
      data.description,
      this._minDescriptionLength,
      this._maxDescriptionLength,
    );
    this._selectedRepository = data.repository;
    this._selectedBranch = data.branch;
    this._selectedModels = new Map(data.models);
    this._saveState = 'saved';
    this._saveError = null;
  }

  /**
   * Resets the form to initial state.
   */
  reset(): void {
    this._description = '';
    this._descriptionError = null;
    this._selectedRepository = null;
    this._selectedBranch = null;
    this._selectedModels = new Map();
    this._saveState = 'saved';
    this._saveError = null;
    this._validationState = 'idle';
    this._isLaunching = false;
    this._launchError = null;
  }

  // ---------------------------------------------------------------------------
  // Computed Display Properties
  // ---------------------------------------------------------------------------

  /**
   * Summary of current form state for display.
   *
   * Returns a human-readable status string.
   */
  get formSummary(): string {
    const parts: string[] = [];

    if (this._selectedRepository) {
      parts.push(this._selectedRepository.name);
    }

    if (this._selectedBranch) {
      parts.push(`@${this._selectedBranch}`);
    }

    const agentCount = this.totalAgents;
    if (agentCount > 0) {
      const count = agentCount;
      parts.push(format(tn('{$count} agent', '{$count} agents', { count })));
    }

    return parts.length > 0 ? parts.join(' / ') : format(t`No configuration`);
  }

  /**
   * Whether the form is empty (no fields populated).
   */
  get isEmpty(): boolean {
    return (
      this._description.trim().length === 0 &&
      this._selectedRepository === null &&
      this._selectedBranch === null &&
      this._selectedModels.size === 0
    );
  }

  /**
   * List of missing required fields.
   *
   * Useful for displaying validation messages.
   */
  get missingFields(): string[] {
    const missing: string[] = [];

    if (this._description.trim().length === 0) {
      missing.push('description');
    }

    if (this._selectedRepository === null) {
      missing.push('repository');
    }

    if (this._selectedBranch === null) {
      missing.push('branch');
    }

    if (this._selectedModels.size === 0 || this.totalAgents === 0) {
      missing.push('models');
    }

    return missing;
  }
}

// =============================================================================
// Private Helper Functions
// =============================================================================

/**
 * Compares two Maps for equality.
 */
function mapsAreEqual<K, V>(a: Map<K, V>, b: Map<K, V>): boolean {
  if (a.size !== b.size) {
    return false;
  }

  for (const [key, value] of a) {
    if (!b.has(key) || b.get(key) !== value) {
      return false;
    }
  }

  return true;
}
