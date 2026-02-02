/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-MVVM-3: Model Selector ViewModel
 *
 * Pure presentation ViewModel for multi-select model selection with per-model
 * instance counters, availability tracking, and model capabilities display.
 * Manages model selection state, instance limits enforcement, and availability
 * status tracking.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic (instance counting, limit enforcement, availability tracking) is
 * synchronous state management. The actual model availability checking is expected
 * to be driven externally (e.g., by a Connected wrapper), with results passed back
 * into the ViewModel.
 *
 * **Usage**:
 * ```typescript
 * const selector = new ModelSelectorVM({
 *   availableModels: models,
 *   maxInstancesPerModel: 5,
 *   maxTotalInstances: 10,
 *   onSelectionChange: (selected) => updateDraft(selected),
 * });
 *
 * selector.selectModel('claude-3-opus');     // Select a model (adds 1 instance)
 * selector.incrementModel('claude-3-opus');  // Add another instance
 * selector.decrementModel('claude-3-opus');  // Remove one instance
 * selector.removeModel('claude-3-opus');     // Remove all instances
 * selector.setModelAvailability('claude-3-opus', 'degraded'); // Update availability
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Model capabilities describing context limits, pricing, and feature support.
 *
 * This information is used by the View layer to display model comparison
 * and help users make informed selections.
 */
export interface ModelCapabilities {
  /** Maximum context window in tokens */
  contextWindow: number;
  /** Input cost per token in USD */
  inputCostPerToken: number;
  /** Output cost per token in USD */
  outputCostPerToken: number;
  /** Whether the model supports image inputs (multimodal) */
  supportsImages: boolean;
  /** Whether the model supports tool/function calling */
  supportsToolUse: boolean;
}

/**
 * Represents a model available for selection.
 *
 * This is the ViewModel's internal representation of a model,
 * containing all metadata needed for display and selection.
 */
export interface Model {
  /** Unique identifier for the model (e.g., 'claude-3-opus-20240229') */
  id: string;
  /** Display name (e.g., 'Claude 3 Opus') */
  name: string;
  /** Model provider (e.g., 'Anthropic', 'OpenAI') */
  provider: string;
  /** Optional description for display */
  description?: string;
  /** Model capabilities and limits */
  capabilities: ModelCapabilities;
}

/**
 * Model availability status.
 *
 * Semantic enum for availability state - View layer maps to colors/icons.
 *
 * - available: Model is fully operational and ready to use
 * - unavailable: Model is not available (down, rate limited, etc.)
 * - degraded: Model is available but with reduced capacity or slower response
 */
export type ModelAvailability = 'available' | 'unavailable' | 'degraded';

/**
 * Represents a selected model with its instance count.
 *
 * Used in the selectedModelsList computed property for iteration.
 */
export interface SelectedModel {
  /** The model definition */
  model: Model;
  /** Number of instances of this model */
  instanceCount: number;
  /** Current availability status */
  availability: ModelAvailability;
}

/**
 * Configuration for the model selector ViewModel.
 */
export interface ModelSelectorConfig {
  /** List of all available models */
  availableModels: Model[];
  /** Maximum instances allowed per model (default: 5) */
  maxInstancesPerModel?: number;
  /** Maximum total instances across all models (default: 10) */
  maxTotalInstances?: number;
  /** Initial model selections (model ID -> instance count) */
  initialSelections?: Map<string, number>;
  /** Callback when selection changes */
  onSelectionChange: (selections: Map<string, number>) => void;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Calculates the total instance count from a selections map.
 *
 * @param selections - Map of model ID to instance count
 * @returns Total number of instances across all models
 */
export function calculateTotalInstances(selections: Map<string, number>): number {
  let total = 0;
  for (const count of selections.values()) {
    total += count;
  }
  return total;
}

/**
 * Checks if adding more instances would exceed the total limit.
 *
 * @param selections - Current selections map
 * @param maxTotal - Maximum total instances allowed
 * @returns True if at or above the limit
 */
export function isAtTotalLimit(selections: Map<string, number>, maxTotal: number): boolean {
  return calculateTotalInstances(selections) >= maxTotal;
}

/**
 * Checks if a specific model is at its per-model instance limit.
 *
 * @param selections - Current selections map
 * @param modelId - Model ID to check
 * @param maxPerModel - Maximum instances per model
 * @returns True if the model is at its limit
 */
export function isModelAtLimit(
  selections: Map<string, number>,
  modelId: string,
  maxPerModel: number,
): boolean {
  const currentCount = selections.get(modelId) ?? 0;
  return currentCount >= maxPerModel;
}

/**
 * Validates that a model exists in the available models list.
 *
 * @param availableModels - List of available models
 * @param modelId - Model ID to validate
 * @returns True if model exists in the list
 */
export function isValidModel(availableModels: Model[], modelId: string): boolean {
  return availableModels.some(m => m.id === modelId);
}

/**
 * Finds a model by ID from the available models list.
 *
 * @param availableModels - List of available models
 * @param modelId - Model ID to find
 * @returns The model if found, undefined otherwise
 */
export function findModelById(availableModels: Model[], modelId: string): Model | undefined {
  return availableModels.find(m => m.id === modelId);
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Model Selector.
 *
 * Manages state for selecting AI models with per-model instance counters:
 * - Multi-select model selection
 * - Per-model instance counting (e.g., 3x Claude Opus, 2x GPT-4)
 * - Instance limits enforcement (per-model and global)
 * - Model availability tracking (available, unavailable, degraded)
 * - Model capabilities access (context window, pricing, features)
 *
 * This ViewModel exposes semantic state (enums, booleans) rather than
 * presentation values. The View layer handles mapping to colors, CSS classes,
 * and icons.
 */
export class ModelSelectorVM {
  private config: ModelSelectorConfig;
  private _selectedModels: Map<string, number>;
  private _modelAvailability: Map<string, ModelAvailability>;
  private readonly _maxInstancesPerModel: number;
  private readonly _maxTotalInstances: number;

  /**
   * Creates a new ModelSelectorVM instance.
   *
   * @param config - Configuration with models and callbacks
   */
  constructor(config: ModelSelectorConfig) {
    this.config = config;
    this._maxInstancesPerModel = config.maxInstancesPerModel ?? 5;
    this._maxTotalInstances = config.maxTotalInstances ?? 10;

    // Initialize selections from config or empty
    this._selectedModels = config.initialSelections
      ? new Map(config.initialSelections)
      : new Map();

    // Initialize all models as available by default
    this._modelAvailability = new Map();
    for (const model of config.availableModels) {
      this._modelAvailability.set(model.id, 'available');
    }
  }

  // ---------------------------------------------------------------------------
  // Available Models
  // ---------------------------------------------------------------------------

  /**
   * Gets the list of all available models.
   */
  get availableModels(): Model[] {
    return this.config.availableModels;
  }

  /**
   * Updates the list of available models.
   *
   * Note: This does not clear existing selections. Use with care when
   * models may be removed from the list.
   *
   * @param models - New list of available models
   */
  setAvailableModels(models: Model[]): void {
    this.config = { ...this.config, availableModels: models };

    // Ensure new models have availability status
    for (const model of models) {
      if (!this._modelAvailability.has(model.id)) {
        this._modelAvailability.set(model.id, 'available');
      }
    }
  }

  /**
   * Gets a model by ID.
   *
   * @param modelId - Model ID to find
   * @returns The model if found, undefined otherwise
   */
  getModel(modelId: string): Model | undefined {
    return findModelById(this.config.availableModels, modelId);
  }

  // ---------------------------------------------------------------------------
  // Model Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the current model selections (model ID -> instance count).
   *
   * Returns a copy to prevent external mutation.
   */
  get selectedModels(): Map<string, number> {
    return new Map(this._selectedModels);
  }

  /**
   * Gets the list of selected models with their details.
   *
   * Provides a convenient iteration format for the View layer.
   */
  get selectedModelsList(): SelectedModel[] {
    const result: SelectedModel[] = [];

    for (const [modelId, instanceCount] of this._selectedModels) {
      const model = this.getModel(modelId);
      if (model && instanceCount > 0) {
        result.push({
          model,
          instanceCount,
          availability: this._modelAvailability.get(modelId) ?? 'available',
        });
      }
    }

    return result;
  }

  /**
   * Selects a model, adding one instance.
   *
   * If the model is already selected, this increments its count by 1.
   * Does nothing if limits would be exceeded.
   *
   * @param modelId - Model ID to select
   * @returns True if selection was successful, false if at limit or invalid model
   */
  selectModel(modelId: string): boolean {
    if (!isValidModel(this.config.availableModels, modelId)) {
      return false;
    }

    return this.incrementModel(modelId);
  }

  /**
   * Deselects a model, removing all instances.
   *
   * @param modelId - Model ID to deselect
   */
  deselectModel(modelId: string): void {
    this.removeModel(modelId);
  }

  /**
   * Increments the instance count for a model.
   *
   * Adds the model with 1 instance if not already selected.
   * Does nothing if per-model or total limit would be exceeded.
   *
   * @param modelId - Model ID to increment
   * @returns True if increment was successful, false if at limit or invalid model
   */
  incrementModel(modelId: string): boolean {
    if (!isValidModel(this.config.availableModels, modelId)) {
      return false;
    }

    // Check total limit
    if (isAtTotalLimit(this._selectedModels, this._maxTotalInstances)) {
      return false;
    }

    // Check per-model limit
    if (isModelAtLimit(this._selectedModels, modelId, this._maxInstancesPerModel)) {
      return false;
    }

    const currentCount = this._selectedModels.get(modelId) ?? 0;
    this._selectedModels.set(modelId, currentCount + 1);

    this.notifySelectionChange();
    return true;
  }

  /**
   * Decrements the instance count for a model.
   *
   * Removes the model entirely if count reaches zero.
   * Does nothing if model is not selected.
   *
   * @param modelId - Model ID to decrement
   * @returns True if decrement was successful, false if not selected
   */
  decrementModel(modelId: string): boolean {
    const currentCount = this._selectedModels.get(modelId);

    if (currentCount === undefined || currentCount <= 0) {
      return false;
    }

    if (currentCount === 1) {
      // Remove entirely when reaching zero
      this._selectedModels.delete(modelId);
    } else {
      this._selectedModels.set(modelId, currentCount - 1);
    }

    this.notifySelectionChange();
    return true;
  }

  /**
   * Removes a model entirely, regardless of instance count.
   *
   * @param modelId - Model ID to remove
   * @returns True if model was removed, false if not selected
   */
  removeModel(modelId: string): boolean {
    if (!this._selectedModels.has(modelId)) {
      return false;
    }

    this._selectedModels.delete(modelId);
    this.notifySelectionChange();
    return true;
  }

  /**
   * Sets the instance count for a model directly.
   *
   * Validates against limits. Setting to 0 removes the model.
   *
   * @param modelId - Model ID to set count for
   * @param count - New instance count (must be >= 0)
   * @returns True if set was successful, false if invalid or exceeds limits
   */
  setInstanceCount(modelId: string, count: number): boolean {
    if (!isValidModel(this.config.availableModels, modelId)) {
      return false;
    }

    // Validate count
    if (count < 0 || !Number.isInteger(count)) {
      return false;
    }

    // Handle removal
    if (count === 0) {
      return this.removeModel(modelId);
    }

    // Check per-model limit
    if (count > this._maxInstancesPerModel) {
      return false;
    }

    // Check total limit (accounting for current selection)
    const currentCount = this._selectedModels.get(modelId) ?? 0;
    const delta = count - currentCount;
    const newTotal = calculateTotalInstances(this._selectedModels) + delta;

    if (newTotal > this._maxTotalInstances) {
      return false;
    }

    this._selectedModels.set(modelId, count);
    this.notifySelectionChange();
    return true;
  }

  /**
   * Clears all model selections.
   */
  clearSelections(): void {
    if (this._selectedModels.size === 0) {
      return;
    }

    this._selectedModels.clear();
    this.notifySelectionChange();
  }

  /**
   * Gets the instance count for a specific model.
   *
   * @param modelId - Model ID to get count for
   * @returns Instance count, or 0 if not selected
   */
  getInstanceCount(modelId: string): number {
    return this._selectedModels.get(modelId) ?? 0;
  }

  /**
   * Checks if a specific model is selected (has at least one instance).
   *
   * @param modelId - Model ID to check
   * @returns True if model is selected
   */
  isModelSelected(modelId: string): boolean {
    const count = this._selectedModels.get(modelId);
    return count !== undefined && count > 0;
  }

  // ---------------------------------------------------------------------------
  // Instance Limits
  // ---------------------------------------------------------------------------

  /**
   * Gets the maximum instances allowed per model.
   */
  get maxInstancesPerModel(): number {
    return this._maxInstancesPerModel;
  }

  /**
   * Gets the maximum total instances across all models.
   */
  get maxTotalInstances(): number {
    return this._maxTotalInstances;
  }

  /**
   * Gets the total number of instances across all selected models.
   */
  get totalInstances(): number {
    return calculateTotalInstances(this._selectedModels);
  }

  /**
   * Whether any more instances can be added (total limit not reached).
   */
  get canAddMore(): boolean {
    return !isAtTotalLimit(this._selectedModels, this._maxTotalInstances);
  }

  /**
   * Whether the total instance limit has been reached.
   */
  get isAtMaxInstances(): boolean {
    return isAtTotalLimit(this._selectedModels, this._maxTotalInstances);
  }

  /**
   * Whether at least one model is selected.
   */
  get hasSelectedModels(): boolean {
    return this._selectedModels.size > 0;
  }

  /**
   * Number of distinct models selected (not instance count).
   */
  get selectedModelCount(): number {
    return this._selectedModels.size;
  }

  /**
   * Checks if a specific model can have more instances added.
   *
   * @param modelId - Model ID to check
   * @returns True if model can accept more instances
   */
  canIncrementModel(modelId: string): boolean {
    if (!isValidModel(this.config.availableModels, modelId)) {
      return false;
    }

    if (isAtTotalLimit(this._selectedModels, this._maxTotalInstances)) {
      return false;
    }

    if (isModelAtLimit(this._selectedModels, modelId, this._maxInstancesPerModel)) {
      return false;
    }

    return true;
  }

  /**
   * Checks if a specific model can have instances decremented.
   *
   * @param modelId - Model ID to check
   * @returns True if model has at least one instance
   */
  canDecrementModel(modelId: string): boolean {
    const count = this._selectedModels.get(modelId);
    return count !== undefined && count > 0;
  }

  // ---------------------------------------------------------------------------
  // Model Availability
  // ---------------------------------------------------------------------------

  /**
   * Gets the availability status map for all models.
   *
   * Returns a copy to prevent external mutation.
   */
  get modelAvailability(): Map<string, ModelAvailability> {
    return new Map(this._modelAvailability);
  }

  /**
   * Gets the availability status for a specific model.
   *
   * @param modelId - Model ID to get availability for
   * @returns Availability status, or 'available' if not tracked
   */
  getModelAvailability(modelId: string): ModelAvailability {
    return this._modelAvailability.get(modelId) ?? 'available';
  }

  /**
   * Sets the availability status for a model.
   *
   * Called by external availability monitoring service.
   *
   * @param modelId - Model ID to set availability for
   * @param availability - New availability status
   */
  setModelAvailability(modelId: string, availability: ModelAvailability): void {
    this._modelAvailability.set(modelId, availability);
  }

  /**
   * Sets availability status for multiple models at once.
   *
   * @param availabilities - Map of model ID to availability status
   */
  setMultipleAvailabilities(availabilities: Map<string, ModelAvailability>): void {
    for (const [modelId, availability] of availabilities) {
      this._modelAvailability.set(modelId, availability);
    }
  }

  /**
   * Gets the count of models by availability status.
   *
   * @returns Object with counts for each availability status
   */
  get availabilityCounts(): { available: number; unavailable: number; degraded: number } {
    const counts = { available: 0, unavailable: 0, degraded: 0 };

    for (const availability of this._modelAvailability.values()) {
      counts[availability]++;
    }

    return counts;
  }

  /**
   * Checks if any selected model is unavailable.
   */
  get hasUnavailableSelectedModels(): boolean {
    for (const modelId of this._selectedModels.keys()) {
      if (this._modelAvailability.get(modelId) === 'unavailable') {
        return true;
      }
    }
    return false;
  }

  /**
   * Checks if any selected model is degraded.
   */
  get hasDegradedSelectedModels(): boolean {
    for (const modelId of this._selectedModels.keys()) {
      if (this._modelAvailability.get(modelId) === 'degraded') {
        return true;
      }
    }
    return false;
  }

  /**
   * Gets list of available models only (filtering out unavailable ones).
   */
  get availableOnlyModels(): Model[] {
    return this.config.availableModels.filter(
      model => this._modelAvailability.get(model.id) !== 'unavailable',
    );
  }

  // ---------------------------------------------------------------------------
  // Model Capabilities
  // ---------------------------------------------------------------------------

  /**
   * Gets the capabilities for a specific model.
   *
   * @param modelId - Model ID to get capabilities for
   * @returns Model capabilities, or undefined if model not found
   */
  getModelCapabilities(modelId: string): ModelCapabilities | undefined {
    const model = this.getModel(modelId);
    return model?.capabilities;
  }

  /**
   * Gets the maximum context window among all selected models.
   *
   * Returns 0 if no models are selected.
   */
  get maxContextWindowOfSelected(): number {
    let maxContext = 0;

    for (const modelId of this._selectedModels.keys()) {
      const model = this.getModel(modelId);
      if (model && model.capabilities.contextWindow > maxContext) {
        maxContext = model.capabilities.contextWindow;
      }
    }

    return maxContext;
  }

  /**
   * Calculates estimated cost for a given number of input and output tokens.
   *
   * Uses the currently selected models and their instance counts.
   *
   * @param inputTokens - Number of input tokens
   * @param outputTokens - Number of output tokens
   * @returns Estimated total cost in USD
   */
  estimateCost(inputTokens: number, outputTokens: number): number {
    let totalCost = 0;

    for (const [modelId, instanceCount] of this._selectedModels) {
      const model = this.getModel(modelId);
      if (model) {
        const inputCost = inputTokens * model.capabilities.inputCostPerToken;
        const outputCost = outputTokens * model.capabilities.outputCostPerToken;
        totalCost += (inputCost + outputCost) * instanceCount;
      }
    }

    return totalCost;
  }

  /**
   * Checks if all selected models support images (multimodal).
   */
  get allSelectedSupportImages(): boolean {
    if (this._selectedModels.size === 0) {
      return false;
    }

    for (const modelId of this._selectedModels.keys()) {
      const model = this.getModel(modelId);
      if (!model?.capabilities.supportsImages) {
        return false;
      }
    }

    return true;
  }

  /**
   * Checks if all selected models support tool use.
   */
  get allSelectedSupportToolUse(): boolean {
    if (this._selectedModels.size === 0) {
      return false;
    }

    for (const modelId of this._selectedModels.keys()) {
      const model = this.getModel(modelId);
      if (!model?.capabilities.supportsToolUse) {
        return false;
      }
    }

    return true;
  }

  // ---------------------------------------------------------------------------
  // Computed Display Properties
  // ---------------------------------------------------------------------------

  /**
   * Whether any models are available in the list.
   */
  get hasAvailableModels(): boolean {
    return this.config.availableModels.length > 0;
  }

  /**
   * Display text for empty state.
   *
   * Returns appropriate message based on current state.
   */
  get emptyStateMessage(): string {
    if (!this.hasAvailableModels) {
      return 'No models available. Contact your administrator.';
    }

    if (this.availableOnlyModels.length === 0) {
      return 'All models are currently unavailable.';
    }

    return '';
  }

  /**
   * Summary text for current selection.
   *
   * Returns a human-readable summary like "3 models, 7 instances".
   */
  get selectionSummary(): string {
    const modelCount = this._selectedModels.size;
    const totalInstances = this.totalInstances;

    if (modelCount === 0) {
      return 'No models selected';
    }

    const modelText = modelCount === 1 ? '1 model' : `${modelCount} models`;
    const instanceText = totalInstances === 1 ? '1 instance' : `${totalInstances} instances`;

    return `${modelText}, ${instanceText}`;
  }

  /**
   * Remaining instances that can be added before hitting the total limit.
   */
  get remainingInstances(): number {
    return Math.max(0, this._maxTotalInstances - this.totalInstances);
  }

  // ---------------------------------------------------------------------------
  // Private Helpers
  // ---------------------------------------------------------------------------

  /**
   * Notifies the selection change callback.
   */
  private notifySelectionChange(): void {
    this.config.onSelectionChange(new Map(this._selectedModels));
  }
}
