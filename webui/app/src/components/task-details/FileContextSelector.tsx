/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M17: File Context Selector Component
 *
 * Pure presentation component for selecting files to include in chat context.
 * Uses FileContextSelectorVM for all state and logic.
 *
 * **Architecture Pattern**: This component is a pure view following MVVM.
 * All business logic lives in the ViewModel. The component only handles:
 * - Rendering based on ViewModel state
 * - User interactions (click, toggle, search input)
 * - Passing events to ViewModel
 *
 * **Usage**:
 * ```tsx
 * <FileContextSelector
 *   availableFiles={[
 *     { path: 'src/main.ts', sizeBytes: 1000 },
 *     { path: 'README.md', sizeBytes: 2000 },
 *   ]}
 *   onSelectionChange={(selectedPaths) => updateContext(selectedPaths)}
 *   tokenEstimationFactor={4}
 * />
 * ```
 */

import { createSignal, For, Show } from 'solid-js';
import {
  FileContextSelectorVM,
  type FileContextConfig,
  type FileEntry,
  type InclusionMode,
} from '~/viewmodel/file-context-selector-vm';

/**
 * Props for FileContextSelector component.
 */
export interface FileContextSelectorProps {
  /** List of available files in the workspace */
  availableFiles: FileEntry[];
  /** Callback when selection changes */
  onSelectionChange: (selectedPaths: string[]) => void;
  /** Estimation factor for tokens (bytes per token, default: 4) */
  tokenEstimationFactor?: number;
  /** Whether modal is currently visible */
  isOpen?: boolean;
  /** Callback when modal should close */
  onClose?: () => void;
}

/**
 * File Context Selector Component.
 *
 * Modal popup for selecting files to include in chat context:
 * - Fuzzy search filtering
 * - Token count display
 * - Batch directory selection
 * - Inclusion mode switching (full/sections/range)
 * - File preview expansion
 *
 * Pure presentation component - all logic in ViewModel.
 */
export function FileContextSelector(props: FileContextSelectorProps) {
  // Create ViewModel instance
  const config: FileContextConfig = {
    availableFiles: props.availableFiles,
    onSelectionChange: props.onSelectionChange,
    ...(props.tokenEstimationFactor !== undefined && {
      tokenEstimationFactor: props.tokenEstimationFactor,
    }),
  };
  const viewModel = new FileContextSelectorVM(config);

  // Local state for search input
  const [searchQuery, setSearchQuery] = createSignal('');

  // Handler for search input changes
  const handleSearchInput = (e: Event) => {
    const target = e.target as HTMLInputElement;
    const query = target.value;
    setSearchQuery(query);
    viewModel.updateSearchQuery(query);
  };

  // Handler for file selection toggle
  const handleFileToggle = (filePath: string) => {
    viewModel.toggleFile(filePath);
  };

  // Handler for clear all selections
  const handleClearSelection = () => {
    viewModel.clearSelection();
  };

  // Handler for preview toggle
  const handlePreviewToggle = (filePath: string) => {
    viewModel.togglePreview(filePath);
  };

  // Handler for inclusion mode change
  const handleInclusionModeChange = (filePath: string, mode: InclusionMode) => {
    viewModel.setInclusionMode(filePath, mode);
  };

  // Handler for modal close
  const handleClose = () => {
    if (props.onClose) {
      props.onClose();
    }
  };

  return (
    <Show when={props.isOpen ?? true}>
      {/* Modal Backdrop */}
      <div class="fixed inset-0 bg-black bg-opacity-50 z-40" onClick={handleClose} />

      {/* Modal Content */}
      <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
        <div
          class="bg-surface-hover rounded-lg shadow-xl max-w-4xl w-full max-h-[80vh] flex flex-col"
          onClick={e => e.stopPropagation()}
        >
          {/* Header */}
          <div class="flex items-center justify-between p-4 border-b border-default">
            <h2 class="text-lg font-semibold text-heading">Select Files for Context</h2>
            <button
              onClick={handleClose}
              class="text-secondary hover:text-heading"
              aria-label="Close"
            >
              <svg class="w-6 h-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M6 18L18 6M6 6l12 12"
                />
              </svg>
            </button>
          </div>

          {/* Search Bar */}
          <div class="p-4 border-b border-default">
            <input
              type="text"
              value={searchQuery()}
              onInput={handleSearchInput}
              placeholder="Search files (fuzzy matching)..."
              class="w-full px-3 py-2 border border-default rounded-md
                     bg-surface-hover text-heading
                     placeholder-gray-500 dark:placeholder-gray-400
                     focus:outline-none focus:ring-2 focus:ring-blue-500"
            />
          </div>

          {/* Token Count Display */}
          <div class="px-4 py-2 bg-surface-overlay border-b border-default">
            <div class="flex items-center justify-between text-sm">
              <span class="text-primary">Selected: {viewModel.selectedFiles.length} file(s)</span>
              <span class="font-medium text-brand-primary">
                Total Tokens: {viewModel.totalTokens.toLocaleString()}
              </span>
            </div>
          </div>

          {/* File List */}
          <div class="flex-1 overflow-y-auto p-4">
            <Show
              when={viewModel.filteredFiles.length > 0}
              fallback={
                <div class="text-center py-8 text-secondary">
                  No files found matching "{searchQuery()}"
                </div>
              }
            >
              <div class="space-y-2">
                <For each={viewModel.filteredFiles}>
                  {file => (
                    <div class="border border-default rounded-md overflow-hidden">
                      {/* File Header */}
                      <div class="flex items-center p-3 bg-surface-overlay">
                        <input
                          type="checkbox"
                          checked={viewModel.isFileSelected(file.path)}
                          onChange={() => handleFileToggle(file.path)}
                          class="mr-3 h-4 w-4 text-blue-600 rounded border-gray-300 focus:ring-blue-500"
                        />
                        <div class="flex-1 min-w-0">
                          <div class="flex items-center justify-between">
                            <span class="text-sm font-medium text-heading truncate">
                              {file.path}
                            </span>
                            <span class="ml-2 text-xs text-secondary">
                              {Math.floor(file.sizeBytes / viewModel['tokenEstimationFactor'])}{' '}
                              tokens
                            </span>
                          </div>
                        </div>
                        <button
                          onClick={() => handlePreviewToggle(file.path)}
                          class="ml-2 p-1 text-secondary hover:text-heading"
                          aria-label="Toggle preview"
                        >
                          <svg
                            class={`w-5 h-5 transition-transform ${
                              viewModel.isPreviewExpanded(file.path) ? 'rotate-90' : ''
                            }`}
                            fill="none"
                            stroke="currentColor"
                            viewBox="0 0 24 24"
                          >
                            <path
                              stroke-linecap="round"
                              stroke-linejoin="round"
                              stroke-width="2"
                              d="M9 5l7 7-7 7"
                            />
                          </svg>
                        </button>
                      </div>

                      {/* File Preview (expanded) */}
                      <Show when={viewModel.isPreviewExpanded(file.path)}>
                        <div class="p-3 bg-surface-hover border-t border-default">
                          <div class="text-xs text-secondary mb-2">
                            Preview (actual file content would be loaded here)
                          </div>
                          <div class="bg-surface-overlay rounded p-2 text-xs font-mono text-primary">
                            <pre>{`// Preview of ${file.path}\n// (actual content not loaded in this demo)`}</pre>
                          </div>
                        </div>
                      </Show>

                      {/* Inclusion Mode Selector (if file is selected) */}
                      <Show when={viewModel.isFileSelected(file.path)}>
                        <div class="p-3 bg-surface-hover border-t border-default">
                          <label class="text-xs font-medium text-primary mb-2 block">
                            Inclusion Mode:
                          </label>
                          <div class="flex gap-2">
                            <button
                              onClick={() => handleInclusionModeChange(file.path, 'full')}
                              class={`px-3 py-1 text-xs rounded ${
                                viewModel.getInclusionMode(file.path) === 'full'
                                  ? 'bg-blue-600 text-heading'
                                  : 'bg-gray-200 dark:bg-gray-700 text-primary'
                              }`}
                            >
                              Full File
                            </button>
                            <button
                              onClick={() => handleInclusionModeChange(file.path, 'sections')}
                              class={`px-3 py-1 text-xs rounded ${
                                viewModel.getInclusionMode(file.path) === 'sections'
                                  ? 'bg-blue-600 text-heading'
                                  : 'bg-gray-200 dark:bg-gray-700 text-primary'
                              }`}
                            >
                              Sections
                            </button>
                            <button
                              onClick={() => handleInclusionModeChange(file.path, 'range')}
                              class={`px-3 py-1 text-xs rounded ${
                                viewModel.getInclusionMode(file.path) === 'range'
                                  ? 'bg-blue-600 text-heading'
                                  : 'bg-gray-200 dark:bg-gray-700 text-primary'
                              }`}
                            >
                              Line Range
                            </button>
                          </div>
                        </div>
                      </Show>
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </div>

          {/* Footer */}
          <div class="flex items-center justify-between p-4 border-t border-default">
            <button
              onClick={handleClearSelection}
              class="px-4 py-2 text-sm text-primary
                     hover:bg-surface-hover rounded-md"
            >
              Clear All
            </button>
            <button
              onClick={handleClose}
              class="px-4 py-2 text-sm bg-blue-600 text-heading
                     hover:bg-blue-700 rounded-md"
            >
              Apply Selection
            </button>
          </div>
        </div>
      </div>
    </Show>
  );
}
