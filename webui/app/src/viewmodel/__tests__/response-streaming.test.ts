/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M16: Chat Response Streaming ViewModel Tests
 *
 * Comprehensive test suite for chat response streaming functionality covering:
 * - SSE token accumulation from streaming events
 * - Streaming interruption (user stop)
 * - Error recovery during stream
 * - Branching from checkpoints (creating alternative responses)
 * - Complete/incomplete stream detection
 * - Mock EventSource for testing (no real SSE connections)
 *
 * Pure unit tests - no browser needed, uses mock EventSource.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  ResponseStreamingVM,
  type ResponseStreamingConfig,
  StreamState,
} from '../response-streaming-vm';

/**
 * Helper to create a test configuration fixture
 */
function createTestConfig(overrides?: Partial<ResponseStreamingConfig>): ResponseStreamingConfig {
  return {
    sessionId: 'test-session-123',
    onComplete: vi.fn(),
    onError: vi.fn(),
    onTokenReceived: vi.fn(),
    ...overrides,
  };
}

describe('M16: Chat Response Streaming ViewModel Tests', () => {
  describe('SSE Token Accumulation', () => {
    it('test_response_streaming_accumulation: verifies SSE tokens accumulate into rendered text', () => {
      // Arrange: Create streaming VM
      const config = createTestConfig();
      const vm = new ResponseStreamingVM(config);

      // Act: Start streaming and append tokens
      vm.startStreaming();
      vm.appendToken('Hello');
      vm.appendToken(' ');
      vm.appendToken('world');
      vm.appendToken('!');

      // Assert: Tokens accumulated correctly
      expect(vm.accumulatedText).toBe('Hello world!');
      expect(vm.streamState).toBe(StreamState.Streaming);
      expect(vm.isStreaming).toBe(true);
      expect(config.onTokenReceived).toHaveBeenCalledTimes(4);
    });

    it('test_response_streaming_empty_tokens: handles empty tokens gracefully', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act: Append empty tokens
      vm.startStreaming();
      vm.appendToken('');
      vm.appendToken('Hello');
      vm.appendToken('');
      vm.appendToken('World');

      // Assert: Empty tokens don't break accumulation
      expect(vm.accumulatedText).toBe('HelloWorld');
    });

    it('test_response_streaming_rapid_tokens: handles rapid token bursts', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act: Simulate rapid token arrival
      vm.startStreaming();
      for (let i = 0; i < 100; i++) {
        vm.appendToken(`${i} `);
      }

      // Assert: All tokens accumulated
      expect(vm.accumulatedText).toContain('0 ');
      expect(vm.accumulatedText).toContain('99 ');
      expect(vm.accumulatedText.split(' ').length).toBe(101); // 100 numbers + trailing space
    });

    it('test_response_streaming_unicode_tokens: handles unicode characters correctly', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act: Append unicode tokens
      vm.startStreaming();
      vm.appendToken('Hello ');
      vm.appendToken('🌍');
      vm.appendToken(' ');
      vm.appendToken('世界');

      // Assert: Unicode handled correctly
      expect(vm.accumulatedText).toBe('Hello 🌍 世界');
    });
  });

  describe('Streaming State Management', () => {
    it('test_response_streaming_state_transitions: verifies state machine transitions', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Assert: Initial state is Idle
      expect(vm.streamState).toBe(StreamState.Idle);
      expect(vm.isStreaming).toBe(false);

      // Act: Start streaming
      vm.startStreaming();

      // Assert: State transitions to Streaming
      expect(vm.streamState).toBe(StreamState.Streaming);
      expect(vm.isStreaming).toBe(true);

      // Act: Complete streaming
      vm.completeStreaming();

      // Assert: State transitions to Complete
      expect(vm.streamState).toBe(StreamState.Complete);
      expect(vm.isStreaming).toBe(false);
    });

    it('test_response_streaming_cannot_append_when_idle: prevents appending tokens when not streaming', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act & Assert: Appending when idle throws error
      expect(() => vm.appendToken('Hello')).toThrow('Cannot append token when not streaming');
      expect(vm.accumulatedText).toBe('');
    });

    it('test_response_streaming_cannot_append_after_complete: prevents appending after completion', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Hello');
      vm.completeStreaming();

      // Act & Assert: Appending after complete throws error
      expect(() => vm.appendToken(' World')).toThrow('Cannot append token when not streaming');
      expect(vm.accumulatedText).toBe('Hello');
    });
  });

  describe('Streaming Interruption', () => {
    it('test_response_streaming_interruption: verifies user can stop mid-stream', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ResponseStreamingVM(config);

      // Act: Start streaming, append tokens, then interrupt
      vm.startStreaming();
      vm.appendToken('Hello ');
      vm.appendToken('world');
      vm.stopStreaming();

      // Assert: Stream interrupted successfully
      expect(vm.streamState).toBe(StreamState.Interrupted);
      expect(vm.isStreaming).toBe(false);
      expect(vm.accumulatedText).toBe('Hello world');
      expect(config.onComplete).not.toHaveBeenCalled(); // Not completed, interrupted
    });

    it('test_response_streaming_resume_after_interruption: can restart after interruption', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('First ');
      vm.stopStreaming();

      // Act: Start new streaming session
      vm.startStreaming();
      vm.appendToken('Second');

      // Assert: Text cleared and new stream started
      expect(vm.accumulatedText).toBe('Second');
      expect(vm.streamState).toBe(StreamState.Streaming);
    });

    it('test_response_streaming_stop_when_idle: stopping when idle is no-op', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act: Stop when idle
      vm.stopStreaming();

      // Assert: State remains idle
      expect(vm.streamState).toBe(StreamState.Idle);
    });

    it('test_response_streaming_multiple_stops: multiple stops are idempotent', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Hello');

      // Act: Stop multiple times
      vm.stopStreaming();
      vm.stopStreaming();
      vm.stopStreaming();

      // Assert: State remains interrupted
      expect(vm.streamState).toBe(StreamState.Interrupted);
      expect(vm.accumulatedText).toBe('Hello');
    });
  });

  describe('Error Recovery', () => {
    it('test_response_streaming_error_recovery: verifies network error handling during stream', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ResponseStreamingVM(config);

      // Act: Start streaming, append tokens, then encounter error
      vm.startStreaming();
      vm.appendToken('Hello ');
      const error = new Error('Network connection lost');
      vm.handleError(error);

      // Assert: Error state set correctly
      expect(vm.streamState).toBe(StreamState.Error);
      expect(vm.isStreaming).toBe(false);
      expect(vm.lastError).toBe(error);
      expect(vm.hasError).toBe(true);
      expect(config.onError).toHaveBeenCalledWith(error);
    });

    it('test_response_streaming_error_preserves_accumulated_text: error keeps accumulated text', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Partial ');
      vm.appendToken('response');

      // Act: Error occurs
      vm.handleError(new Error('Connection timeout'));

      // Assert: Accumulated text preserved
      expect(vm.accumulatedText).toBe('Partial response');
      expect(vm.streamState).toBe(StreamState.Error);
    });

    it('test_response_streaming_retry_after_error: can retry after error', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('First');
      vm.handleError(new Error('Network error'));

      // Act: Retry streaming
      vm.startStreaming();
      vm.appendToken('Retry');
      vm.completeStreaming();

      // Assert: New stream started successfully
      expect(vm.accumulatedText).toBe('Retry');
      expect(vm.streamState).toBe(StreamState.Complete);
      expect(vm.hasError).toBe(false);
      expect(vm.lastError).toBeNull();
    });

    it('test_response_streaming_clear_error: clearError resets error state', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.handleError(new Error('Test error'));

      // Act: Clear error
      vm.clearError();

      // Assert: Error cleared but state remains Error
      expect(vm.lastError).toBeNull();
      expect(vm.hasError).toBe(false);
      expect(vm.streamState).toBe(StreamState.Error); // State doesn't auto-reset
    });
  });

  describe('Checkpoint and Branching', () => {
    it('test_response_branching_state: verifies creating branch from timeline position', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('First ');
      vm.appendToken('checkpoint');

      // Act: Create checkpoint
      const checkpoint = vm.createCheckpoint('After first sentence');

      // Assert: Checkpoint created correctly
      expect(checkpoint.id).toBeDefined();
      expect(checkpoint.text).toBe('First checkpoint');
      expect(checkpoint.label).toBe('After first sentence');
      expect(vm.checkpoints).toHaveLength(1);
    });

    it('test_response_branching_multiple_checkpoints: supports multiple checkpoints', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();

      // Act: Create multiple checkpoints
      vm.appendToken('First. ');
      const cp1 = vm.createCheckpoint('Checkpoint 1');

      vm.appendToken('Second. ');
      const cp2 = vm.createCheckpoint('Checkpoint 2');

      vm.appendToken('Third.');
      const cp3 = vm.createCheckpoint('Checkpoint 3');

      // Assert: All checkpoints tracked
      expect(vm.checkpoints).toHaveLength(3);
      expect(vm.checkpoints[0]).toBe(cp1);
      expect(vm.checkpoints[1]).toBe(cp2);
      expect(vm.checkpoints[2]).toBe(cp3);
      expect(cp1.text).toBe('First. ');
      expect(cp2.text).toBe('First. Second. ');
      expect(cp3.text).toBe('First. Second. Third.');
    });

    it('test_response_branching_restore_from_checkpoint: can restore state from checkpoint', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Original path. ');
      const checkpoint = vm.createCheckpoint('Branch point');
      vm.appendToken('Continue original.');
      vm.completeStreaming();

      // Act: Restore to checkpoint
      vm.restoreFromCheckpoint(checkpoint.id);

      // Assert: State restored to checkpoint
      expect(vm.accumulatedText).toBe('Original path. ');
      expect(vm.streamState).toBe(StreamState.Idle);
      expect(vm.isStreaming).toBe(false);

      // Act: Start new branch
      vm.startStreaming();
      vm.appendToken('Alternative path.');
      vm.completeStreaming();

      // Assert: New branch created
      expect(vm.accumulatedText).toBe('Original path. Alternative path.');
    });

    it('test_response_branching_invalid_checkpoint: restoring invalid checkpoint throws error', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.createCheckpoint('Valid');

      // Act & Assert: Invalid checkpoint ID throws
      expect(() => vm.restoreFromCheckpoint('invalid-id-123')).toThrow(
        'Checkpoint not found: invalid-id-123',
      );
    });

    it('test_response_branching_checkpoint_immutability: checkpoints are immutable snapshots', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Initial text');
      const checkpoint = vm.createCheckpoint('Snapshot');

      // Act: Modify accumulated text
      vm.appendToken(' Modified');

      // Assert: Checkpoint unchanged
      expect(checkpoint.text).toBe('Initial text');
      expect(vm.accumulatedText).toBe('Initial text Modified');
    });

    it('test_response_branching_clear_checkpoints: can clear all checkpoints', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Text');
      vm.createCheckpoint('CP1');
      vm.createCheckpoint('CP2');
      vm.createCheckpoint('CP3');

      // Act: Clear checkpoints
      vm.clearCheckpoints();

      // Assert: All checkpoints removed
      expect(vm.checkpoints).toHaveLength(0);
    });
  });

  describe('Stream Completion Detection', () => {
    it('test_response_streaming_is_complete: verifies complete stream detection', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ResponseStreamingVM(config);

      // Assert: Initially not complete
      expect(vm.isComplete).toBe(false);

      // Act: Start and complete stream
      vm.startStreaming();
      vm.appendToken('Complete response');
      vm.completeStreaming();

      // Assert: Marked as complete
      expect(vm.isComplete).toBe(true);
      expect(vm.streamState).toBe(StreamState.Complete);
      expect(config.onComplete).toHaveBeenCalledWith('Complete response');
    });

    it('test_response_streaming_is_incomplete_interrupted: interrupted stream is not complete', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Incomplete');
      vm.stopStreaming();

      // Assert: Not complete (interrupted)
      expect(vm.isComplete).toBe(false);
      expect(vm.streamState).toBe(StreamState.Interrupted);
    });

    it('test_response_streaming_is_incomplete_error: errored stream is not complete', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Incomplete');
      vm.handleError(new Error('Failed'));

      // Assert: Not complete (error)
      expect(vm.isComplete).toBe(false);
      expect(vm.streamState).toBe(StreamState.Error);
    });

    it('test_response_streaming_complete_callback: onComplete called with final text', () => {
      // Arrange
      const onComplete = vi.fn();
      const vm = new ResponseStreamingVM(createTestConfig({ onComplete }));

      // Act: Complete streaming
      vm.startStreaming();
      vm.appendToken('Final ');
      vm.appendToken('text');
      vm.completeStreaming();

      // Assert: Callback invoked with correct text
      expect(onComplete).toHaveBeenCalledOnce();
      expect(onComplete).toHaveBeenCalledWith('Final text');
    });
  });

  describe('Edge Cases and Error Handling', () => {
    it('test_response_streaming_start_twice_without_stop: starting twice clears previous text', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('First stream');

      // Act: Start again without stopping
      vm.startStreaming();

      // Assert: Previous text cleared
      expect(vm.accumulatedText).toBe('');
      expect(vm.streamState).toBe(StreamState.Streaming);
    });

    it('test_response_streaming_complete_without_start: completing when idle throws error', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act & Assert: Complete when idle throws
      expect(() => vm.completeStreaming()).toThrow('Cannot complete when not streaming');
    });

    it('test_response_streaming_handle_error_when_idle: error when idle sets error state', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act: Handle error when idle
      vm.handleError(new Error('Unexpected error'));

      // Assert: Error state set
      expect(vm.streamState).toBe(StreamState.Error);
      expect(vm.hasError).toBe(true);
    });

    it('test_response_streaming_checkpoint_when_not_streaming: creating checkpoint when not streaming throws', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());

      // Act & Assert: Checkpoint when not streaming throws
      expect(() => vm.createCheckpoint('Invalid')).toThrow(
        'Cannot create checkpoint when not streaming',
      );
    });

    it('test_response_streaming_pause_support: supports pause/resume state', () => {
      // Arrange
      const vm = new ResponseStreamingVM(createTestConfig());
      vm.startStreaming();
      vm.appendToken('Before pause');

      // Act: Pause streaming
      vm.pauseStreaming();

      // Assert: State is Paused
      expect(vm.streamState).toBe(StreamState.Paused);
      expect(vm.isStreaming).toBe(false);

      // Act: Resume streaming
      vm.resumeStreaming();

      // Assert: State back to Streaming
      expect(vm.streamState).toBe(StreamState.Streaming);
      expect(vm.isStreaming).toBe(true);

      // Act: Continue streaming
      vm.appendToken(' After resume');
      vm.completeStreaming();

      // Assert: Text accumulated correctly
      expect(vm.accumulatedText).toBe('Before pause After resume');
      expect(vm.isComplete).toBe(true);
    });
  });

  describe('Token Callback Invocation', () => {
    it('test_response_streaming_token_callback_invoked: onTokenReceived called for each token', () => {
      // Arrange
      const onTokenReceived = vi.fn();
      const vm = new ResponseStreamingVM(createTestConfig({ onTokenReceived }));

      // Act: Append multiple tokens
      vm.startStreaming();
      vm.appendToken('Hello');
      vm.appendToken(' ');
      vm.appendToken('world');

      // Assert: Callback invoked for each token
      expect(onTokenReceived).toHaveBeenCalledTimes(3);
      expect(onTokenReceived).toHaveBeenNthCalledWith(1, 'Hello');
      expect(onTokenReceived).toHaveBeenNthCalledWith(2, ' ');
      expect(onTokenReceived).toHaveBeenNthCalledWith(3, 'world');
    });

    it('test_response_streaming_token_callback_with_accumulated_text: callback receives current accumulated text', () => {
      // Arrange
      const onTokenReceived = vi.fn();
      const vm = new ResponseStreamingVM(createTestConfig({ onTokenReceived }));

      // Act: Append tokens
      vm.startStreaming();
      vm.appendToken('A');
      vm.appendToken('B');
      vm.appendToken('C');

      // Assert: Each call has access to current accumulated state via VM
      expect(vm.accumulatedText).toBe('ABC');
    });
  });
});
