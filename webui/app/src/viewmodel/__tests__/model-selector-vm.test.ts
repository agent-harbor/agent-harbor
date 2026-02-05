/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Model Selector ViewModel Tests
 *
 * Comprehensive test suite for multi-select model selection with:
 * - Per-model instance counters (increment, decrement, set, remove)
 * - Instance limits enforcement (per-model and global)
 * - Model availability status tracking (available, unavailable, degraded)
 * - Model capabilities access (context window, pricing, features)
 * - Edge cases (max instances, no models available, zero count)
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (availability state to colors/text/icons) is handled by the
 * View layer. These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  ModelSelectorVM,
  type Model,
  type ModelCapabilities,
  type ModelSelectorConfig,
  type ModelAvailability,
  calculateTotalInstances,
  isAtTotalLimit,
  isModelAtLimit,
  isValidModel,
  findModelById,
} from '../model-selector-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates test model capabilities with sensible defaults.
 */
function createTestCapabilities(overrides?: Partial<ModelCapabilities>): ModelCapabilities {
  return {
    contextWindow: 100000,
    inputCostPerToken: 0.000015,
    outputCostPerToken: 0.000075,
    supportsImages: true,
    supportsToolUse: true,
    ...overrides,
  };
}

/**
 * Creates a test model with sensible defaults.
 */
function createTestModel(overrides?: Partial<Model>): Model {
  return {
    id: 'test-model-1',
    name: 'Test Model',
    provider: 'TestProvider',
    description: 'A test model for unit testing',
    capabilities: createTestCapabilities(),
    ...overrides,
  };
}

/**
 * Creates a list of test models for selection tests.
 */
function createTestModelList(): Model[] {
  return [
    {
      id: 'claude-3-opus',
      name: 'Claude 3 Opus',
      provider: 'Anthropic',
      description: 'Most powerful Claude model',
      capabilities: createTestCapabilities({
        contextWindow: 200000,
        inputCostPerToken: 0.000015,
        outputCostPerToken: 0.000075,
        supportsImages: true,
        supportsToolUse: true,
      }),
    },
    {
      id: 'claude-3-sonnet',
      name: 'Claude 3.5 Sonnet',
      provider: 'Anthropic',
      description: 'Balanced performance and cost',
      capabilities: createTestCapabilities({
        contextWindow: 200000,
        inputCostPerToken: 0.000003,
        outputCostPerToken: 0.000015,
        supportsImages: true,
        supportsToolUse: true,
      }),
    },
    {
      id: 'claude-3-haiku',
      name: 'Claude 3 Haiku',
      provider: 'Anthropic',
      description: 'Fast and affordable',
      capabilities: createTestCapabilities({
        contextWindow: 200000,
        inputCostPerToken: 0.00000025,
        outputCostPerToken: 0.00000125,
        supportsImages: true,
        supportsToolUse: true,
      }),
    },
    {
      id: 'gpt-4-turbo',
      name: 'GPT-4 Turbo',
      provider: 'OpenAI',
      description: 'OpenAI flagship model',
      capabilities: createTestCapabilities({
        contextWindow: 128000,
        inputCostPerToken: 0.00001,
        outputCostPerToken: 0.00003,
        supportsImages: true,
        supportsToolUse: true,
      }),
    },
    {
      id: 'text-only-model',
      name: 'Text Only Model',
      provider: 'Other',
      description: 'A model without image support',
      capabilities: createTestCapabilities({
        contextWindow: 8000,
        inputCostPerToken: 0.000001,
        outputCostPerToken: 0.000002,
        supportsImages: false,
        supportsToolUse: false,
      }),
    },
  ];
}

/** No-op callback for config construction. */
const noopCallback = () => {};

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(overrides?: Partial<ModelSelectorConfig>): ModelSelectorConfig {
  return {
    availableModels: createTestModelList(),
    maxInstancesPerModel: 5,
    maxTotalInstances: 10,
    onSelectionChange: noopCallback,
    ...overrides,
  };
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Model Selector ViewModel Tests', () => {
  describe('calculateTotalInstances', () => {
    it('test_empty_map: returns 0 for empty map', () => {
      expect(calculateTotalInstances(new Map())).toBe(0);
    });

    it('test_single_model: returns count for single model', () => {
      const selections = new Map([['model-1', 3]]);
      expect(calculateTotalInstances(selections)).toBe(3);
    });

    it('test_multiple_models: sums counts across models', () => {
      const selections = new Map([
        ['model-1', 3],
        ['model-2', 2],
        ['model-3', 5],
      ]);
      expect(calculateTotalInstances(selections)).toBe(10);
    });
  });

  describe('isAtTotalLimit', () => {
    it('test_below_limit: returns false when below limit', () => {
      const selections = new Map([['model-1', 3]]);
      expect(isAtTotalLimit(selections, 10)).toBe(false);
    });

    it('test_at_limit: returns true when at limit', () => {
      const selections = new Map([
        ['model-1', 5],
        ['model-2', 5],
      ]);
      expect(isAtTotalLimit(selections, 10)).toBe(true);
    });

    it('test_above_limit: returns true when above limit', () => {
      const selections = new Map([
        ['model-1', 6],
        ['model-2', 5],
      ]);
      expect(isAtTotalLimit(selections, 10)).toBe(true);
    });
  });

  describe('isModelAtLimit', () => {
    it('test_model_below_limit: returns false when below limit', () => {
      const selections = new Map([['model-1', 3]]);
      expect(isModelAtLimit(selections, 'model-1', 5)).toBe(false);
    });

    it('test_model_at_limit: returns true when at limit', () => {
      const selections = new Map([['model-1', 5]]);
      expect(isModelAtLimit(selections, 'model-1', 5)).toBe(true);
    });

    it('test_model_not_selected: returns false for unselected model', () => {
      const selections = new Map([['model-1', 3]]);
      expect(isModelAtLimit(selections, 'model-2', 5)).toBe(false);
    });
  });

  describe('isValidModel', () => {
    const models = createTestModelList();

    it('test_valid_model: returns true for valid model', () => {
      expect(isValidModel(models, 'claude-3-opus')).toBe(true);
    });

    it('test_invalid_model: returns false for invalid model', () => {
      expect(isValidModel(models, 'nonexistent-model')).toBe(false);
    });

    it('test_empty_list: returns false for empty list', () => {
      expect(isValidModel([], 'claude-3-opus')).toBe(false);
    });
  });

  describe('findModelById', () => {
    const models = createTestModelList();

    it('test_find_existing: finds existing model', () => {
      const found = findModelById(models, 'claude-3-opus');
      expect(found).toBeDefined();
      expect(found?.name).toBe('Claude 3 Opus');
    });

    it('test_find_nonexistent: returns undefined for nonexistent model', () => {
      const found = findModelById(models, 'nonexistent-model');
      expect(found).toBeUndefined();
    });
  });

  // ===========================================================================
  // Model Selection Tests
  // ===========================================================================

  describe('Model Selection', () => {
    it('test_initial_no_selection: starts with no selection', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.selectedModels.size).toBe(0);
      expect(vm.hasSelectedModels).toBe(false);
      expect(vm.totalInstances).toBe(0);
    });

    it('test_initial_with_selections: initializes with provided selections', () => {
      const initialSelections = new Map([
        ['claude-3-opus', 2],
        ['gpt-4-turbo', 1],
      ]);
      const vm = new ModelSelectorVM(createTestConfig({ initialSelections }));

      expect(vm.selectedModels.size).toBe(2);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(2);
      expect(vm.getInstanceCount('gpt-4-turbo')).toBe(1);
      expect(vm.totalInstances).toBe(3);
    });

    it('test_select_model: adds model with 1 instance', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.selectModel('claude-3-opus');

      expect(result).toBe(true);
      expect(vm.isModelSelected('claude-3-opus')).toBe(true);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(1);
    });

    it('test_select_model_increments: selecting again increments count', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');

      expect(vm.getInstanceCount('claude-3-opus')).toBe(2);
    });

    it('test_select_invalid_model: rejects invalid model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.selectModel('nonexistent-model');

      expect(result).toBe(false);
      expect(vm.selectedModels.size).toBe(0);
    });

    it('test_deselect_model: removes all instances', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');
      vm.deselectModel('claude-3-opus');

      expect(vm.isModelSelected('claude-3-opus')).toBe(false);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(0);
    });

    it('test_is_model_selected: correctly reports selection status', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      expect(vm.isModelSelected('claude-3-opus')).toBe(false);

      vm.selectModel('claude-3-opus');
      expect(vm.isModelSelected('claude-3-opus')).toBe(true);

      vm.removeModel('claude-3-opus');
      expect(vm.isModelSelected('claude-3-opus')).toBe(false);
    });

    it('test_selection_callback: calls onSelectionChange callback', () => {
      const onSelectionChange = vi.fn();
      const vm = new ModelSelectorVM(createTestConfig({ onSelectionChange }));

      vm.selectModel('claude-3-opus');
      expect(onSelectionChange).toHaveBeenCalledTimes(1);
      expect(onSelectionChange).toHaveBeenCalledWith(new Map([['claude-3-opus', 1]]));

      vm.incrementModel('claude-3-opus');
      expect(onSelectionChange).toHaveBeenCalledTimes(2);
      expect(onSelectionChange).toHaveBeenCalledWith(new Map([['claude-3-opus', 2]]));
    });

    it('test_selected_models_list: returns detailed selection list', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');
      vm.selectModel('gpt-4-turbo');

      const list = vm.selectedModelsList;
      expect(list).toHaveLength(2);

      const opusEntry = list.find(s => s.model.id === 'claude-3-opus');
      expect(opusEntry?.instanceCount).toBe(2);
      expect(opusEntry?.availability).toBe('available');

      const gptEntry = list.find(s => s.model.id === 'gpt-4-turbo');
      expect(gptEntry?.instanceCount).toBe(1);
    });

    it('test_clear_selections: removes all selections', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('gpt-4-turbo');

      vm.clearSelections();

      expect(vm.hasSelectedModels).toBe(false);
      expect(vm.totalInstances).toBe(0);
    });
  });

  // ===========================================================================
  // Increment/Decrement Tests
  // ===========================================================================

  describe('Increment and Decrement', () => {
    it('test_increment_new_model: adds new model with 1 instance', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.incrementModel('claude-3-opus');

      expect(result).toBe(true);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(1);
    });

    it('test_increment_existing_model: increases count', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.incrementModel('claude-3-opus');
      vm.incrementModel('claude-3-opus');
      vm.incrementModel('claude-3-opus');

      expect(vm.getInstanceCount('claude-3-opus')).toBe(3);
    });

    it('test_increment_invalid_model: rejects invalid model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.incrementModel('nonexistent');

      expect(result).toBe(false);
    });

    it('test_decrement_existing_model: decreases count', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');

      vm.decrementModel('claude-3-opus');
      expect(vm.getInstanceCount('claude-3-opus')).toBe(2);
    });

    it('test_decrement_to_zero_removes: removes model when count reaches zero', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');

      const result = vm.decrementModel('claude-3-opus');

      expect(result).toBe(true);
      expect(vm.isModelSelected('claude-3-opus')).toBe(false);
      expect(vm.selectedModels.has('claude-3-opus')).toBe(false);
    });

    it('test_decrement_not_selected: returns false for unselected model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.decrementModel('claude-3-opus');

      expect(result).toBe(false);
    });

    it('test_can_increment_model: correctly reports increment capability', () => {
      const vm = new ModelSelectorVM(
        createTestConfig({ maxInstancesPerModel: 2, maxTotalInstances: 10 }),
      );

      expect(vm.canIncrementModel('claude-3-opus')).toBe(true);

      vm.selectModel('claude-3-opus');
      expect(vm.canIncrementModel('claude-3-opus')).toBe(true);

      vm.selectModel('claude-3-opus');
      expect(vm.canIncrementModel('claude-3-opus')).toBe(false); // At per-model limit
    });

    it('test_can_decrement_model: correctly reports decrement capability', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      expect(vm.canDecrementModel('claude-3-opus')).toBe(false);

      vm.selectModel('claude-3-opus');
      expect(vm.canDecrementModel('claude-3-opus')).toBe(true);

      vm.decrementModel('claude-3-opus');
      expect(vm.canDecrementModel('claude-3-opus')).toBe(false);
    });
  });

  // ===========================================================================
  // Remove Model Tests
  // ===========================================================================

  describe('Remove Model', () => {
    it('test_remove_selected_model: removes model entirely', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');

      const result = vm.removeModel('claude-3-opus');

      expect(result).toBe(true);
      expect(vm.isModelSelected('claude-3-opus')).toBe(false);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(0);
    });

    it('test_remove_not_selected: returns false for unselected model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.removeModel('claude-3-opus');

      expect(result).toBe(false);
    });

    it('test_remove_updates_total: updates total instance count', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');
      vm.selectModel('gpt-4-turbo');

      expect(vm.totalInstances).toBe(3);

      vm.removeModel('claude-3-opus');
      expect(vm.totalInstances).toBe(1);
    });
  });

  // ===========================================================================
  // Set Instance Count Tests
  // ===========================================================================

  describe('Set Instance Count', () => {
    it('test_set_instance_count: sets count directly', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.setInstanceCount('claude-3-opus', 3);

      expect(result).toBe(true);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(3);
    });

    it('test_set_zero_removes: setting to 0 removes model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');

      const result = vm.setInstanceCount('claude-3-opus', 0);

      expect(result).toBe(true);
      expect(vm.isModelSelected('claude-3-opus')).toBe(false);
    });

    it('test_set_invalid_model: rejects invalid model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.setInstanceCount('nonexistent', 3);

      expect(result).toBe(false);
    });

    it('test_set_negative: rejects negative count', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.setInstanceCount('claude-3-opus', -1);

      expect(result).toBe(false);
    });

    it('test_set_non_integer: rejects non-integer count', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const result = vm.setInstanceCount('claude-3-opus', 2.5);

      expect(result).toBe(false);
    });

    it('test_set_exceeds_per_model_limit: rejects when exceeding per-model limit', () => {
      const vm = new ModelSelectorVM(createTestConfig({ maxInstancesPerModel: 3 }));
      const result = vm.setInstanceCount('claude-3-opus', 4);

      expect(result).toBe(false);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(0);
    });

    it('test_set_exceeds_total_limit: rejects when exceeding total limit', () => {
      const vm = new ModelSelectorVM(
        createTestConfig({ maxInstancesPerModel: 10, maxTotalInstances: 5 }),
      );
      const result = vm.setInstanceCount('claude-3-opus', 6);

      expect(result).toBe(false);
    });

    it('test_set_within_limits_with_existing: accounts for existing selections', () => {
      const vm = new ModelSelectorVM(
        createTestConfig({ maxInstancesPerModel: 5, maxTotalInstances: 10 }),
      );

      vm.setInstanceCount('claude-3-opus', 4);
      vm.setInstanceCount('gpt-4-turbo', 4);

      // Can increase claude to 5 (total would be 9)
      expect(vm.setInstanceCount('claude-3-opus', 5)).toBe(true);
      expect(vm.totalInstances).toBe(9);

      // Can set gpt to 5 (total would be exactly 10, which is allowed)
      expect(vm.setInstanceCount('gpt-4-turbo', 5)).toBe(true);
      expect(vm.totalInstances).toBe(10);

      // Cannot exceed total of 10
      expect(vm.setInstanceCount('claude-3-haiku', 1)).toBe(false);
    });
  });

  // ===========================================================================
  // Instance Limits Tests
  // ===========================================================================

  describe('Instance Limits', () => {
    it('test_default_limits: uses default limits', () => {
      const {
        maxInstancesPerModel: _,
        maxTotalInstances: _m,
        ...configWithoutLimits
      } = createTestConfig();
      const vm = new ModelSelectorVM(configWithoutLimits);

      expect(vm.maxInstancesPerModel).toBe(5);
      expect(vm.maxTotalInstances).toBe(10);
    });

    it('test_custom_limits: respects custom limits', () => {
      const vm = new ModelSelectorVM(
        createTestConfig({
          maxInstancesPerModel: 3,
          maxTotalInstances: 8,
        }),
      );

      expect(vm.maxInstancesPerModel).toBe(3);
      expect(vm.maxTotalInstances).toBe(8);
    });

    it('test_per_model_limit_enforced: enforces per-model limit', () => {
      const vm = new ModelSelectorVM(createTestConfig({ maxInstancesPerModel: 2 }));

      expect(vm.incrementModel('claude-3-opus')).toBe(true);
      expect(vm.incrementModel('claude-3-opus')).toBe(true);
      expect(vm.incrementModel('claude-3-opus')).toBe(false); // At limit

      expect(vm.getInstanceCount('claude-3-opus')).toBe(2);
    });

    it('test_total_limit_enforced: enforces total limit', () => {
      const vm = new ModelSelectorVM(
        createTestConfig({
          maxInstancesPerModel: 5,
          maxTotalInstances: 3,
        }),
      );

      expect(vm.incrementModel('claude-3-opus')).toBe(true);
      expect(vm.incrementModel('gpt-4-turbo')).toBe(true);
      expect(vm.incrementModel('claude-3-sonnet')).toBe(true);
      expect(vm.incrementModel('claude-3-haiku')).toBe(false); // At total limit

      expect(vm.totalInstances).toBe(3);
    });

    it('test_can_add_more: correctly reports add capability', () => {
      const vm = new ModelSelectorVM(createTestConfig({ maxTotalInstances: 2 }));

      expect(vm.canAddMore).toBe(true);

      vm.incrementModel('claude-3-opus');
      expect(vm.canAddMore).toBe(true);

      vm.incrementModel('claude-3-opus');
      expect(vm.canAddMore).toBe(false);
    });

    it('test_is_at_max_instances: correctly reports max status', () => {
      const vm = new ModelSelectorVM(createTestConfig({ maxTotalInstances: 2 }));

      expect(vm.isAtMaxInstances).toBe(false);

      vm.setInstanceCount('claude-3-opus', 2);
      expect(vm.isAtMaxInstances).toBe(true);
    });

    it('test_remaining_instances: calculates remaining correctly', () => {
      const vm = new ModelSelectorVM(createTestConfig({ maxTotalInstances: 10 }));

      expect(vm.remainingInstances).toBe(10);

      vm.setInstanceCount('claude-3-opus', 3);
      expect(vm.remainingInstances).toBe(7);

      vm.setInstanceCount('gpt-4-turbo', 5);
      expect(vm.remainingInstances).toBe(2);
    });
  });

  // ===========================================================================
  // Model Availability Tests
  // ===========================================================================

  describe('Model Availability', () => {
    it('test_initial_availability: all models available by default', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      expect(vm.getModelAvailability('claude-3-opus')).toBe('available');
      expect(vm.getModelAvailability('gpt-4-turbo')).toBe('available');
    });

    it('test_set_availability: sets availability status', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      vm.setModelAvailability('claude-3-opus', 'unavailable');
      expect(vm.getModelAvailability('claude-3-opus')).toBe('unavailable');

      vm.setModelAvailability('gpt-4-turbo', 'degraded');
      expect(vm.getModelAvailability('gpt-4-turbo')).toBe('degraded');
    });

    it('test_set_multiple_availabilities: sets multiple at once', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      vm.setMultipleAvailabilities(
        new Map<string, ModelAvailability>([
          ['claude-3-opus', 'unavailable'],
          ['gpt-4-turbo', 'degraded'],
        ]),
      );

      expect(vm.getModelAvailability('claude-3-opus')).toBe('unavailable');
      expect(vm.getModelAvailability('gpt-4-turbo')).toBe('degraded');
      expect(vm.getModelAvailability('claude-3-sonnet')).toBe('available');
    });

    it('test_availability_counts: counts models by status', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      vm.setModelAvailability('claude-3-opus', 'unavailable');
      vm.setModelAvailability('gpt-4-turbo', 'degraded');

      const counts = vm.availabilityCounts;
      expect(counts.available).toBe(3);
      expect(counts.unavailable).toBe(1);
      expect(counts.degraded).toBe(1);
    });

    it('test_has_unavailable_selected: detects unavailable selected models', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.selectModel('gpt-4-turbo');

      expect(vm.hasUnavailableSelectedModels).toBe(false);

      vm.setModelAvailability('claude-3-opus', 'unavailable');
      expect(vm.hasUnavailableSelectedModels).toBe(true);
    });

    it('test_has_degraded_selected: detects degraded selected models', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');

      expect(vm.hasDegradedSelectedModels).toBe(false);

      vm.setModelAvailability('claude-3-opus', 'degraded');
      expect(vm.hasDegradedSelectedModels).toBe(true);
    });

    it('test_available_only_models: filters out unavailable models', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      vm.setModelAvailability('claude-3-opus', 'unavailable');
      vm.setModelAvailability('gpt-4-turbo', 'unavailable');

      const available = vm.availableOnlyModels;
      expect(available).toHaveLength(3);
      expect(available.find(m => m.id === 'claude-3-opus')).toBeUndefined();
      expect(available.find(m => m.id === 'gpt-4-turbo')).toBeUndefined();
    });

    it('test_selected_models_list_includes_availability: includes availability in list', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.setModelAvailability('claude-3-opus', 'degraded');

      const list = vm.selectedModelsList;
      expect(list[0]?.availability).toBe('degraded');
    });

    it('test_model_availability_map: returns copy of availability map', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.setModelAvailability('claude-3-opus', 'unavailable');

      const map = vm.modelAvailability;
      expect(map.get('claude-3-opus')).toBe('unavailable');

      // Verify it's a copy
      map.set('claude-3-opus', 'available');
      expect(vm.getModelAvailability('claude-3-opus')).toBe('unavailable');
    });
  });

  // ===========================================================================
  // Model Capabilities Tests
  // ===========================================================================

  describe('Model Capabilities', () => {
    it('test_get_model_capabilities: returns capabilities', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      const capabilities = vm.getModelCapabilities('claude-3-opus');
      expect(capabilities).toBeDefined();
      expect(capabilities?.contextWindow).toBe(200000);
      expect(capabilities?.supportsImages).toBe(true);
    });

    it('test_get_nonexistent_capabilities: returns undefined for invalid model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const capabilities = vm.getModelCapabilities('nonexistent');
      expect(capabilities).toBeUndefined();
    });

    it('test_max_context_window_of_selected: finds max context', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      expect(vm.maxContextWindowOfSelected).toBe(0); // No selection

      vm.selectModel('text-only-model'); // 8000 context
      expect(vm.maxContextWindowOfSelected).toBe(8000);

      vm.selectModel('claude-3-opus'); // 200000 context
      expect(vm.maxContextWindowOfSelected).toBe(200000);
    });

    it('test_estimate_cost: calculates cost correctly', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus'); // 0.000015 input, 0.000075 output

      // 1000 input tokens, 500 output tokens, 1 instance
      const cost = vm.estimateCost(1000, 500);
      const expected = 1000 * 0.000015 + 500 * 0.000075;
      expect(cost).toBeCloseTo(expected);
    });

    it('test_estimate_cost_multiple_instances: multiplies by instance count', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.setInstanceCount('claude-3-opus', 3);

      const cost = vm.estimateCost(1000, 500);
      const expected = (1000 * 0.000015 + 500 * 0.000075) * 3;
      expect(cost).toBeCloseTo(expected);
    });

    it('test_estimate_cost_multiple_models: sums across models', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.setInstanceCount('claude-3-opus', 2); // 0.000015 input, 0.000075 output
      vm.setInstanceCount('gpt-4-turbo', 1); // 0.00001 input, 0.00003 output

      const cost = vm.estimateCost(1000, 500);

      const opusCost = (1000 * 0.000015 + 500 * 0.000075) * 2;
      const gptCost = (1000 * 0.00001 + 500 * 0.00003) * 1;
      expect(cost).toBeCloseTo(opusCost + gptCost);
    });

    it('test_all_selected_support_images: checks image support', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      expect(vm.allSelectedSupportImages).toBe(false); // No selection

      vm.selectModel('claude-3-opus'); // Supports images
      expect(vm.allSelectedSupportImages).toBe(true);

      vm.selectModel('text-only-model'); // Does not support images
      expect(vm.allSelectedSupportImages).toBe(false);
    });

    it('test_all_selected_support_tool_use: checks tool use support', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      expect(vm.allSelectedSupportToolUse).toBe(false); // No selection

      vm.selectModel('claude-3-opus'); // Supports tool use
      expect(vm.allSelectedSupportToolUse).toBe(true);

      vm.selectModel('text-only-model'); // Does not support tool use
      expect(vm.allSelectedSupportToolUse).toBe(false);
    });
  });

  // ===========================================================================
  // Available Models Management Tests
  // ===========================================================================

  describe('Available Models Management', () => {
    it('test_available_models: returns model list', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.availableModels).toHaveLength(5);
    });

    it('test_set_available_models: updates model list', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const newModels = [createTestModel({ id: 'new-model', name: 'New Model' })];

      vm.setAvailableModels(newModels);

      expect(vm.availableModels).toHaveLength(1);
      expect(vm.availableModels[0]?.id).toBe('new-model');
    });

    it('test_set_available_models_preserves_availability: new models get available status', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.setModelAvailability('claude-3-opus', 'unavailable');

      const newModels = [
        ...createTestModelList(),
        createTestModel({ id: 'brand-new', name: 'Brand New' }),
      ];
      vm.setAvailableModels(newModels);

      // Existing model keeps its status
      expect(vm.getModelAvailability('claude-3-opus')).toBe('unavailable');
      // New model gets default available status
      expect(vm.getModelAvailability('brand-new')).toBe('available');
    });

    it('test_get_model: finds model by id', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      const model = vm.getModel('claude-3-opus');
      expect(model).toBeDefined();
      expect(model?.name).toBe('Claude 3 Opus');
    });

    it('test_get_model_not_found: returns undefined for unknown id', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      const model = vm.getModel('unknown');
      expect(model).toBeUndefined();
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_has_available_models: returns true when models exist', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.hasAvailableModels).toBe(true);
    });

    it('test_has_available_models_empty: returns false when no models', () => {
      const vm = new ModelSelectorVM(createTestConfig({ availableModels: [] }));
      expect(vm.hasAvailableModels).toBe(false);
    });

    it('test_has_selected_models: returns true when models selected', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.hasSelectedModels).toBe(false);

      vm.selectModel('claude-3-opus');
      expect(vm.hasSelectedModels).toBe(true);
    });

    it('test_selected_model_count: returns count of distinct models', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      expect(vm.selectedModelCount).toBe(0);

      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');
      vm.selectModel('claude-3-opus');
      expect(vm.selectedModelCount).toBe(1);

      vm.selectModel('gpt-4-turbo');
      expect(vm.selectedModelCount).toBe(2);
    });

    it('test_selection_summary_none: shows no selection message', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.selectionSummary).toBe('No models selected');
    });

    it('test_selection_summary_singular: handles singular forms', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');

      expect(vm.selectionSummary).toBe('1 model, 1 instance');
    });

    it('test_selection_summary_plural: handles plural forms', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.setInstanceCount('claude-3-opus', 3);
      vm.setInstanceCount('gpt-4-turbo', 2);

      expect(vm.selectionSummary).toBe('2 models, 5 instances');
    });

    it('test_empty_state_message_no_models: shows no models message', () => {
      const vm = new ModelSelectorVM(createTestConfig({ availableModels: [] }));
      expect(vm.emptyStateMessage).toBe('No models available. Contact your administrator.');
    });

    it('test_empty_state_message_all_unavailable: shows all unavailable message', () => {
      const vm = new ModelSelectorVM(createTestConfig());

      for (const model of vm.availableModels) {
        vm.setModelAvailability(model.id, 'unavailable');
      }

      expect(vm.emptyStateMessage).toBe('All models are currently unavailable.');
    });

    it('test_empty_state_message_normal: returns empty string when normal', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.emptyStateMessage).toBe('');
    });
  });

  // ===========================================================================
  // Edge Cases
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_no_models_available: handles empty model list', () => {
      const vm = new ModelSelectorVM(createTestConfig({ availableModels: [] }));

      expect(vm.hasAvailableModels).toBe(false);
      expect(vm.selectModel('any-model')).toBe(false);
      expect(vm.emptyStateMessage).toContain('No models available');
    });

    it('test_max_instances_one: works with max 1 instance per model', () => {
      const vm = new ModelSelectorVM(createTestConfig({ maxInstancesPerModel: 1 }));

      expect(vm.incrementModel('claude-3-opus')).toBe(true);
      expect(vm.incrementModel('claude-3-opus')).toBe(false);
      expect(vm.getInstanceCount('claude-3-opus')).toBe(1);
    });

    it('test_total_limit_one: works with total limit of 1', () => {
      const vm = new ModelSelectorVM(createTestConfig({ maxTotalInstances: 1 }));

      expect(vm.incrementModel('claude-3-opus')).toBe(true);
      expect(vm.incrementModel('gpt-4-turbo')).toBe(false);
      expect(vm.totalInstances).toBe(1);
    });

    it('test_selected_models_returns_copy: prevents external mutation', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');

      const selections = vm.selectedModels;
      selections.set('claude-3-opus', 100);

      expect(vm.getInstanceCount('claude-3-opus')).toBe(1);
    });

    it('test_rapid_selection_changes: handles rapid changes', () => {
      const onSelectionChange = vi.fn();
      const vm = new ModelSelectorVM(createTestConfig({ onSelectionChange }));

      for (let i = 0; i < 10; i++) {
        vm.incrementModel('claude-3-opus');
      }

      // Only 5 should succeed (per-model limit)
      expect(vm.getInstanceCount('claude-3-opus')).toBe(5);
      expect(onSelectionChange).toHaveBeenCalledTimes(5);
    });

    it('test_clear_empty_selections: clearing empty is no-op', () => {
      const onSelectionChange = vi.fn();
      const vm = new ModelSelectorVM(createTestConfig({ onSelectionChange }));

      vm.clearSelections();
      expect(onSelectionChange).not.toHaveBeenCalled();
    });

    it('test_get_instance_count_unselected: returns 0 for unselected', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.getInstanceCount('claude-3-opus')).toBe(0);
      expect(vm.getInstanceCount('nonexistent')).toBe(0);
    });

    it('test_availability_unknown_model: returns available for unknown model', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.getModelAvailability('nonexistent')).toBe('available');
    });

    it('test_estimate_cost_no_selection: returns 0 with no selection', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      expect(vm.estimateCost(1000, 500)).toBe(0);
    });

    it('test_estimate_cost_zero_tokens: returns 0 with zero tokens', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      expect(vm.estimateCost(0, 0)).toBe(0);
    });

    it('test_selected_models_list_filters_zero_count: excludes zero count models', () => {
      const vm = new ModelSelectorVM(createTestConfig());
      vm.selectModel('claude-3-opus');
      vm.removeModel('claude-3-opus');

      expect(vm.selectedModelsList).toHaveLength(0);
    });
  });
});
