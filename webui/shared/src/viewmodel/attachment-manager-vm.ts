/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M19: Attachment Manager ViewModel
 *
 * Pure presentation ViewModel for managing file attachments in chat messages.
 * Supports drag-and-drop, image paste, screenshot capture, and batch selection.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no async operations
 * for core state management. Async operations (file reading, image processing)
 * are delegated to callbacks. Can be tested entirely without browser or TestClock.
 *
 * **Usage**:
 * ```typescript
 * const attachmentManager = new AttachmentManagerVM({
 *   maxTotalSizeBytes: 10 * 1024 * 1024, // 10MB limit
 *   maxAttachmentCount: 10,
 *   allowedTypes: ['image/png', 'image/jpeg', 'text/plain'],
 *   onAttachmentsChange: (attachments) => updateChatContext(attachments),
 *   onLoadPreview: async (file) => await generatePreview(file),
 * });
 *
 * attachmentManager.addAttachment({ name: 'screenshot.png', ... });
 * attachmentManager.setDragActive(true); // User dragging over drop zone
 * attachmentManager.removeAttachment('attachment-id');
 * ```
 */

/**
 * Supported attachment types.
 */
export type AttachmentType = 'image' | 'text' | 'code' | 'pdf' | 'other';

/**
 * Represents an attachment in the manager.
 */
export interface Attachment {
  /** Unique attachment identifier */
  id: string;
  /** Original file name */
  name: string;
  /** MIME type of the attachment */
  mimeType: string;
  /** Size in bytes */
  sizeBytes: number;
  /** Attachment type category */
  type: AttachmentType;
  /** Preview data URL (for images) or text preview (for text files) */
  preview: string | null;
  /** Whether preview is still loading */
  previewLoading: boolean;
  /** Error message if preview failed to load */
  previewError: string | null;
  /** Timestamp when attachment was added */
  addedAt: Date;
  /** Original File object (for upload), or undefined if created from data URL */
  file: File | undefined;
  /** Whether this attachment is selected (for batch operations) */
  selected: boolean;
}

/**
 * Configuration for the attachment manager.
 */
export interface AttachmentManagerConfig {
  /** Maximum total size of all attachments in bytes */
  maxTotalSizeBytes: number;
  /** Maximum number of attachments allowed */
  maxAttachmentCount: number;
  /** List of allowed MIME types (empty = all allowed) */
  allowedTypes: string[];
  /** Callback when attachments change */
  onAttachmentsChange: (attachments: Attachment[]) => void;
  /** Callback to generate preview for an attachment */
  onLoadPreview?: (file: File) => Promise<string>;
  /** Token estimation factor (bytes per token) for text attachments */
  tokenEstimationFactor?: number;
  /** Maximum token budget (for warnings) */
  maxTokenBudget?: number;
}

/**
 * Result of attempting to add an attachment.
 */
export interface AddAttachmentResult {
  /** Whether the attachment was added successfully */
  success: boolean;
  /** The added attachment (if successful) */
  attachment: Attachment | null;
  /** Error message (if failed) */
  error: string | null;
  /** Warning message (if added but with warnings) */
  warning: string | null;
}

/**
 * Size warning information.
 */
export interface SizeWarning {
  /** Whether any size limit is being approached or exceeded */
  hasWarning: boolean;
  /** Whether the total size limit is exceeded */
  totalSizeExceeded: boolean;
  /** Whether the attachment count limit is exceeded */
  countExceeded: boolean;
  /** Percentage of total size limit used */
  totalSizePercentage: number;
  /** Percentage of attachment count limit used */
  countPercentage: number;
  /** Human-readable warning message */
  message: string | null;
}

/**
 * ViewModel for Attachment Manager.
 *
 * Manages state for file attachments in chat:
 * - Drag-and-drop state
 * - Attachment list with previews
 * - Size and count limit validation
 * - Batch selection mode
 * - Image paste support
 * - Screenshot capture state
 */
export class AttachmentManagerVM {
  private config: AttachmentManagerConfig;
  private _attachments: Map<string, Attachment> = new Map();
  private _dragActive: boolean = false;
  private _batchSelectMode: boolean = false;
  private _screenshotCaptureActive: boolean = false;
  private readonly tokenEstimationFactor: number;
  private readonly _maxTokenBudget: number | null;

  /**
   * Creates a new AttachmentManagerVM instance.
   *
   * @param config - Configuration with limits and callbacks
   */
  constructor(config: AttachmentManagerConfig) {
    this.config = config;
    this.tokenEstimationFactor = config.tokenEstimationFactor ?? 4;
    this._maxTokenBudget = config.maxTokenBudget ?? null;
  }

  // =========================================================================
  // Drag-Drop State (PRD Line 327)
  // =========================================================================

  /**
   * Gets whether drag-drop is currently active (user dragging over drop zone).
   */
  get dragActive(): boolean {
    return this._dragActive;
  }

  /**
   * Sets the drag-active state.
   *
   * @param active - Whether drag is active
   */
  setDragActive(active: boolean): void {
    this._dragActive = active;
  }

  // =========================================================================
  // Batch Select Mode (PRD Line 329)
  // =========================================================================

  /**
   * Gets whether batch selection mode is enabled.
   */
  get batchSelectMode(): boolean {
    return this._batchSelectMode;
  }

  /**
   * Enables or disables batch selection mode.
   *
   * @param enabled - Whether to enable batch selection
   */
  setBatchSelectMode(enabled: boolean): void {
    this._batchSelectMode = enabled;
    if (!enabled) {
      // Clear all selections when exiting batch mode
      for (const attachment of this._attachments.values()) {
        attachment.selected = false;
      }
    }
  }

  /**
   * Toggles selection state for an attachment.
   *
   * @param attachmentId - ID of attachment to toggle
   */
  toggleSelection(attachmentId: string): void {
    const attachment = this._attachments.get(attachmentId);
    if (attachment) {
      attachment.selected = !attachment.selected;
    }
  }

  /**
   * Selects all attachments.
   */
  selectAll(): void {
    for (const attachment of this._attachments.values()) {
      attachment.selected = true;
    }
  }

  /**
   * Deselects all attachments.
   */
  deselectAll(): void {
    for (const attachment of this._attachments.values()) {
      attachment.selected = false;
    }
  }

  /**
   * Gets array of selected attachment IDs.
   */
  get selectedAttachmentIds(): string[] {
    return Array.from(this._attachments.values())
      .filter(a => a.selected)
      .map(a => a.id);
  }

  /**
   * Gets count of selected attachments.
   */
  get selectedCount(): number {
    return Array.from(this._attachments.values()).filter(a => a.selected).length;
  }

  /**
   * Removes all selected attachments.
   */
  removeSelected(): void {
    const toRemove = this.selectedAttachmentIds;
    for (const id of toRemove) {
      this._attachments.delete(id);
    }
    if (toRemove.length > 0) {
      this.notifyChange();
    }
  }

  // =========================================================================
  // Screenshot Capture (PRD Line 330)
  // =========================================================================

  /**
   * Gets whether screenshot capture mode is active.
   */
  get screenshotCaptureActive(): boolean {
    return this._screenshotCaptureActive;
  }

  /**
   * Starts screenshot capture mode.
   */
  startScreenshotCapture(): void {
    this._screenshotCaptureActive = true;
  }

  /**
   * Cancels screenshot capture mode.
   */
  cancelScreenshotCapture(): void {
    this._screenshotCaptureActive = false;
  }

  /**
   * Completes screenshot capture with the captured image.
   *
   * @param imageData - Base64 or data URL of captured screenshot
   * @param width - Image width in pixels
   * @param height - Image height in pixels
   * @returns Result of adding the screenshot
   */
  completeScreenshotCapture(
    imageData: string,
    _width: number,
    _height: number,
  ): AddAttachmentResult {
    this._screenshotCaptureActive = false;

    // Estimate size from base64 data
    const base64Data = imageData.includes(',') ? imageData.split(',')[1] : imageData;
    const sizeBytes = Math.ceil((base64Data?.length ?? 0) * 0.75);

    const attachment = this.createAttachment({
      name: `screenshot_${Date.now()}.png`,
      mimeType: 'image/png',
      sizeBytes,
      preview: imageData,
    });

    return this.addAttachmentInternal(attachment, true);
  }

  // =========================================================================
  // Attachment Management (PRD Lines 326-328)
  // =========================================================================

  /**
   * Gets array of all attachments.
   */
  get attachments(): Attachment[] {
    return Array.from(this._attachments.values()).sort(
      (a, b) => a.addedAt.getTime() - b.addedAt.getTime(),
    );
  }

  /**
   * Gets count of attachments.
   */
  get attachmentCount(): number {
    return this._attachments.size;
  }

  /**
   * Gets total size of all attachments in bytes.
   */
  get totalSizeBytes(): number {
    let total = 0;
    for (const attachment of this._attachments.values()) {
      total += attachment.sizeBytes;
    }
    return total;
  }

  /**
   * Gets an attachment by ID.
   *
   * @param id - Attachment ID
   * @returns Attachment, or undefined if not found
   */
  getAttachment(id: string): Attachment | undefined {
    return this._attachments.get(id);
  }

  /**
   * Adds a file as an attachment.
   *
   * @param file - File to add
   * @returns Result of the add operation
   */
  async addFile(file: File): Promise<AddAttachmentResult> {
    // Check if type is allowed
    if (this.config.allowedTypes.length > 0 && !this.config.allowedTypes.includes(file.type)) {
      return {
        success: false,
        attachment: null,
        error: `File type "${file.type}" is not allowed`,
        warning: null,
      };
    }

    const attachment = this.createAttachment({
      name: file.name,
      mimeType: file.type,
      sizeBytes: file.size,
      file,
    });

    const result = this.addAttachmentInternal(attachment, false);

    // Load preview asynchronously
    if (result.success && result.attachment && this.config.onLoadPreview) {
      this.loadPreview(result.attachment.id, file);
    }

    return result;
  }

  /**
   * Adds multiple files as attachments.
   *
   * @param files - Files to add
   * @returns Results for each file
   */
  async addFiles(files: File[]): Promise<AddAttachmentResult[]> {
    const results: AddAttachmentResult[] = [];
    for (const file of files) {
      results.push(await this.addFile(file));
    }
    return results;
  }

  /**
   * Adds an image from paste event.
   *
   * @param imageData - Image data URL (e.g., from clipboard)
   * @param mimeType - MIME type of the image
   * @returns Result of the add operation
   */
  addPastedImage(imageData: string, mimeType: string = 'image/png'): AddAttachmentResult {
    // Check if type is allowed
    if (this.config.allowedTypes.length > 0 && !this.config.allowedTypes.includes(mimeType)) {
      return {
        success: false,
        attachment: null,
        error: `Image type "${mimeType}" is not allowed`,
        warning: null,
      };
    }

    // Estimate size from base64 data
    const base64Data = imageData.includes(',') ? imageData.split(',')[1] : imageData;
    const sizeBytes = Math.ceil((base64Data?.length ?? 0) * 0.75);

    const attachment = this.createAttachment({
      name: `pasted_image_${Date.now()}.${mimeType.split('/')[1] ?? 'png'}`,
      mimeType,
      sizeBytes,
      preview: imageData,
    });

    return this.addAttachmentInternal(attachment, true);
  }

  /**
   * Removes an attachment.
   *
   * @param id - Attachment ID to remove
   * @returns True if removed, false if not found
   */
  removeAttachment(id: string): boolean {
    const removed = this._attachments.delete(id);
    if (removed) {
      this.notifyChange();
    }
    return removed;
  }

  /**
   * Clears all attachments.
   */
  clearAttachments(): void {
    this._attachments.clear();
    this.notifyChange();
  }

  // =========================================================================
  // Size Warning (PRD Line 328)
  // =========================================================================

  /**
   * Gets size warning information.
   */
  get sizeWarning(): SizeWarning {
    const totalSizePercentage = (this.totalSizeBytes / this.config.maxTotalSizeBytes) * 100;
    const countPercentage = (this.attachmentCount / this.config.maxAttachmentCount) * 100;
    const totalSizeExceeded = this.totalSizeBytes > this.config.maxTotalSizeBytes;
    const countExceeded = this.attachmentCount > this.config.maxAttachmentCount;

    const hasWarning = totalSizePercentage >= 80 || countPercentage >= 80;

    let message: string | null = null;
    if (totalSizeExceeded) {
      message = `Total size exceeds limit (${this.formatBytes(this.totalSizeBytes)} / ${this.formatBytes(this.config.maxTotalSizeBytes)})`;
    } else if (countExceeded) {
      message = `Attachment count exceeds limit (${this.attachmentCount} / ${this.config.maxAttachmentCount})`;
    } else if (totalSizePercentage >= 80) {
      message = `Approaching size limit (${Math.round(totalSizePercentage)}% used)`;
    } else if (countPercentage >= 80) {
      message = `Approaching attachment limit (${Math.round(countPercentage)}% used)`;
    }

    return {
      hasWarning,
      totalSizeExceeded,
      countExceeded,
      totalSizePercentage,
      countPercentage,
      message,
    };
  }

  /**
   * Checks if adding a file of the given size would exceed limits.
   *
   * @param sizeBytes - Size of file to add
   * @returns Object indicating which limits would be exceeded
   */
  wouldExceedLimits(sizeBytes: number): { size: boolean; count: boolean } {
    return {
      size: this.totalSizeBytes + sizeBytes > this.config.maxTotalSizeBytes,
      count: this.attachmentCount + 1 > this.config.maxAttachmentCount,
    };
  }

  // =========================================================================
  // Token Estimation (for text attachments)
  // =========================================================================

  /**
   * Gets estimated token count for all text attachments.
   */
  get estimatedTokens(): number {
    let total = 0;
    for (const attachment of this._attachments.values()) {
      if (attachment.type === 'text' || attachment.type === 'code') {
        total += Math.floor(attachment.sizeBytes / this.tokenEstimationFactor);
      }
    }
    return total;
  }

  /**
   * Gets whether token budget would be exceeded.
   */
  get tokenBudgetExceeded(): boolean {
    if (this._maxTokenBudget === null) {
      return false;
    }
    return this.estimatedTokens > this._maxTokenBudget;
  }

  // =========================================================================
  // Private Helpers
  // =========================================================================

  /**
   * Creates an attachment object with a unique ID.
   */
  private createAttachment(params: {
    name: string;
    mimeType: string;
    sizeBytes: number;
    preview?: string;
    file?: File;
  }): Attachment {
    return {
      id: `attachment_${Date.now()}_${Math.random().toString(36).slice(2, 9)}`,
      name: params.name,
      mimeType: params.mimeType,
      sizeBytes: params.sizeBytes,
      type: this.getAttachmentType(params.mimeType),
      preview: params.preview ?? null,
      previewLoading: params.preview === undefined,
      previewError: null,
      addedAt: new Date(),
      file: params.file,
      selected: false,
    };
  }

  /**
   * Adds an attachment with validation.
   */
  private addAttachmentInternal(
    attachment: Attachment,
    previewAlreadyLoaded: boolean,
  ): AddAttachmentResult {
    // Check count limit
    if (this.attachmentCount >= this.config.maxAttachmentCount) {
      return {
        success: false,
        attachment: null,
        error: `Maximum attachment count (${this.config.maxAttachmentCount}) reached`,
        warning: null,
      };
    }

    // Check size limit
    if (this.totalSizeBytes + attachment.sizeBytes > this.config.maxTotalSizeBytes) {
      return {
        success: false,
        attachment: null,
        error: `Adding this file would exceed the size limit (${this.formatBytes(this.config.maxTotalSizeBytes)})`,
        warning: null,
      };
    }

    // Update preview loading state
    if (previewAlreadyLoaded) {
      attachment.previewLoading = false;
    }

    // Add attachment
    this._attachments.set(attachment.id, attachment);
    this.notifyChange();

    // Check for warnings
    const warning = this.sizeWarning;
    return {
      success: true,
      attachment,
      error: null,
      warning: warning.hasWarning ? warning.message : null,
    };
  }

  /**
   * Loads preview for an attachment asynchronously.
   */
  private async loadPreview(attachmentId: string, file: File): Promise<void> {
    const attachment = this._attachments.get(attachmentId);
    if (!attachment || !this.config.onLoadPreview) {
      return;
    }

    try {
      const preview = await this.config.onLoadPreview(file);
      attachment.preview = preview;
      attachment.previewLoading = false;
      attachment.previewError = null;
    } catch (error) {
      attachment.previewLoading = false;
      attachment.previewError = error instanceof Error ? error.message : 'Failed to load preview';
    }
  }

  /**
   * Determines attachment type from MIME type.
   */
  private getAttachmentType(mimeType: string): AttachmentType {
    if (mimeType.startsWith('image/')) {
      return 'image';
    }
    if (mimeType === 'application/pdf') {
      return 'pdf';
    }
    if (
      mimeType.startsWith('text/') ||
      mimeType === 'application/json' ||
      mimeType === 'application/xml'
    ) {
      // Check if it's code
      const codeTypes = [
        'text/javascript',
        'text/typescript',
        'text/x-python',
        'text/x-java',
        'text/x-c',
        'text/x-cpp',
        'text/x-go',
        'text/x-rust',
        'application/json',
        'application/xml',
      ];
      if (codeTypes.includes(mimeType)) {
        return 'code';
      }
      return 'text';
    }
    return 'other';
  }

  /**
   * Formats bytes into human-readable string.
   */
  private formatBytes(bytes: number): string {
    if (bytes === 0) return '0 B';
    const k = 1024;
    const sizes = ['B', 'KB', 'MB', 'GB'];
    const i = Math.floor(Math.log(bytes) / Math.log(k));
    return `${parseFloat((bytes / Math.pow(k, i)).toFixed(1))} ${sizes[i]}`;
  }

  /**
   * Notifies callback of attachment changes.
   */
  private notifyChange(): void {
    this.config.onAttachmentsChange(this.attachments);
  }
}
