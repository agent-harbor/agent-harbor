/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M19: Attachment Manager Component
 *
 * Pure presentation component for managing file attachments in chat messages.
 * Uses AttachmentManagerVM for all state and logic.
 *
 * **Architecture Pattern**: This component is a pure view following MVVM.
 * All business logic lives in the ViewModel. The component only handles:
 * - Rendering based on ViewModel state
 * - User interactions (drag-drop, click, paste)
 * - Passing events to ViewModel
 *
 * **Usage**:
 * ```tsx
 * <AttachmentManager
 *   maxTotalSizeBytes={10 * 1024 * 1024}
 *   maxAttachmentCount={10}
 *   allowedTypes={['image/png', 'image/jpeg', 'text/plain']}
 *   onAttachmentsChange={(attachments) => updateContext(attachments)}
 * />
 * ```
 */

import { createSignal, For, Show, onMount, onCleanup } from 'solid-js';
import {
  AttachmentManagerVM,
  type AttachmentManagerConfig,
  type Attachment,
} from '~/viewmodel/attachment-manager-vm';

/**
 * Props for AttachmentManager component.
 */
export interface AttachmentManagerProps {
  /** Maximum total size of all attachments in bytes */
  maxTotalSizeBytes: number;
  /** Maximum number of attachments allowed */
  maxAttachmentCount: number;
  /** List of allowed MIME types (empty = all allowed) */
  allowedTypes?: string[];
  /** Callback when attachments change */
  onAttachmentsChange: (attachments: Attachment[]) => void;
  /** Callback to generate preview for an attachment */
  onLoadPreview?: (file: File) => Promise<string>;
  /** Token estimation factor (bytes per token) */
  tokenEstimationFactor?: number;
  /** Maximum token budget (for warnings) */
  maxTokenBudget?: number;
  /** Whether the component is expanded (default: true) */
  expanded?: boolean;
}

/**
 * Attachment Manager Component.
 *
 * Provides UI for managing file attachments:
 * - Drag-and-drop zone
 * - Image paste from clipboard
 * - Screenshot capture button
 * - Batch selection mode
 * - Size/token limit warnings
 * - Attachment previews
 *
 * Pure presentation component - all logic in ViewModel.
 */
export function AttachmentManager(props: AttachmentManagerProps) {
  // Create ViewModel instance with optional properties spread conditionally
  const config: AttachmentManagerConfig = {
    maxTotalSizeBytes: props.maxTotalSizeBytes,
    maxAttachmentCount: props.maxAttachmentCount,
    allowedTypes: props.allowedTypes ?? [],
    onAttachmentsChange: props.onAttachmentsChange,
    ...(props.onLoadPreview !== undefined && { onLoadPreview: props.onLoadPreview }),
    ...(props.tokenEstimationFactor !== undefined && {
      tokenEstimationFactor: props.tokenEstimationFactor,
    }),
    ...(props.maxTokenBudget !== undefined && { maxTokenBudget: props.maxTokenBudget }),
  };
  const viewModel = new AttachmentManagerVM(config);

  // Local reactive state for UI updates
  const [dragActive, setDragActive] = createSignal(false);
  const [batchMode, setBatchMode] = createSignal(false);
  const [attachments, setAttachments] = createSignal<Attachment[]>([]);
  const [error, setError] = createSignal<string | null>(null);

  // Sync ViewModel state to reactive signals
  const syncState = () => {
    setDragActive(viewModel.dragActive);
    setBatchMode(viewModel.batchSelectMode);
    setAttachments([...viewModel.attachments]);
  };

  // Handle drag events
  const handleDragEnter = (e: DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    viewModel.setDragActive(true);
    setDragActive(true);
  };

  const handleDragLeave = (e: DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    viewModel.setDragActive(false);
    setDragActive(false);
  };

  const handleDragOver = (e: DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
  };

  const handleDrop = async (e: DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    viewModel.setDragActive(false);
    setDragActive(false);
    setError(null);

    const files = e.dataTransfer?.files;
    if (files && files.length > 0) {
      const results = await viewModel.addFiles(Array.from(files));
      const errors = results.filter(r => !r.success).map(r => r.error);
      if (errors.length > 0) {
        setError(errors.join(', '));
      }
      syncState();
    }
  };

  // Handle paste event for images
  const handlePaste = (e: ClipboardEvent) => {
    const items = e.clipboardData?.items;
    if (!items) return;

    for (const item of items) {
      if (item.type.startsWith('image/')) {
        e.preventDefault();
        const file = item.getAsFile();
        if (file) {
          const reader = new FileReader();
          reader.onload = () => {
            const result = viewModel.addPastedImage(reader.result as string, item.type);
            if (!result.success) {
              setError(result.error);
            }
            syncState();
          };
          reader.readAsDataURL(file);
        }
        break;
      }
    }
  };

  // Handle file input change
  const handleFileInputChange = async (e: Event) => {
    const input = e.target as HTMLInputElement;
    const files = input.files;
    if (files && files.length > 0) {
      setError(null);
      const results = await viewModel.addFiles(Array.from(files));
      const errors = results.filter(r => !r.success).map(r => r.error);
      if (errors.length > 0) {
        setError(errors.join(', '));
      }
      syncState();
      input.value = ''; // Reset input
    }
  };

  // Handle attachment removal
  const handleRemoveAttachment = (id: string) => {
    viewModel.removeAttachment(id);
    syncState();
  };

  // Handle batch mode toggle
  const handleToggleBatchMode = () => {
    viewModel.setBatchSelectMode(!viewModel.batchSelectMode);
    syncState();
  };

  // Handle attachment selection toggle
  const handleToggleSelection = (id: string) => {
    viewModel.toggleSelection(id);
    syncState();
  };

  // Handle remove selected
  const handleRemoveSelected = () => {
    viewModel.removeSelected();
    syncState();
  };

  // Handle clear all
  const handleClearAll = () => {
    viewModel.clearAttachments();
    syncState();
  };

  // Set up paste listener
  onMount(() => {
    document.addEventListener('paste', handlePaste);
  });

  onCleanup(() => {
    document.removeEventListener('paste', handlePaste);
  });

  // Format bytes helper
  const formatBytes = (bytes: number): string => {
    if (bytes === 0) return '0 B';
    const k = 1024;
    const sizes = ['B', 'KB', 'MB', 'GB'];
    const i = Math.floor(Math.log(bytes) / Math.log(k));
    return `${parseFloat((bytes / Math.pow(k, i)).toFixed(1))} ${sizes[i]}`;
  };

  // Get attachment type icon
  const getTypeIcon = (type: string) => {
    switch (type) {
      case 'image':
        return (
          <svg class="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M4 16l4.586-4.586a2 2 0 012.828 0L16 16m-2-2l1.586-1.586a2 2 0 012.828 0L20 14m-6-6h.01M6 20h12a2 2 0 002-2V6a2 2 0 00-2-2H6a2 2 0 00-2 2v12a2 2 0 002 2z"
            />
          </svg>
        );
      case 'text':
      case 'code':
        return (
          <svg class="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
            />
          </svg>
        );
      case 'pdf':
        return (
          <svg class="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M7 21h10a2 2 0 002-2V9.414a1 1 0 00-.293-.707l-5.414-5.414A1 1 0 0012.586 3H7a2 2 0 00-2 2v14a2 2 0 002 2z"
            />
          </svg>
        );
      default:
        return (
          <svg class="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M15.172 7l-6.586 6.586a2 2 0 102.828 2.828l6.414-6.586a4 4 0 00-5.656-5.656l-6.415 6.585a6 6 0 108.486 8.486L20.5 13"
            />
          </svg>
        );
    }
  };

  return (
    <Show when={props.expanded !== false}>
      <div class="bg-gray-900 rounded-lg p-4 space-y-4" data-testid="attachment-manager">
        {/* Drop Zone */}
        <div
          class={`relative border-2 border-dashed rounded-lg p-6 text-center transition-colors ${
            dragActive()
              ? 'border-cyan-500 bg-cyan-500/10'
              : 'border-gray-700 hover:border-gray-600'
          }`}
          onDragEnter={handleDragEnter}
          onDragLeave={handleDragLeave}
          onDragOver={handleDragOver}
          onDrop={handleDrop}
        >
          <input
            type="file"
            multiple
            class="absolute inset-0 w-full h-full opacity-0 cursor-pointer"
            onChange={handleFileInputChange}
            accept={props.allowedTypes?.join(',') || '*/*'}
          />

          <div class="space-y-2">
            <svg
              class="mx-auto h-12 w-12 text-gray-500"
              fill="none"
              viewBox="0 0 24 24"
              stroke="currentColor"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M7 16a4 4 0 01-.88-7.903A5 5 0 1115.9 6L16 6a5 5 0 011 9.9M15 13l-3-3m0 0l-3 3m3-3v12"
              />
            </svg>
            <div class="text-gray-400">
              <span class="font-medium text-cyan-500">Click to upload</span> or drag and drop
            </div>
            <p class="text-xs text-gray-500">
              {props.allowedTypes && props.allowedTypes.length > 0
                ? `Allowed: ${props.allowedTypes.join(', ')}`
                : 'All file types allowed'}
            </p>
            <p class="text-xs text-gray-500">
              Max {formatBytes(props.maxTotalSizeBytes)} total, {props.maxAttachmentCount} files
            </p>
          </div>
        </div>

        {/* Error Message */}
        <Show when={error()}>
          <div class="bg-red-500/10 border border-red-500/50 rounded-lg p-3 text-sm text-red-400">
            {error()}
          </div>
        </Show>

        {/* Size Warning */}
        <Show when={viewModel.sizeWarning.hasWarning}>
          <div class="bg-yellow-500/10 border border-yellow-500/50 rounded-lg p-3 text-sm text-yellow-400">
            {viewModel.sizeWarning.message}
          </div>
        </Show>

        {/* Toolbar */}
        <Show when={attachments().length > 0}>
          <div class="flex items-center justify-between text-sm">
            <div class="text-gray-400">
              {attachments().length} file{attachments().length !== 1 ? 's' : ''} (
              {formatBytes(viewModel.totalSizeBytes)})
            </div>
            <div class="flex items-center gap-2">
              <button
                type="button"
                onClick={handleToggleBatchMode}
                class={`px-3 py-1 rounded text-sm transition-colors ${
                  batchMode()
                    ? 'bg-cyan-500 text-white'
                    : 'bg-gray-800 text-gray-400 hover:text-white'
                }`}
              >
                {batchMode() ? 'Exit Select' : 'Select'}
              </button>
              <Show when={batchMode() && viewModel.selectedCount > 0}>
                <button
                  type="button"
                  onClick={handleRemoveSelected}
                  class="px-3 py-1 rounded text-sm bg-red-500/20 text-red-400 hover:bg-red-500/30"
                >
                  Remove ({viewModel.selectedCount})
                </button>
              </Show>
              <button
                type="button"
                onClick={handleClearAll}
                class="px-3 py-1 rounded text-sm bg-gray-800 text-gray-400 hover:text-white"
              >
                Clear All
              </button>
            </div>
          </div>
        </Show>

        {/* Attachments Grid */}
        <Show when={attachments().length > 0}>
          <div class="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-3">
            <For each={attachments()}>
              {attachment => (
                <div
                  class={`relative group rounded-lg overflow-hidden border transition-colors ${
                    attachment.selected
                      ? 'border-cyan-500 bg-cyan-500/10'
                      : 'border-gray-700 bg-gray-800 hover:border-gray-600'
                  }`}
                  onClick={() => batchMode() && handleToggleSelection(attachment.id)}
                >
                  {/* Checkbox for batch mode */}
                  <Show when={batchMode()}>
                    <div class="absolute top-2 left-2 z-10">
                      <input
                        type="checkbox"
                        checked={attachment.selected}
                        onChange={() => handleToggleSelection(attachment.id)}
                        class="h-4 w-4 text-cyan-500 rounded border-gray-600 bg-gray-700 focus:ring-cyan-500"
                        onClick={e => e.stopPropagation()}
                      />
                    </div>
                  </Show>

                  {/* Preview */}
                  <div class="aspect-square bg-gray-900 flex items-center justify-center">
                    <Show
                      when={attachment.type === 'image' && attachment.preview}
                      fallback={
                        <div class="text-gray-500">{getTypeIcon(attachment.type)}</div>
                      }
                    >
                      <img
                        src={attachment.preview ?? undefined}
                        alt={attachment.name}
                        class="w-full h-full object-cover"
                      />
                    </Show>
                    <Show when={attachment.previewLoading}>
                      <div class="absolute inset-0 flex items-center justify-center bg-gray-900/50">
                        <div class="animate-spin rounded-full h-6 w-6 border-b-2 border-cyan-500" />
                      </div>
                    </Show>
                  </div>

                  {/* Info */}
                  <div class="p-2">
                    <p class="text-xs text-gray-300 truncate" title={attachment.name}>
                      {attachment.name}
                    </p>
                    <p class="text-xs text-gray-500">{formatBytes(attachment.sizeBytes)}</p>
                  </div>

                  {/* Remove button (non-batch mode) */}
                  <Show when={!batchMode()}>
                    <button
                      type="button"
                      onClick={e => {
                        e.stopPropagation();
                        handleRemoveAttachment(attachment.id);
                      }}
                      class="absolute top-2 right-2 p-1 rounded-full bg-gray-900/80 text-gray-400 hover:text-white opacity-0 group-hover:opacity-100 transition-opacity"
                      aria-label={`Remove ${attachment.name}`}
                    >
                      <svg class="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M6 18L18 6M6 6l12 12"
                        />
                      </svg>
                    </button>
                  </Show>
                </div>
              )}
            </For>
          </div>
        </Show>

        {/* Paste Hint */}
        <p class="text-xs text-gray-500 text-center">
          Tip: You can paste images from clipboard (Ctrl/Cmd+V)
        </p>
      </div>
    </Show>
  );
}
