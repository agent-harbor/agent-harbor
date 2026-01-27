/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: Tool Configuration Panel Component
 *
 * Pure presentation component for configuring which tools are available to the AI agent.
 * Uses ToolConfigurationVM for all state and logic.
 *
 * **Architecture Pattern**: This component is a pure view following MVVM.
 * All business logic lives in the ViewModel. The component only handles:
 * - Rendering based on ViewModel state
 * - User interactions (toggle, save/load sets, category selection)
 * - Passing events to ViewModel
 *
 * **Usage**:
 * ```tsx
 * <ToolConfigurationPanel
 *   availableTools={[
 *     { name: 'read', category: 'file', dependencies: [], description: 'Read files' },
 *     { name: 'edit', category: 'file', dependencies: ['read'], description: 'Edit files' },
 *   ]}
 *   onEnabledToolsChange={(enabledTools) => updateAgentConfig(enabledTools)}
 *   defaultEnabledTools={['read', 'write']}
 *   isOpen={true}
 *   onClose={() => closeModal()}
 * />
 * ```
 */

import { createSignal, For, Show } from 'solid-js';
import {
  ToolConfigurationVM,
  type ToolConfigurationConfig,
  type Tool,
  type ToolCategory,
} from '~/viewmodel/tool-configuration-vm';

/**
 * Props for ToolConfigurationPanel component.
 */
export interface ToolConfigurationPanelProps {
  /** List of all available tools */
  availableTools: Tool[];
  /** Callback when enabled tools change */
  onEnabledToolsChange: (enabledTools: string[]) => void;
  /** Default set of enabled tools */
  defaultEnabledTools?: string[];
  /** Whether modal is currently visible */
  isOpen?: boolean;
  /** Callback when modal should close */
  onClose?: () => void;
}

/**
 * Tool Configuration Panel Component.
 *
 * Modal popup for configuring AI agent tools:
 * - Tool toggle grid with categories
 * - Automatic dependency resolution
 * - Automatic dependent tool disabling
 * - Custom tool sets (save/load/delete)
 * - Tool information display (description, dependencies)
 *
 * Pure presentation component - all logic in ViewModel.
 */
export function ToolConfigurationPanel(props: ToolConfigurationPanelProps) {
  // Create ViewModel instance
  const config: ToolConfigurationConfig = {
    availableTools: props.availableTools,
    onEnabledToolsChange: props.onEnabledToolsChange,
    ...(props.defaultEnabledTools !== undefined && {
      defaultEnabledTools: props.defaultEnabledTools,
    }),
  };
  const viewModel = new ToolConfigurationVM(config);

  // Local state for tool set name input
  const [toolSetName, setToolSetName] = createSignal('');

  // Local state for selected category filter (null = all categories)
  const [selectedCategory, setSelectedCategory] = createSignal<ToolCategory | null>(null);

  // Handler for tool enable/disable toggle
  const handleToolToggle = (toolName: string) => {
    if (viewModel.isToolEnabled(toolName)) {
      viewModel.disableTool(toolName);
    } else {
      viewModel.enableTool(toolName);
    }
  };

  // Handler for save tool set
  const handleSaveToolSet = () => {
    const name = toolSetName().trim();
    if (name === '') {
      return; // Don't save empty names
    }
    viewModel.saveToolSet(name);
    setToolSetName(''); // Clear input after save
  };

  // Handler for load tool set
  const handleLoadToolSet = (setName: string) => {
    viewModel.loadToolSet(setName);
  };

  // Handler for delete tool set
  const handleDeleteToolSet = (setName: string) => {
    viewModel.deleteToolSet(setName);
  };

  // Handler for clear all enabled tools
  const handleClearAll = () => {
    viewModel.clearEnabledTools();
  };

  // Handler for reset to defaults
  const handleResetToDefaults = () => {
    viewModel.resetToDefaults();
  };

  // Get tools to display based on category filter
  const getDisplayedTools = (): Tool[] => {
    const category = selectedCategory();
    if (category === null) {
      return props.availableTools;
    }
    return viewModel.getToolsByCategory(category);
  };

  return (
    <Show when={props.isOpen}>
      <div class="fixed inset-0 z-50 flex items-center justify-center bg-black bg-opacity-50">
        {/* Modal Container */}
        <div class="bg-white dark:bg-gray-800 rounded-lg shadow-xl max-w-4xl w-full max-h-[90vh] overflow-hidden flex flex-col">
          {/* Header */}
          <div class="flex items-center justify-between p-6 border-b border-gray-200 dark:border-gray-700">
            <div class="flex flex-col">
              <h2 class="text-xl font-semibold text-gray-900 dark:text-gray-100">
                Tool Configuration
              </h2>
              <p class="text-sm text-gray-600 dark:text-gray-400 mt-1">
                {viewModel.enabledToolCount} of {viewModel.totalToolCount} tools enabled
              </p>
            </div>
            <button
              type="button"
              onClick={() => props.onClose?.()}
              class="text-gray-400 hover:text-gray-600 dark:hover:text-gray-300"
              aria-label="Close"
            >
              <svg class="w-6 h-6" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M6 18L18 6M6 6l12 12"
                />
              </svg>
            </button>
          </div>

          {/* Content */}
          <div class="flex-1 overflow-y-auto p-6 space-y-6">
            {/* Category Filter */}
            <div class="flex items-center gap-2 flex-wrap">
              <span class="text-sm font-medium text-gray-700 dark:text-gray-300">Category:</span>
              <button
                type="button"
                onClick={() => setSelectedCategory(null)}
                class={`px-3 py-1 text-sm rounded ${
                  selectedCategory() === null
                    ? 'bg-blue-600 text-white'
                    : 'bg-gray-200 dark:bg-gray-700 text-gray-700 dark:text-gray-300'
                }`}
              >
                All
              </button>
              <For each={viewModel.listCategories()}>
                {category => (
                  <button
                    type="button"
                    onClick={() => setSelectedCategory(category)}
                    class={`px-3 py-1 text-sm rounded capitalize ${
                      selectedCategory() === category
                        ? 'bg-blue-600 text-white'
                        : 'bg-gray-200 dark:bg-gray-700 text-gray-700 dark:text-gray-300'
                    }`}
                  >
                    {category}
                  </button>
                )}
              </For>
            </div>

            {/* Tools Grid */}
            <div class="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
              <For each={getDisplayedTools()}>
                {tool => {
                  const isEnabled = viewModel.isToolEnabled(tool.name);
                  const dependencies = viewModel.getDependencies(tool.name);
                  const dependents = viewModel.getDependentTools(tool.name);

                  return (
                    <div
                      class={`p-4 rounded-lg border-2 ${
                        isEnabled
                          ? 'border-blue-500 bg-blue-50 dark:bg-blue-900/20'
                          : 'border-gray-300 dark:border-gray-600 bg-white dark:bg-gray-800'
                      }`}
                    >
                      <div class="flex items-start justify-between">
                        <div class="flex-1 min-w-0">
                          <h3 class="text-sm font-semibold text-gray-900 dark:text-gray-100 truncate">
                            {tool.name}
                          </h3>
                          <p class="text-xs text-gray-600 dark:text-gray-400 mt-1">
                            {tool.description}
                          </p>
                          <Show when={dependencies.length > 0}>
                            <p class="text-xs text-gray-500 dark:text-gray-500 mt-2">
                              Requires: {dependencies.map(d => d.name).join(', ')}
                            </p>
                          </Show>
                          <Show when={dependents.length > 0 && isEnabled}>
                            <p class="text-xs text-orange-600 dark:text-orange-400 mt-1">
                              Required by: {dependents.map(d => d.name).join(', ')}
                            </p>
                          </Show>
                        </div>
                        <button
                          type="button"
                          onClick={() => handleToolToggle(tool.name)}
                          class={`ml-2 flex-shrink-0 w-12 h-6 rounded-full transition ${
                            isEnabled ? 'bg-blue-600' : 'bg-gray-300 dark:bg-gray-600'
                          }`}
                          aria-label={`Toggle ${tool.name}`}
                        >
                          <div
                            class={`w-5 h-5 bg-white rounded-full shadow-md transform transition ${
                              isEnabled ? 'translate-x-6' : 'translate-x-0.5'
                            }`}
                          />
                        </button>
                      </div>
                    </div>
                  );
                }}
              </For>
            </div>

            {/* Tool Sets Section */}
            <div class="border-t border-gray-200 dark:border-gray-700 pt-6">
              <h3 class="text-lg font-semibold text-gray-900 dark:text-gray-100 mb-4">
                Tool Sets
              </h3>

              {/* Save New Set */}
              <div class="flex items-center gap-2 mb-4">
                <input
                  type="text"
                  value={toolSetName()}
                  onInput={e => setToolSetName((e.target as HTMLInputElement).value)}
                  placeholder="Tool set name"
                  class="flex-1 px-3 py-2 text-sm border border-gray-300 dark:border-gray-600 rounded bg-white dark:bg-gray-800 text-gray-900 dark:text-gray-100"
                />
                <button
                  type="button"
                  onClick={handleSaveToolSet}
                  disabled={toolSetName().trim() === ''}
                  class="px-4 py-2 text-sm font-medium text-white bg-blue-600 hover:bg-blue-700 disabled:bg-gray-400 disabled:cursor-not-allowed rounded"
                >
                  Save Current
                </button>
              </div>

              {/* Saved Sets List */}
              <div class="space-y-2">
                <Show
                  when={viewModel.listToolSets().length > 0}
                  fallback={
                    <p class="text-sm text-gray-500 dark:text-gray-400 italic">
                      No saved tool sets
                    </p>
                  }
                >
                  <For each={viewModel.listToolSets()}>
                    {setName => (
                      <div class="flex items-center justify-between p-3 bg-gray-100 dark:bg-gray-700 rounded">
                        <span class="text-sm font-medium text-gray-900 dark:text-gray-100">
                          {setName}
                        </span>
                        <div class="flex items-center gap-2">
                          <button
                            type="button"
                            onClick={() => handleLoadToolSet(setName)}
                            class="px-3 py-1 text-sm text-blue-600 hover:text-blue-700 dark:text-blue-400 dark:hover:text-blue-300"
                          >
                            Load
                          </button>
                          <button
                            type="button"
                            onClick={() => handleDeleteToolSet(setName)}
                            class="px-3 py-1 text-sm text-red-600 hover:text-red-700 dark:text-red-400 dark:hover:text-red-300"
                          >
                            Delete
                          </button>
                        </div>
                      </div>
                    )}
                  </For>
                </Show>
              </div>
            </div>
          </div>

          {/* Footer */}
          <div class="flex items-center justify-between p-6 border-t border-gray-200 dark:border-gray-700 bg-gray-50 dark:bg-gray-900">
            <div class="flex items-center gap-2">
              <button
                type="button"
                onClick={handleResetToDefaults}
                class="px-4 py-2 text-sm font-medium text-gray-700 dark:text-gray-300 bg-white dark:bg-gray-800 border border-gray-300 dark:border-gray-600 hover:bg-gray-100 dark:hover:bg-gray-700 rounded"
              >
                Reset to Defaults
              </button>
              <button
                type="button"
                onClick={handleClearAll}
                class="px-4 py-2 text-sm font-medium text-gray-700 dark:text-gray-300 bg-white dark:bg-gray-800 border border-gray-300 dark:border-gray-600 hover:bg-gray-100 dark:hover:bg-gray-700 rounded"
              >
                Clear All
              </button>
            </div>
            <button
              type="button"
              onClick={() => props.onClose?.()}
              class="px-6 py-2 text-sm font-medium text-white bg-blue-600 hover:bg-blue-700 rounded"
            >
              Done
            </button>
          </div>
        </div>
      </div>
    </Show>
  );
}
