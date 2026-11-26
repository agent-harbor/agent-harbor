/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M19: Attachment Manager ViewModel Tests
 *
 * Comprehensive test suite for attachment manager functionality covering:
 * - Drag-and-drop state (PRD line 327)
 * - Attachment management (PRD line 326)
 * - Size/token warnings (PRD line 328)
 * - Batch selection mode (PRD line 329)
 * - Screenshot capture (PRD line 330)
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  AttachmentManagerVM,
  type AttachmentManagerConfig,
} from '@agent-harbor/webui-shared/viewmodel/attachment-manager-vm';

/**
 * Helper to create a test configuration
 */
function createTestConfig(overrides?: Partial<AttachmentManagerConfig>): AttachmentManagerConfig {
  return {
    maxTotalSizeBytes: 10 * 1024 * 1024, // 10MB
    maxAttachmentCount: 10,
    allowedTypes: [],
    onAttachmentsChange: () => {},
    tokenEstimationFactor: 4,
    ...overrides,
  };
}

/**
 * Helper to create a mock File object
 */
function createMockFile(name: string, size: number, type: string): File {
  const blob = new Blob(['x'.repeat(size)], { type });
  return new File([blob], name, { type });
}

describe('M19: Attachment Manager ViewModel Tests', () => {
  // =========================================================================
  // Drag-Drop State (PRD Line 327)
  // =========================================================================

  describe('Drag-Drop State', () => {
    it('test_drag_active_initial_false: verifies drag state is false initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Assert
      expect(vm.dragActive).toBe(false);
    });

    it('test_drag_active_set_true: verifies drag state can be set to true', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Act
      vm.setDragActive(true);

      // Assert
      expect(vm.dragActive).toBe(true);
    });

    it('test_drag_active_set_false: verifies drag state can be set back to false', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      vm.setDragActive(true);

      // Act
      vm.setDragActive(false);

      // Assert
      expect(vm.dragActive).toBe(false);
    });
  });

  // =========================================================================
  // Batch Select Mode (PRD Line 329)
  // =========================================================================

  describe('Batch Selection Mode', () => {
    it('test_batch_mode_initial_false: verifies batch mode is disabled initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Assert
      expect(vm.batchSelectMode).toBe(false);
    });

    it('test_batch_mode_enable: verifies batch mode can be enabled', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Act
      vm.setBatchSelectMode(true);

      // Assert
      expect(vm.batchSelectMode).toBe(true);
    });

    it('test_batch_mode_disable_clears_selections: verifies disabling batch mode clears selections', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test1.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test2.txt', 100, 'text/plain'));
      vm.setBatchSelectMode(true);
      vm.selectAll();
      expect(vm.selectedCount).toBe(2);

      // Act
      vm.setBatchSelectMode(false);

      // Assert
      expect(vm.selectedCount).toBe(0);
    });

    it('test_toggle_selection: verifies toggling selection on attachment', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));
      const attachment = vm.attachments[0]!;
      expect(attachment.selected).toBe(false);

      // Act
      vm.toggleSelection(attachment.id);

      // Assert
      expect(vm.getAttachment(attachment.id)?.selected).toBe(true);

      // Act: Toggle again
      vm.toggleSelection(attachment.id);

      // Assert
      expect(vm.getAttachment(attachment.id)?.selected).toBe(false);
    });

    it('test_select_all: verifies selecting all attachments', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test1.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test2.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test3.txt', 100, 'text/plain'));

      // Act
      vm.selectAll();

      // Assert
      expect(vm.selectedCount).toBe(3);
      expect(vm.selectedAttachmentIds).toHaveLength(3);
    });

    it('test_deselect_all: verifies deselecting all attachments', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test1.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test2.txt', 100, 'text/plain'));
      vm.selectAll();
      expect(vm.selectedCount).toBe(2);

      // Act
      vm.deselectAll();

      // Assert
      expect(vm.selectedCount).toBe(0);
    });

    it('test_remove_selected: verifies removing selected attachments', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test1.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test2.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test3.txt', 100, 'text/plain'));
      const attachmentToKeep = vm.attachments[2]!;
      vm.toggleSelection(vm.attachments[0]!.id);
      vm.toggleSelection(vm.attachments[1]!.id);

      // Act
      vm.removeSelected();

      // Assert
      expect(vm.attachmentCount).toBe(1);
      expect(vm.getAttachment(attachmentToKeep.id)).toBeDefined();
    });
  });

  // =========================================================================
  // Screenshot Capture (PRD Line 330)
  // =========================================================================

  describe('Screenshot Capture', () => {
    it('test_screenshot_initial_inactive: verifies screenshot capture is inactive initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Assert
      expect(vm.screenshotCaptureActive).toBe(false);
    });

    it('test_screenshot_start: verifies starting screenshot capture', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Act
      vm.startScreenshotCapture();

      // Assert
      expect(vm.screenshotCaptureActive).toBe(true);
    });

    it('test_screenshot_cancel: verifies canceling screenshot capture', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      vm.startScreenshotCapture();

      // Act
      vm.cancelScreenshotCapture();

      // Assert
      expect(vm.screenshotCaptureActive).toBe(false);
    });

    it('test_screenshot_complete: verifies completing screenshot capture adds attachment', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      vm.startScreenshotCapture();
      const imageData =
        'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

      // Act
      const result = vm.completeScreenshotCapture(imageData, 1920, 1080);

      // Assert
      expect(result.success).toBe(true);
      expect(vm.screenshotCaptureActive).toBe(false);
      expect(vm.attachmentCount).toBe(1);
      expect(vm.attachments[0]?.type).toBe('image');
      expect(vm.attachments[0]?.preview).toBe(imageData);
    });
  });

  // =========================================================================
  // Attachment Management (PRD Line 326)
  // =========================================================================

  describe('Attachment Management', () => {
    it('test_attachments_initial_empty: verifies attachments list is empty initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Assert
      expect(vm.attachments).toEqual([]);
      expect(vm.attachmentCount).toBe(0);
      expect(vm.totalSizeBytes).toBe(0);
    });

    it('test_add_file: verifies adding a file attachment', async () => {
      // Arrange
      const onChange = vi.fn();
      const config = createTestConfig({ onAttachmentsChange: onChange });
      const vm = new AttachmentManagerVM(config);
      const file = createMockFile('test.txt', 1000, 'text/plain');

      // Act
      const result = await vm.addFile(file);

      // Assert
      expect(result.success).toBe(true);
      expect(result.error).toBe(null);
      expect(vm.attachmentCount).toBe(1);
      expect(vm.attachments[0]?.name).toBe('test.txt');
      expect(vm.attachments[0]?.sizeBytes).toBe(1000);
      expect(vm.attachments[0]?.type).toBe('text');
      expect(onChange).toHaveBeenCalled();
    });

    it('test_add_multiple_files: verifies adding multiple file attachments', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      const files = [
        createMockFile('test1.txt', 500, 'text/plain'),
        createMockFile('test2.txt', 500, 'text/plain'),
        createMockFile('test3.txt', 500, 'text/plain'),
      ];

      // Act
      const results = await vm.addFiles(files);

      // Assert
      expect(results.every(r => r.success)).toBe(true);
      expect(vm.attachmentCount).toBe(3);
      expect(vm.totalSizeBytes).toBe(1500);
    });

    it('test_add_pasted_image: verifies adding a pasted image', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      const imageData =
        'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

      // Act
      const result = vm.addPastedImage(imageData, 'image/png');

      // Assert
      expect(result.success).toBe(true);
      expect(vm.attachmentCount).toBe(1);
      expect(vm.attachments[0]?.type).toBe('image');
      expect(vm.attachments[0]?.preview).toBe(imageData);
    });

    it('test_remove_attachment: verifies removing an attachment', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));
      const id = vm.attachments[0]!.id;

      // Act
      const removed = vm.removeAttachment(id);

      // Assert
      expect(removed).toBe(true);
      expect(vm.attachmentCount).toBe(0);
    });

    it('test_remove_nonexistent_attachment: verifies removing nonexistent attachment returns false', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Act
      const removed = vm.removeAttachment('nonexistent-id');

      // Assert
      expect(removed).toBe(false);
    });

    it('test_clear_attachments: verifies clearing all attachments', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test1.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test2.txt', 100, 'text/plain'));
      expect(vm.attachmentCount).toBe(2);

      // Act
      vm.clearAttachments();

      // Assert
      expect(vm.attachmentCount).toBe(0);
      expect(vm.attachments).toEqual([]);
    });

    it('test_get_attachment_by_id: verifies getting attachment by ID', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));
      const id = vm.attachments[0]!.id;

      // Act
      const attachment = vm.getAttachment(id);

      // Assert
      expect(attachment).toBeDefined();
      expect(attachment?.name).toBe('test.txt');
    });

    it('test_attachment_type_detection: verifies attachment type detection', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);

      // Act & Assert: Image
      await vm.addFile(createMockFile('image.png', 100, 'image/png'));
      expect(vm.attachments[0]?.type).toBe('image');

      // Act & Assert: PDF
      vm.clearAttachments();
      await vm.addFile(createMockFile('doc.pdf', 100, 'application/pdf'));
      expect(vm.attachments[0]?.type).toBe('pdf');

      // Act & Assert: Code
      vm.clearAttachments();
      await vm.addFile(createMockFile('code.js', 100, 'text/javascript'));
      expect(vm.attachments[0]?.type).toBe('code');

      // Act & Assert: Text
      vm.clearAttachments();
      await vm.addFile(createMockFile('readme.txt', 100, 'text/plain'));
      expect(vm.attachments[0]?.type).toBe('text');
    });
  });

  // =========================================================================
  // Size Warning (PRD Line 328)
  // =========================================================================

  describe('Size and Count Limits', () => {
    it('test_size_limit_exceeded: verifies size limit enforcement', async () => {
      // Arrange
      const config = createTestConfig({
        maxTotalSizeBytes: 1000, // 1KB limit
      });
      const vm = new AttachmentManagerVM(config);

      // Act: Try to add file exceeding limit
      const result = await vm.addFile(createMockFile('large.txt', 2000, 'text/plain'));

      // Assert
      expect(result.success).toBe(false);
      expect(result.error).toContain('exceed');
    });

    it('test_count_limit_exceeded: verifies count limit enforcement', async () => {
      // Arrange
      const config = createTestConfig({
        maxAttachmentCount: 2,
      });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test1.txt', 100, 'text/plain'));
      await vm.addFile(createMockFile('test2.txt', 100, 'text/plain'));

      // Act: Try to add third file
      const result = await vm.addFile(createMockFile('test3.txt', 100, 'text/plain'));

      // Assert
      expect(result.success).toBe(false);
      expect(result.error).toContain('count');
    });

    it('test_size_warning_approaching: verifies warning when approaching size limit', async () => {
      // Arrange
      const config = createTestConfig({
        maxTotalSizeBytes: 1000,
      });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 850, 'text/plain')); // 85% of limit

      // Assert
      const warning = vm.sizeWarning;
      expect(warning.hasWarning).toBe(true);
      expect(warning.totalSizeExceeded).toBe(false);
      expect(warning.message).toContain('Approaching');
    });

    it('test_size_warning_count_approaching: verifies warning when approaching count limit', async () => {
      // Arrange
      const config = createTestConfig({
        maxAttachmentCount: 5,
      });
      const vm = new AttachmentManagerVM(config);
      for (let i = 0; i < 4; i++) {
        await vm.addFile(createMockFile(`test${i}.txt`, 100, 'text/plain'));
      }

      // Assert: 4/5 = 80%
      const warning = vm.sizeWarning;
      expect(warning.hasWarning).toBe(true);
      expect(warning.countPercentage).toBe(80);
    });

    it('test_size_warning_none: verifies no warning when under limits', async () => {
      // Arrange
      const config = createTestConfig({
        maxTotalSizeBytes: 10000,
        maxAttachmentCount: 10,
      });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));

      // Assert
      const warning = vm.sizeWarning;
      expect(warning.hasWarning).toBe(false);
      expect(warning.message).toBe(null);
    });

    it('test_would_exceed_limits: verifies limit check before adding', () => {
      // Arrange
      const config = createTestConfig({
        maxTotalSizeBytes: 1000,
        maxAttachmentCount: 2,
      });
      const vm = new AttachmentManagerVM(config);

      // Assert: Initially under limits
      expect(vm.wouldExceedLimits(500).size).toBe(false);
      expect(vm.wouldExceedLimits(500).count).toBe(false);

      // Assert: Would exceed size
      expect(vm.wouldExceedLimits(2000).size).toBe(true);
    });

    it('test_type_restriction: verifies type restriction enforcement', async () => {
      // Arrange
      const config = createTestConfig({
        allowedTypes: ['image/png', 'image/jpeg'],
      });
      const vm = new AttachmentManagerVM(config);

      // Act: Try to add disallowed type
      const result = await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));

      // Assert
      expect(result.success).toBe(false);
      expect(result.error).toContain('not allowed');
    });

    it('test_type_allowed: verifies allowed type is accepted', async () => {
      // Arrange
      const config = createTestConfig({
        allowedTypes: ['image/png', 'text/plain'],
      });
      const vm = new AttachmentManagerVM(config);

      // Act
      const result = await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));

      // Assert
      expect(result.success).toBe(true);
    });

    it('test_no_type_restriction: verifies all types allowed when empty', async () => {
      // Arrange
      const config = createTestConfig({
        allowedTypes: [],
      });
      const vm = new AttachmentManagerVM(config);

      // Act
      const result = await vm.addFile(createMockFile('test.xyz', 100, 'application/x-custom'));

      // Assert
      expect(result.success).toBe(true);
    });
  });

  // =========================================================================
  // Token Estimation
  // =========================================================================

  describe('Token Estimation', () => {
    it('test_estimated_tokens_text: verifies token estimation for text files', async () => {
      // Arrange
      const config = createTestConfig({
        tokenEstimationFactor: 4, // 4 bytes per token
      });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 400, 'text/plain'));

      // Assert: 400 / 4 = 100 tokens
      expect(vm.estimatedTokens).toBe(100);
    });

    it('test_estimated_tokens_images_not_counted: verifies images not counted for tokens', async () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('image.png', 10000, 'image/png'));

      // Assert: Images don't contribute to token count
      expect(vm.estimatedTokens).toBe(0);
    });

    it('test_token_budget_exceeded: verifies token budget exceeded detection', async () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 100,
        tokenEstimationFactor: 4,
      });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 500, 'text/plain')); // 125 tokens

      // Assert
      expect(vm.tokenBudgetExceeded).toBe(true);
    });

    it('test_token_budget_not_exceeded: verifies token budget not exceeded', async () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 200,
        tokenEstimationFactor: 4,
      });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 400, 'text/plain')); // 100 tokens

      // Assert
      expect(vm.tokenBudgetExceeded).toBe(false);
    });
  });

  // =========================================================================
  // Preview Loading
  // =========================================================================

  describe('Preview Loading', () => {
    it('test_preview_loading_callback: verifies preview loading via callback', async () => {
      // Arrange
      const loadPreview = vi.fn().mockResolvedValue('data:image/png;base64,abc123');
      const config = createTestConfig({
        onLoadPreview: loadPreview,
      });
      const vm = new AttachmentManagerVM(config);
      const file = createMockFile('image.png', 100, 'image/png');

      // Act
      await vm.addFile(file);

      // Wait for preview to load
      await new Promise(resolve => setTimeout(resolve, 10));

      // Assert
      expect(loadPreview).toHaveBeenCalledWith(file);
    });

    it('test_pasted_image_preview_immediate: verifies pasted image has immediate preview', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new AttachmentManagerVM(config);
      const imageData = 'data:image/png;base64,abc123';

      // Act
      vm.addPastedImage(imageData);

      // Assert: Preview is set immediately
      expect(vm.attachments[0]?.preview).toBe(imageData);
      expect(vm.attachments[0]?.previewLoading).toBe(false);
    });
  });

  // =========================================================================
  // Callback Notifications
  // =========================================================================

  describe('Callback Notifications', () => {
    it('test_callback_on_add: verifies callback called when adding', async () => {
      // Arrange
      const onChange = vi.fn();
      const config = createTestConfig({ onAttachmentsChange: onChange });
      const vm = new AttachmentManagerVM(config);

      // Act
      await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));

      // Assert
      expect(onChange).toHaveBeenCalledTimes(1);
      expect(onChange).toHaveBeenCalledWith(vm.attachments);
    });

    it('test_callback_on_remove: verifies callback called when removing', async () => {
      // Arrange
      const onChange = vi.fn();
      const config = createTestConfig({ onAttachmentsChange: onChange });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));
      onChange.mockClear();

      // Act
      vm.removeAttachment(vm.attachments[0]!.id);

      // Assert
      expect(onChange).toHaveBeenCalledTimes(1);
    });

    it('test_callback_on_clear: verifies callback called when clearing', async () => {
      // Arrange
      const onChange = vi.fn();
      const config = createTestConfig({ onAttachmentsChange: onChange });
      const vm = new AttachmentManagerVM(config);
      await vm.addFile(createMockFile('test.txt', 100, 'text/plain'));
      onChange.mockClear();

      // Act
      vm.clearAttachments();

      // Assert
      expect(onChange).toHaveBeenCalledTimes(1);
    });
  });
});
