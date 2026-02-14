/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M19: Conversation Export ViewModel
 *
 * Manages state for exporting conversations in various formats (Markdown, PDF, JSON).
 * Handles format selection, export options, progress tracking, and download generation.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. External services (file generation,
 * download triggering) are expected to be driven externally with results passed
 * back into the ViewModel.
 *
 * **Key Behaviors** (from WebUI-PRD lines 363-366):
 * - Export conversations as Markdown
 * - Export conversations as PDF
 * - Export conversations as JSON
 * - Format selection and download state tracking
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const exporter = new ConversationExportVM({
 *   onExport: (data) => generateExport(data),
 *   onDownload: (blob, filename) => downloadFile(blob, filename),
 * });
 *
 * exporter.setFormat('markdown');
 * exporter.setIncludeTimestamps(true);
 * await exporter.exportConversation(messages);
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Supported export formats.
 */
export type ExportFormat = 'markdown' | 'pdf' | 'json';

/**
 * Export state machine states.
 *
 * - idle: Ready to export, no export in progress
 * - preparing: Gathering data and preparing for export
 * - exporting: Export is being generated
 * - downloading: Download is in progress
 * - completed: Export completed successfully
 * - error: Export failed
 */
export type ExportState =
  | 'idle'
  | 'preparing'
  | 'exporting'
  | 'downloading'
  | 'completed'
  | 'error';

/**
 * Message type for export.
 */
export interface ExportMessage {
  /** Unique message ID */
  id: string;
  /** Message role (user, assistant, system, thought) */
  role: 'user' | 'assistant' | 'system' | 'thought' | 'tool';
  /** Message content */
  content: string;
  /** Timestamp of the message */
  timestamp?: string;
  /** Tool name if this is a tool execution */
  toolName?: string;
  /** Tool output if available */
  toolOutput?: string;
  /** File path if this is a file operation */
  filePath?: string;
}

/**
 * Conversation data for export.
 */
export interface ConversationData {
  /** Session ID */
  sessionId: string;
  /** Session title or prompt excerpt */
  title: string;
  /** Repository URL */
  repositoryUrl?: string;
  /** Branch name */
  branchName?: string;
  /** Session start time */
  startedAt?: string;
  /** Session end time */
  endedAt?: string;
  /** Messages in the conversation */
  messages: ExportMessage[];
}

/**
 * Export options configuration.
 */
export interface ExportOptions {
  /** Whether to include system messages */
  includeSystemMessages: boolean;
  /** Whether to include timestamps on messages */
  includeTimestamps: boolean;
  /** Whether to include tool executions */
  includeToolExecutions: boolean;
  /** Whether to include thought/reasoning blocks */
  includeThoughts: boolean;
  /** Whether to include metadata (repo, branch, etc.) */
  includeMetadata: boolean;
}

/**
 * Result of an export operation.
 */
export interface ExportResult {
  /** The generated content as a Blob */
  blob: Blob;
  /** Suggested filename for download */
  filename: string;
  /** MIME type of the content */
  mimeType: string;
  /** Size in bytes */
  size: number;
}

/**
 * Configuration for the ConversationExportVM.
 */
export interface ConversationExportConfig {
  /** Callback when export starts */
  onExportStart?: () => void;
  /** Callback when export completes */
  onExportComplete?: (result: ExportResult) => void;
  /** Callback when export fails */
  onExportError?: (error: string) => void;
  /** Callback when download is triggered */
  onDownload?: (blob: Blob, filename: string) => void;
  /** Callback when format changes */
  onFormatChange?: (format: ExportFormat) => void;
  /** Callback when options change */
  onOptionsChange?: (options: ExportOptions) => void;
}

// =============================================================================
// Default Values
// =============================================================================

/**
 * Default export options.
 */
export const DEFAULT_EXPORT_OPTIONS: ExportOptions = {
  includeSystemMessages: false,
  includeTimestamps: true,
  includeToolExecutions: true,
  includeThoughts: true,
  includeMetadata: true,
};

/**
 * MIME types for each export format.
 */
export const FORMAT_MIME_TYPES: Record<ExportFormat, string> = {
  markdown: 'text/markdown',
  pdf: 'application/pdf',
  json: 'application/json',
};

/**
 * File extensions for each export format.
 */
export const FORMAT_EXTENSIONS: Record<ExportFormat, string> = {
  markdown: 'md',
  pdf: 'pdf',
  json: 'json',
};

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Formats a timestamp for display.
 *
 * @param timestamp - ISO timestamp string
 * @returns Formatted timestamp or empty string if not provided
 */
export function formatTimestamp(timestamp: string | undefined): string {
  if (!timestamp) {
    return '';
  }

  try {
    const date = new Date(timestamp);
    // Check for invalid date (NaN check on getTime())
    if (isNaN(date.getTime())) {
      return timestamp;
    }
    return date.toLocaleString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch {
    return timestamp;
  }
}

/**
 * Generates a safe filename from a title.
 *
 * @param title - Original title
 * @param sessionId - Session ID for fallback
 * @returns Safe filename (without extension)
 */
export function generateFilename(title: string, sessionId: string): string {
  // First trim the title to remove leading/trailing whitespace
  const trimmed = title.trim();

  if (trimmed.length === 0) {
    return `conversation-${sessionId.substring(0, 8)}`;
  }

  // Take first 50 chars of title, sanitize for filename
  const sanitized = trimmed
    .substring(0, 50)
    .replace(/[^a-zA-Z0-9\s-_]/g, '')
    .replace(/\s+/g, '-')
    .toLowerCase()
    .replace(/^-+|-+$/g, ''); // Remove leading/trailing dashes

  if (sanitized.length === 0) {
    return `conversation-${sessionId.substring(0, 8)}`;
  }

  return sanitized;
}

/**
 * Converts a message to Markdown format.
 *
 * @param message - The message to convert
 * @param options - Export options
 * @returns Markdown string
 */
export function messageToMarkdown(message: ExportMessage, options: ExportOptions): string {
  const parts: string[] = [];

  // Role header
  let roleLabel: string;
  switch (message.role) {
    case 'user':
      roleLabel = '**You**';
      break;
    case 'assistant':
      roleLabel = '**Assistant**';
      break;
    case 'system':
      roleLabel = '**System**';
      break;
    case 'thought':
      roleLabel = '**Thinking**';
      break;
    case 'tool':
      roleLabel = `**Tool: ${message.toolName || 'Unknown'}**`;
      break;
    default:
      roleLabel = '**Message**';
  }

  // Add timestamp if enabled
  if (options.includeTimestamps && message.timestamp) {
    parts.push(`### ${roleLabel} _(${formatTimestamp(message.timestamp)})_`);
  } else {
    parts.push(`### ${roleLabel}`);
  }

  parts.push('');

  // Content
  if (message.content) {
    parts.push(message.content);
    parts.push('');
  }

  // Tool output if available
  if (message.role === 'tool' && message.toolOutput) {
    parts.push('**Output:**');
    parts.push('```');
    parts.push(message.toolOutput);
    parts.push('```');
    parts.push('');
  }

  // File path if available
  if (message.filePath) {
    parts.push(`**File:** \`${message.filePath}\``);
    parts.push('');
  }

  return parts.join('\n');
}

/**
 * Converts a conversation to Markdown format.
 *
 * @param data - Conversation data
 * @param options - Export options
 * @returns Complete Markdown string
 */
export function conversationToMarkdown(data: ConversationData, options: ExportOptions): string {
  const parts: string[] = [];

  // Title
  parts.push(`# ${data.title || 'Conversation Export'}`);
  parts.push('');

  // Metadata if enabled
  if (options.includeMetadata) {
    parts.push('## Metadata');
    parts.push('');
    parts.push(`- **Session ID:** ${data.sessionId}`);

    if (data.repositoryUrl) {
      parts.push(`- **Repository:** ${data.repositoryUrl}`);
    }

    if (data.branchName) {
      parts.push(`- **Branch:** ${data.branchName}`);
    }

    if (data.startedAt) {
      parts.push(`- **Started:** ${formatTimestamp(data.startedAt)}`);
    }

    if (data.endedAt) {
      parts.push(`- **Ended:** ${formatTimestamp(data.endedAt)}`);
    }

    parts.push('');
    parts.push('---');
    parts.push('');
  }

  // Messages
  parts.push('## Conversation');
  parts.push('');

  for (const message of data.messages) {
    // Filter based on options
    if (message.role === 'system' && !options.includeSystemMessages) {
      continue;
    }
    if (message.role === 'thought' && !options.includeThoughts) {
      continue;
    }
    if (message.role === 'tool' && !options.includeToolExecutions) {
      continue;
    }

    parts.push(messageToMarkdown(message, options));
    parts.push('---');
    parts.push('');
  }

  return parts.join('\n');
}

/**
 * Converts a conversation to JSON format.
 *
 * @param data - Conversation data
 * @param options - Export options
 * @returns JSON string
 */
export function conversationToJson(data: ConversationData, options: ExportOptions): string {
  // Filter messages based on options
  const filteredMessages = data.messages.filter(message => {
    if (message.role === 'system' && !options.includeSystemMessages) {
      return false;
    }
    if (message.role === 'thought' && !options.includeThoughts) {
      return false;
    }
    if (message.role === 'tool' && !options.includeToolExecutions) {
      return false;
    }
    return true;
  });

  // Build export object
  const exportData: Record<string, unknown> = {
    sessionId: data.sessionId,
    title: data.title,
    exportedAt: new Date().toISOString(),
    messages: filteredMessages.map(msg => ({
      id: msg.id,
      role: msg.role,
      content: msg.content,
      ...(options.includeTimestamps && msg.timestamp ? { timestamp: msg.timestamp } : {}),
      ...(msg.toolName ? { toolName: msg.toolName } : {}),
      ...(msg.toolOutput ? { toolOutput: msg.toolOutput } : {}),
      ...(msg.filePath ? { filePath: msg.filePath } : {}),
    })),
  };

  // Add metadata if enabled
  if (options.includeMetadata) {
    exportData['metadata'] = {
      repositoryUrl: data.repositoryUrl,
      branchName: data.branchName,
      startedAt: data.startedAt,
      endedAt: data.endedAt,
    };
  }

  return JSON.stringify(exportData, null, 2);
}

/**
 * Validates export options.
 *
 * @param options - Options to validate
 * @returns True if options are valid
 */
export function validateExportOptions(options: ExportOptions): boolean {
  // All options are booleans, so just check they exist
  return (
    typeof options.includeSystemMessages === 'boolean' &&
    typeof options.includeTimestamps === 'boolean' &&
    typeof options.includeToolExecutions === 'boolean' &&
    typeof options.includeThoughts === 'boolean' &&
    typeof options.includeMetadata === 'boolean'
  );
}

/**
 * Estimates export size based on conversation and format.
 *
 * @param data - Conversation data
 * @param format - Export format
 * @returns Estimated size in bytes
 */
export function estimateExportSize(data: ConversationData, format: ExportFormat): number {
  // Rough estimation based on message count and format
  const baseSize = data.messages.reduce((sum, msg) => {
    return sum + (msg.content?.length || 0) + (msg.toolOutput?.length || 0) + 100;
  }, 0);

  switch (format) {
    case 'markdown':
      return Math.round(baseSize * 1.2); // Markdown adds some overhead
    case 'json':
      return Math.round(baseSize * 1.5); // JSON structure adds overhead
    case 'pdf':
      return Math.round(baseSize * 2.0); // PDF is typically larger
    default:
      return baseSize;
  }
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Conversation Export functionality.
 *
 * Manages state for exporting conversations:
 * - Format selection (markdown, pdf, json)
 * - Export options (timestamps, system messages, etc.)
 * - Export progress and state
 * - Download handling
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping.
 */
export class ConversationExportVM {
  private config: ConversationExportConfig;

  // State
  private _format: ExportFormat = 'markdown';
  private _options: ExportOptions = { ...DEFAULT_EXPORT_OPTIONS };
  private _state: ExportState = 'idle';
  private _error: string | null = null;
  private _lastResult: ExportResult | null = null;
  private _progress: number = 0;

  /**
   * Creates a new ConversationExportVM instance.
   *
   * @param config - Configuration with callbacks
   */
  constructor(config: ConversationExportConfig = {}) {
    this.config = config;
  }

  // ---------------------------------------------------------------------------
  // Format Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current export format.
   */
  get format(): ExportFormat {
    return this._format;
  }

  /**
   * Sets the export format.
   *
   * @param format - New export format
   */
  setFormat(format: ExportFormat): void {
    if (this._format === format) {
      return;
    }

    this._format = format;

    if (this.config.onFormatChange) {
      this.config.onFormatChange(format);
    }
  }

  /**
   * Whether markdown format is selected.
   */
  get isMarkdownFormat(): boolean {
    return this._format === 'markdown';
  }

  /**
   * Whether PDF format is selected.
   */
  get isPdfFormat(): boolean {
    return this._format === 'pdf';
  }

  /**
   * Whether JSON format is selected.
   */
  get isJsonFormat(): boolean {
    return this._format === 'json';
  }

  /**
   * Gets the MIME type for the current format.
   */
  get mimeType(): string {
    return FORMAT_MIME_TYPES[this._format];
  }

  /**
   * Gets the file extension for the current format.
   */
  get fileExtension(): string {
    return FORMAT_EXTENSIONS[this._format];
  }

  // ---------------------------------------------------------------------------
  // Options Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current export options.
   */
  get options(): ExportOptions {
    return { ...this._options };
  }

  /**
   * Sets export options.
   *
   * @param options - Partial options to update
   */
  setOptions(options: Partial<ExportOptions>): void {
    const newOptions = { ...this._options, ...options };

    if (!validateExportOptions(newOptions)) {
      return;
    }

    this._options = newOptions;

    if (this.config.onOptionsChange) {
      this.config.onOptionsChange(newOptions);
    }
  }

  /**
   * Whether system messages are included.
   */
  get includeSystemMessages(): boolean {
    return this._options.includeSystemMessages;
  }

  /**
   * Sets whether to include system messages.
   */
  setIncludeSystemMessages(include: boolean): void {
    this.setOptions({ includeSystemMessages: include });
  }

  /**
   * Whether timestamps are included.
   */
  get includeTimestamps(): boolean {
    return this._options.includeTimestamps;
  }

  /**
   * Sets whether to include timestamps.
   */
  setIncludeTimestamps(include: boolean): void {
    this.setOptions({ includeTimestamps: include });
  }

  /**
   * Whether tool executions are included.
   */
  get includeToolExecutions(): boolean {
    return this._options.includeToolExecutions;
  }

  /**
   * Sets whether to include tool executions.
   */
  setIncludeToolExecutions(include: boolean): void {
    this.setOptions({ includeToolExecutions: include });
  }

  /**
   * Whether thoughts are included.
   */
  get includeThoughts(): boolean {
    return this._options.includeThoughts;
  }

  /**
   * Sets whether to include thoughts.
   */
  setIncludeThoughts(include: boolean): void {
    this.setOptions({ includeThoughts: include });
  }

  /**
   * Whether metadata is included.
   */
  get includeMetadata(): boolean {
    return this._options.includeMetadata;
  }

  /**
   * Sets whether to include metadata.
   */
  setIncludeMetadata(include: boolean): void {
    this.setOptions({ includeMetadata: include });
  }

  /**
   * Resets options to defaults.
   */
  resetOptions(): void {
    this._options = { ...DEFAULT_EXPORT_OPTIONS };

    if (this.config.onOptionsChange) {
      this.config.onOptionsChange(this._options);
    }
  }

  // ---------------------------------------------------------------------------
  // Export State
  // ---------------------------------------------------------------------------

  /**
   * Gets the current export state.
   */
  get state(): ExportState {
    return this._state;
  }

  /**
   * Whether the exporter is idle.
   */
  get isIdle(): boolean {
    return this._state === 'idle';
  }

  /**
   * Whether an export is in progress.
   */
  get isExporting(): boolean {
    return this._state === 'preparing' || this._state === 'exporting';
  }

  /**
   * Whether download is in progress.
   */
  get isDownloading(): boolean {
    return this._state === 'downloading';
  }

  /**
   * Whether export completed successfully.
   */
  get isCompleted(): boolean {
    return this._state === 'completed';
  }

  /**
   * Whether export is busy (any non-idle state except error/completed).
   */
  get isBusy(): boolean {
    return (
      this._state === 'preparing' || this._state === 'exporting' || this._state === 'downloading'
    );
  }

  /**
   * Whether there is an error.
   */
  get hasError(): boolean {
    return this._state === 'error';
  }

  /**
   * Gets the error message.
   */
  get error(): string | null {
    return this._error;
  }

  /**
   * Gets the export progress (0-100).
   */
  get progress(): number {
    return this._progress;
  }

  /**
   * Gets the last export result.
   */
  get lastResult(): ExportResult | null {
    return this._lastResult;
  }

  // ---------------------------------------------------------------------------
  // Export Operations
  // ---------------------------------------------------------------------------

  /**
   * Exports a conversation in the selected format.
   *
   * @param data - Conversation data to export
   * @returns Export result or null if export failed
   */
  async exportConversation(data: ConversationData): Promise<ExportResult | null> {
    if (this.isBusy) {
      return null;
    }

    this._state = 'preparing';
    this._error = null;
    this._progress = 0;

    if (this.config.onExportStart) {
      this.config.onExportStart();
    }

    try {
      this._progress = 10;
      this._state = 'exporting';

      // Generate content based on format
      let content: string;
      let blob: Blob;

      switch (this._format) {
        case 'markdown':
          content = conversationToMarkdown(data, this._options);
          blob = new Blob([content], { type: this.mimeType });
          break;

        case 'json':
          content = conversationToJson(data, this._options);
          blob = new Blob([content], { type: this.mimeType });
          break;

        case 'pdf':
          // PDF generation would require additional library
          // For now, generate a placeholder or use markdown
          content = conversationToMarkdown(data, this._options);
          blob = new Blob([content], { type: 'text/markdown' });
          // In a real implementation, you would use a PDF library here
          break;

        default:
          throw new Error(`Unsupported format: ${this._format}`);
      }

      this._progress = 90;

      // Create result
      const filename = `${generateFilename(data.title, data.sessionId)}.${this.fileExtension}`;
      const result: ExportResult = {
        blob,
        filename,
        mimeType: this.mimeType,
        size: blob.size,
      };

      this._lastResult = result;
      this._progress = 100;
      this._state = 'completed';

      if (this.config.onExportComplete) {
        this.config.onExportComplete(result);
      }

      return result;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : 'Export failed';
      this._error = errorMessage;
      this._state = 'error';

      if (this.config.onExportError) {
        this.config.onExportError(errorMessage);
      }

      return null;
    }
  }

  /**
   * Downloads the last export result.
   *
   * @returns True if download was initiated
   */
  downloadLastResult(): boolean {
    if (!this._lastResult) {
      return false;
    }

    this._state = 'downloading';

    if (this.config.onDownload) {
      this.config.onDownload(this._lastResult.blob, this._lastResult.filename);
    } else {
      // Default download behavior using browser APIs
      this.triggerBrowserDownload(this._lastResult.blob, this._lastResult.filename);
    }

    this._state = 'completed';
    return true;
  }

  /**
   * Exports and immediately downloads.
   *
   * @param data - Conversation data to export
   * @returns True if export and download succeeded
   */
  async exportAndDownload(data: ConversationData): Promise<boolean> {
    const result = await this.exportConversation(data);
    if (!result) {
      return false;
    }

    return this.downloadLastResult();
  }

  /**
   * Resets the export state to idle.
   */
  reset(): void {
    this._state = 'idle';
    this._error = null;
    this._progress = 0;
  }

  /**
   * Clears the last result and resets state.
   */
  clear(): void {
    this.reset();
    this._lastResult = null;
  }

  // ---------------------------------------------------------------------------
  // Utilities
  // ---------------------------------------------------------------------------

  /**
   * Estimates the size of an export.
   *
   * @param data - Conversation data
   * @returns Estimated size in bytes
   */
  estimateSize(data: ConversationData): number {
    return estimateExportSize(data, this._format);
  }

  /**
   * Gets a human-readable size estimate.
   *
   * @param data - Conversation data
   * @returns Size string (e.g., "15 KB")
   */
  getReadableSize(data: ConversationData): string {
    const bytes = this.estimateSize(data);

    if (bytes < 1024) {
      return `${bytes} B`;
    } else if (bytes < 1024 * 1024) {
      return `${(bytes / 1024).toFixed(1)} KB`;
    } else {
      return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    }
  }

  /**
   * Gets a summary of the current state.
   */
  get summary(): string {
    const parts: string[] = [`format: ${this._format}`, `state: ${this._state}`];

    if (this._progress > 0) {
      parts.push(`progress: ${this._progress}%`);
    }

    if (this._error) {
      parts.push(`error: ${this._error}`);
    }

    if (this._lastResult) {
      parts.push(`lastSize: ${this._lastResult.size}B`);
    }

    return parts.join(' | ');
  }

  // ---------------------------------------------------------------------------
  // Private Helpers
  // ---------------------------------------------------------------------------

  /**
   * Triggers a browser download for a blob.
   *
   * @param blob - The blob to download
   * @param filename - The filename to use
   */
  private triggerBrowserDownload(blob: Blob, filename: string): void {
    // Check if we're in a browser environment
    if (typeof window === 'undefined' || typeof document === 'undefined') {
      return;
    }

    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    link.style.display = 'none';

    document.body.appendChild(link);
    link.click();
    document.body.removeChild(link);

    // Clean up the object URL after a short delay
    setTimeout(() => URL.revokeObjectURL(url), 100);
  }
}
