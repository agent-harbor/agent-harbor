/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M17: File Context Selector Panel Component
 *
 * Enhanced file context selector with fuzzy search, line range picker,
 * markdown section selection, and token impact preview.
 * Uses FileContextSelectorVM for all state and logic.
 *
 * **Architecture Pattern**: This component is a pure view following MVVM.
 * All business logic lives in the ViewModel. The component only handles:
 * - Rendering based on ViewModel state
 * - User interactions (click, toggle, search input, hover)
 * - Passing events to ViewModel
 *
 * **Usage**:
 * ```tsx
 * <FileContextSelectorPanel
 *   availableFiles={files}
 *   onSelectionChange={(selectedPaths) => updateContext(selectedPaths)}
 *   tokenEstimationFactor={4}
 *   maxTokenBudget={100000}
 *   isOpen={true}
 *   onClose={() => setOpen(false)}
 * />
 * ```
 */

import { createSignal, For, Show, createEffect } from 'solid-js';
import {
  FileContextSelectorVM,
  type FileContextConfig,
  type FileEntry,
  type InclusionMode,
  type MarkdownSection,
} from '../../viewmodel/file-context-selector-vm.js';

/**
 * Props for FileContextSelectorPanel component.
 */
export interface FileContextSelectorPanelProps {
  /** List of available files in the workspace */
  availableFiles: FileEntry[];
  /** Callback when selection changes */
  onSelectionChange: (selectedPaths: string[]) => void;
  /** Estimation factor for tokens (bytes per token, default: 4) */
  tokenEstimationFactor?: number;
  /** Maximum token budget for context (for showing warnings) */
  maxTokenBudget?: number;
  /** Callback for loading file content (for preview) */
  onLoadFileContent?: (filePath: string) => Promise<string>;
  /** Callback for parsing markdown sections from content */
  onParseMarkdownSections?: (content: string) => MarkdownSection[];
  /** Whether modal is currently visible */
  isOpen?: boolean;
  /** Callback when modal should close */
  onClose?: () => void;
}

/**
 * File Context Selector Panel Component.
 *
 * Enhanced modal for selecting files with:
 * - Fuzzy search with scoring
 * - Line range selection picker
 * - Markdown section selection
 * - Token impact preview before adding
 * - File preview on hover
 *
 * Pure presentation component - all logic in ViewModel.
 */
export function FileContextSelectorPanel(props: FileContextSelectorPanelProps) {
  // Create ViewModel instance with optional properties spread conditionally
  const config: FileContextConfig = {
    availableFiles: props.availableFiles,
    onSelectionChange: props.onSelectionChange,
    ...(props.tokenEstimationFactor !== undefined && {
      tokenEstimationFactor: props.tokenEstimationFactor,
    }),
    ...(props.maxTokenBudget !== undefined && { maxTokenBudget: props.maxTokenBudget }),
    ...(props.onLoadFileContent !== undefined && { onLoadFileContent: props.onLoadFileContent }),
    ...(props.onParseMarkdownSections !== undefined && {
      onParseMarkdownSections: props.onParseMarkdownSections,
    }),
  };
  const viewModel = new FileContextSelectorVM(config);

  // Local reactive state
  const [searchQuery, setSearchQuery] = createSignal('');
  const [filteredFiles, setFilteredFiles] = createSignal<FileEntry[]>([]);
  const [selectedCount, setSelectedCount] = createSignal(0);
  const [totalTokens, setTotalTokens] = createSignal(0);
  const [_hoveredFile, setHoveredFile] = createSignal<string | null>(null);
  const [showLineRangePicker, setShowLineRangePicker] = createSignal(false);
  const [lineRangeFile, setLineRangeFile] = createSignal<string | null>(null);
  const [lineRangeStart, setLineRangeStart] = createSignal(1);
  const [lineRangeEnd, setLineRangeEnd] = createSignal(100);

  // Feature toggles
  const [lineRangeModeEnabled, setLineRangeModeEnabled] = createSignal(false);
  const [markdownSectionModeEnabled, setMarkdownSectionModeEnabled] = createSignal(false);

  // Sync ViewModel state
  const syncState = () => {
    setFilteredFiles([...viewModel.fuzzyFilteredFiles]);
    setSelectedCount(viewModel.selectedFiles.length);
    setTotalTokens(viewModel.totalTokens);
  };

  // Initial sync
  syncState();

  // Update filtered files when search changes
  createEffect(() => {
    viewModel.updateSearchQuery(searchQuery());
    syncState();
  });

  // Handle search input
  const handleSearchInput = (e: Event) => {
    const target = e.target as HTMLInputElement;
    setSearchQuery(target.value);
  };

  // Handle file toggle
  const handleFileToggle = (filePath: string) => {
    viewModel.toggleFile(filePath);
    syncState();
  };

  // Handle preview toggle
  const handlePreviewToggle = (filePath: string) => {
    viewModel.togglePreview(filePath);
    syncState();
  };

  // Handle hover for preview
  const handleMouseEnter = (filePath: string) => {
    setHoveredFile(filePath);
    viewModel.setHoveredFile(filePath);
  };

  const handleMouseLeave = () => {
    setHoveredFile(null);
    viewModel.setHoveredFile(null);
  };

  // Handle inclusion mode change
  const handleInclusionModeChange = (filePath: string, mode: InclusionMode) => {
    if (mode === 'range') {
      // Open line range picker
      setLineRangeFile(filePath);
      setShowLineRangePicker(true);
      const lineCount = viewModel.getFileLineCount(filePath);
      setLineRangeStart(1);
      setLineRangeEnd(lineCount ?? 100);
    } else {
      viewModel.setInclusionMode(filePath, mode);
      syncState();
    }
  };

  // Handle line range apply
  const handleApplyLineRange = () => {
    const file = lineRangeFile();
    if (file) {
      viewModel.setLineRange(file, lineRangeStart(), lineRangeEnd());
      setShowLineRangePicker(false);
      setLineRangeFile(null);
      syncState();
    }
  };

  // Handle markdown section toggle
  const handleToggleSection = (filePath: string, sectionHeading: string) => {
    viewModel.toggleMarkdownSection(filePath, sectionHeading);
    syncState();
  };

  // Handle clear selection
  const handleClearSelection = () => {
    viewModel.clearSelection();
    syncState();
  };

  // Handle modal close
  const handleClose = () => {
    if (props.onClose) {
      props.onClose();
    }
  };

  // Get token impact for a file
  const getTokenImpact = (filePath: string) => {
    return viewModel.calculateTokenImpact(filePath);
  };

  // Format bytes helper
  const formatTokens = (tokens: number): string => {
    if (tokens >= 1000) {
      return `${(tokens / 1000).toFixed(1)}k`;
    }
    return tokens.toString();
  };

  // Check if file is markdown
  const isMarkdownFile = (filePath: string): boolean => {
    const lower = filePath.toLowerCase();
    return lower.endsWith('.md') || lower.endsWith('.markdown') || lower.endsWith('.mdx');
  };

  return (
    <Show when={props.isOpen ?? true}>
      {/* Modal Backdrop */}
      <div class="modal-backdrop fixed inset-0 z-40" onClick={handleClose} />

      {/* Modal Content */}
      <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
        <div
          class="bg-surface-overlay rounded-lg shadow-xl max-w-4xl w-full max-h-[80vh] flex flex-col"
          onClick={e => e.stopPropagation()}
        >
          {/* Header */}
          <div class="flex items-center justify-between p-4 border-b border-bdr">
            <h2 class="text-lg font-semibold text-heading font-[Manrope]">
              Select Files for Context
            </h2>
            <button
              onClick={handleClose}
              class="text-muted hover:text-primary transition-colors"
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
          <div class="p-4 border-b border-bdr">
            <div class="relative">
              <input
                type="text"
                value={searchQuery()}
                onInput={handleSearchInput}
                placeholder="Search files (fuzzy matching)..."
                class="w-full px-4 py-2 pl-10 border border-bdr rounded-lg
                       bg-surface-hover text-heading
                       placeholder-muted
                       focus:outline-none focus:ring-2 focus:ring-brand-primary focus:border-transparent"
              />
              <svg
                class="absolute left-3 top-1/2 transform -translate-y-1/2 w-4 h-4 text-muted"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
                />
              </svg>
            </div>

            {/* Feature Toggles */}
            <div class="flex items-center gap-4 mt-3">
              <label class="flex items-center gap-2 text-sm text-secondary cursor-pointer">
                <input
                  type="checkbox"
                  checked={lineRangeModeEnabled()}
                  onChange={e => {
                    const enabled = (e.target as HTMLInputElement).checked;
                    setLineRangeModeEnabled(enabled);
                    viewModel.setLineRangeSelectionEnabled(enabled);
                  }}
                  class="h-4 w-4 accent-brand-primary rounded border-bdr bg-surface-hover focus:ring-brand-primary"
                />
                Line Range Selection
              </label>
              <label class="flex items-center gap-2 text-sm text-secondary cursor-pointer">
                <input
                  type="checkbox"
                  checked={markdownSectionModeEnabled()}
                  onChange={e => {
                    const enabled = (e.target as HTMLInputElement).checked;
                    setMarkdownSectionModeEnabled(enabled);
                    viewModel.setMarkdownSectionModeEnabled(enabled);
                  }}
                  class="h-4 w-4 accent-brand-primary rounded border-bdr bg-surface-hover focus:ring-brand-primary"
                />
                Markdown Sections
              </label>
            </div>
          </div>

          {/* Token Count Display */}
          <div class="px-4 py-2 bg-surface-page border-b border-bdr">
            <div class="flex items-center justify-between text-sm">
              <span class="text-secondary">
                Selected: {selectedCount()} file{selectedCount() !== 1 ? 's' : ''}
              </span>
              <div class="flex items-center gap-4">
                <span class="font-medium text-brand-primary">
                  Total Tokens: {formatTokens(totalTokens())}
                </span>
                <Show when={props.maxTokenBudget}>
                  <span
                    class={`text-sm ${
                      totalTokens() > (props.maxTokenBudget ?? 0)
                        ? 'text-status-error'
                        : totalTokens() > (props.maxTokenBudget ?? 0) * 0.8
                          ? 'text-status-warning'
                          : 'text-muted'
                    }`}
                  >
                    / {formatTokens(props.maxTokenBudget ?? 0)} budget
                  </span>
                </Show>
              </div>
            </div>
          </div>

          {/* File List */}
          <div class="flex-1 overflow-y-auto p-4">
            <Show
              when={filteredFiles().length > 0}
              fallback={
                <div class="text-center py-8 text-muted">
                  {searchQuery()
                    ? `No files found matching "${searchQuery()}"`
                    : 'No files available'}
                </div>
              }
            >
              <div class="space-y-2">
                <For each={filteredFiles()}>
                  {file => {
                    const impact = getTokenImpact(file.path);
                    const isSelected = viewModel.isFileSelected(file.path);
                    const preview = viewModel.getFilePreview(file.path);
                    const sections = viewModel.getMarkdownSections(file.path);
                    const isMarkdown = isMarkdownFile(file.path);

                    return (
                      <div
                        class={`border rounded-lg overflow-hidden transition-colors ${
                          isSelected
                            ? 'border-brand-primary bg-brand-primary/5'
                            : 'border-bdr hover:border-bdr'
                        }`}
                        onMouseEnter={() => handleMouseEnter(file.path)}
                        onMouseLeave={handleMouseLeave}
                      >
                        {/* File Header */}
                        <div class="flex items-center p-3 bg-surface-overlay">
                          <input
                            type="checkbox"
                            checked={isSelected}
                            onChange={() => handleFileToggle(file.path)}
                            class="mr-3 h-4 w-4 accent-brand-primary rounded border-bdr bg-surface-hover focus:ring-brand-primary"
                          />
                          <div class="flex-1 min-w-0">
                            <div class="flex items-center justify-between">
                              <span class="text-sm font-medium text-heading truncate">
                                {file.path}
                              </span>
                              <div class="flex items-center gap-2 ml-2">
                                {/* Token Impact Indicator */}
                                <span
                                  class={`text-xs px-2 py-0.5 rounded ${
                                    impact.exceedsBudget
                                      ? 'bg-status-error/20 text-status-error'
                                      : impact.budgetPercentage > 10
                                        ? 'bg-status-warning/20 text-status-warning'
                                        : 'bg-surface-hover text-secondary'
                                  }`}
                                  title={`${impact.fullFileTokens} tokens (${impact.budgetPercentage.toFixed(1)}% of budget)`}
                                >
                                  {formatTokens(impact.fullFileTokens)} tokens
                                </span>
                              </div>
                            </div>
                          </div>
                          <button
                            onClick={() => handlePreviewToggle(file.path)}
                            class="ml-2 p-1 text-muted hover:text-primary transition-colors"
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
                          <div class="p-3 bg-surface-page border-t border-bdr">
                            <Show
                              when={preview && !preview.loading}
                              fallback={
                                <Show
                                  when={preview?.loading}
                                  fallback={
                                    <div class="text-xs text-muted">Preview not available</div>
                                  }
                                >
                                  <div class="flex items-center gap-2 text-xs text-muted">
                                    <div class="animate-spin rounded-full h-4 w-4 border-b-2 border-brand-primary" />
                                    Loading preview...
                                  </div>
                                </Show>
                              }
                            >
                              <Show
                                when={preview?.error}
                                fallback={
                                  <div class="bg-surface-overlay rounded p-2 text-xs font-mono text-primary max-h-40 overflow-auto">
                                    <pre class="whitespace-pre-wrap">
                                      {preview?.content?.slice(0, 500) ?? ''}
                                      {(preview?.content?.length ?? 0) > 500 && '...'}
                                    </pre>
                                  </div>
                                }
                              >
                                <div class="text-xs text-status-error">{preview?.error}</div>
                              </Show>
                            </Show>
                          </div>
                        </Show>

                        {/* Inclusion Mode Selector (if file is selected) */}
                        <Show when={isSelected}>
                          <div class="p-3 bg-surface-overlay border-t border-bdr">
                            <label class="text-xs font-medium text-secondary mb-2 block">
                              Inclusion Mode:
                            </label>
                            <div class="flex gap-2 flex-wrap">
                              <button
                                onClick={() => handleInclusionModeChange(file.path, 'full')}
                                class={`px-3 py-1 text-xs rounded transition-colors ${
                                  viewModel.getInclusionMode(file.path) === 'full'
                                    ? 'bg-brand-primary text-inverse'
                                    : 'bg-surface-hover text-secondary hover:text-heading'
                                }`}
                              >
                                Full File
                              </button>
                              <Show when={lineRangeModeEnabled()}>
                                <button
                                  onClick={() => handleInclusionModeChange(file.path, 'range')}
                                  class={`px-3 py-1 text-xs rounded transition-colors ${
                                    viewModel.getInclusionMode(file.path) === 'range'
                                      ? 'bg-brand-primary text-inverse'
                                      : 'bg-surface-hover text-secondary hover:text-heading'
                                  }`}
                                >
                                  Line Range
                                </button>
                              </Show>
                              <Show when={markdownSectionModeEnabled() && isMarkdown}>
                                <button
                                  onClick={() => handleInclusionModeChange(file.path, 'sections')}
                                  class={`px-3 py-1 text-xs rounded transition-colors ${
                                    viewModel.getInclusionMode(file.path) === 'sections'
                                      ? 'bg-brand-primary text-inverse'
                                      : 'bg-surface-hover text-secondary hover:text-heading'
                                  }`}
                                >
                                  Sections
                                </button>
                              </Show>
                            </div>

                            {/* Line Range Display */}
                            <Show
                              when={
                                viewModel.getInclusionMode(file.path) === 'range' &&
                                viewModel.getInclusionStrategy(file.path)?.lineRange
                              }
                              keyed
                            >
                              {range => (
                                <div class="mt-2 text-xs text-secondary">
                                  Lines {range.start} - {range.end}
                                  <button
                                    onClick={() => {
                                      setLineRangeFile(file.path);
                                      setLineRangeStart(range.start);
                                      setLineRangeEnd(range.end);
                                      setShowLineRangePicker(true);
                                    }}
                                    class="ml-2 text-brand hover:text-brand-hover"
                                  >
                                    Edit
                                  </button>
                                </div>
                              )}
                            </Show>

                            {/* Markdown Sections */}
                            <Show
                              when={
                                viewModel.getInclusionMode(file.path) === 'sections' &&
                                sections.length > 0
                              }
                            >
                              <div class="mt-3 space-y-1">
                                <div class="text-xs text-muted mb-2">Select sections:</div>
                                <For each={sections}>
                                  {section => (
                                    <label class="flex items-center gap-2 text-xs text-primary cursor-pointer hover:bg-surface-hover p-1 rounded">
                                      <input
                                        type="checkbox"
                                        checked={viewModel.isMarkdownSectionSelected(
                                          file.path,
                                          section.heading,
                                        )}
                                        onChange={() =>
                                          handleToggleSection(file.path, section.heading)
                                        }
                                        class="h-3 w-3 accent-brand-primary rounded border-bdr bg-surface-hover focus:ring-brand-primary"
                                      />
                                      <span
                                        style={{ 'margin-left': `${(section.level - 1) * 12}px` }}
                                      >
                                        {section.heading}
                                      </span>
                                      <span class="text-muted ml-auto">
                                        ~{formatTokens(section.tokenCount)} tokens
                                      </span>
                                    </label>
                                  )}
                                </For>
                              </div>
                            </Show>
                          </div>
                        </Show>
                      </div>
                    );
                  }}
                </For>
              </div>
            </Show>
          </div>

          {/* Footer */}
          <div class="flex items-center justify-between p-4 border-t border-bdr bg-surface-page">
            <button
              onClick={handleClearSelection}
              class="px-4 py-2 text-sm text-secondary
                     hover:bg-surface-hover rounded-lg transition-colors"
            >
              Clear All
            </button>
            <button
              onClick={handleClose}
              class="px-4 py-2 text-sm bg-brand-primary text-inverse
                     hover:bg-brand-hover rounded-lg transition-colors"
            >
              Apply Selection
            </button>
          </div>
        </div>
      </div>

      {/* Line Range Picker Modal */}
      <Show when={showLineRangePicker()}>
        <div class="modal-backdrop fixed inset-0 z-60 flex items-center justify-center">
          <div
            class="bg-surface-overlay rounded-lg shadow-xl p-6 max-w-sm w-full"
            onClick={e => e.stopPropagation()}
          >
            <h3 class="text-lg font-semibold text-heading mb-4">Select Line Range</h3>
            <div class="space-y-4">
              <div>
                <label class="block text-sm text-secondary mb-1">Start Line</label>
                <input
                  type="number"
                  min="1"
                  value={lineRangeStart()}
                  onInput={e =>
                    setLineRangeStart(parseInt((e.target as HTMLInputElement).value) || 1)
                  }
                  class="w-full px-3 py-2 border border-bdr rounded-lg bg-surface-hover text-heading focus:outline-none focus:ring-2 focus:ring-brand-primary"
                />
              </div>
              <div>
                <label class="block text-sm text-secondary mb-1">End Line</label>
                <input
                  type="number"
                  min={lineRangeStart()}
                  value={lineRangeEnd()}
                  onInput={e =>
                    setLineRangeEnd(
                      parseInt((e.target as HTMLInputElement).value) || lineRangeStart(),
                    )
                  }
                  class="w-full px-3 py-2 border border-bdr rounded-lg bg-surface-hover text-heading focus:outline-none focus:ring-2 focus:ring-brand-primary"
                />
              </div>
            </div>
            <div class="flex justify-end gap-2 mt-6">
              <button
                onClick={() => setShowLineRangePicker(false)}
                class="px-4 py-2 text-sm text-secondary hover:bg-surface-hover rounded-lg transition-colors"
              >
                Cancel
              </button>
              <button
                onClick={handleApplyLineRange}
                class="px-4 py-2 text-sm bg-brand-primary text-inverse hover:bg-brand-hover rounded-lg transition-colors"
              >
                Apply
              </button>
            </div>
          </div>
        </div>
      </Show>
    </Show>
  );
}
