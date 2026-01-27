/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M16: Chat Response Streaming ViewModel
 *
 * Pure presentation ViewModel for managing chat response streaming via SSE.
 * Accumulates tokens from SSE events, handles interruptions, manages error recovery,
 * and supports branching from checkpoints.
 *
 * **Architecture Pattern**: This is a pure ViewModel with synchronous state management.
 * Token accumulation is pure string concatenation. Branching is state management.
 * SSE event handling is integrated via callbacks, no async operations in the ViewModel itself.
 * Can be tested entirely without browser using mock EventSource.
 *
 * **Usage**:
 * ```typescript
 * const streaming = new ResponseStreamingVM({
 *   sessionId: 'session-123',
 *   onComplete: (text) => handleComplete(text),
 *   onError: (error) => handleError(error),
 *   onTokenReceived: (token) => handleToken(token),
 * });
 *
 * // Start streaming
 * streaming.startStreaming();
 *
 * // Append tokens from SSE events
 * streaming.appendToken('Hello');
 * streaming.appendToken(' ');
 * streaming.appendToken('world');
 *
 * // Create checkpoint for branching
 * const checkpoint = streaming.createCheckpoint('After greeting');
 *
 * // Complete or interrupt
 * streaming.completeStreaming(); // or streaming.stopStreaming();
 *
 * // Later: restore from checkpoint to create alternative response
 * streaming.restoreFromCheckpoint(checkpoint.id);
 * streaming.startStreaming();
 * streaming.appendToken('Alternative response');
 * ```
 */

/**
 * Stream state enumeration.
 * Represents all possible states of the streaming process.
 */
export enum StreamState {
  /** Not currently streaming */
  Idle = 'idle',
  /** Actively streaming tokens */
  Streaming = 'streaming',
  /** Streaming paused (can resume) */
  Paused = 'paused',
  /** Streaming interrupted by user (cannot resume without restart) */
  Interrupted = 'interrupted',
  /** Streaming completed successfully */
  Complete = 'complete',
  /** Streaming encountered an error */
  Error = 'error',
}

/**
 * Checkpoint for branching from a specific point in the stream.
 * Immutable snapshot of accumulated text at a specific moment.
 */
export interface StreamingCheckpoint {
  /** Unique checkpoint identifier */
  id: string;
  /** Accumulated text at checkpoint time */
  text: string;
  /** User-provided label for this checkpoint */
  label: string;
  /** Timestamp when checkpoint was created */
  createdAt: string;
}

/**
 * Configuration for the response streaming ViewModel.
 */
export interface ResponseStreamingConfig {
  /** Session ID this stream belongs to */
  sessionId: string;
  /** Callback when streaming completes successfully */
  onComplete: (finalText: string) => void;
  /** Callback when an error occurs during streaming */
  onError: (error: Error) => void;
  /** Optional callback invoked for each token received */
  onTokenReceived?: (token: string) => void;
}

/**
 * ViewModel for Chat Response Streaming.
 *
 * Manages state for streaming chat responses from SSE events:
 * - Token accumulation (pure string concatenation)
 * - Stream state management (idle/streaming/paused/interrupted/complete/error)
 * - Interruption support (user stop)
 * - Error recovery with retry
 * - Checkpoint creation and restoration for branching
 * - Complete/incomplete stream detection
 */
export class ResponseStreamingVM {
  private config: ResponseStreamingConfig;
  private _accumulatedText: string = '';
  private _streamState: StreamState = StreamState.Idle;
  private _checkpoints: StreamingCheckpoint[] = [];
  private _lastError: Error | null = null;

  /**
   * Creates a new ResponseStreamingVM instance.
   *
   * @param config - Configuration with callbacks and session ID
   */
  constructor(config: ResponseStreamingConfig) {
    this.config = config;
  }

  /**
   * Starts streaming.
   * Resets accumulated text and transitions to Streaming state.
   * Can be called to restart after interruption or error.
   * If called after restoring from checkpoint (Idle state with existing text),
   * preserves the checkpoint text and appends to it.
   */
  startStreaming(): void {
    // Clear text unless we're in Idle state after restoring from checkpoint
    // Idle state means we restored from checkpoint and want to branch
    if (this._streamState !== StreamState.Idle) {
      this._accumulatedText = '';
    }
    this._streamState = StreamState.Streaming;
    this._lastError = null;
  }

  /**
   * Appends a token to the accumulated text.
   * Can only be called when in Streaming or Paused state.
   *
   * @param token - The token string to append
   * @throws Error if not in streaming state
   */
  appendToken(token: string): void {
    if (this._streamState !== StreamState.Streaming && this._streamState !== StreamState.Paused) {
      throw new Error('Cannot append token when not streaming');
    }

    // Only append if actually streaming (not paused)
    if (this._streamState === StreamState.Streaming) {
      this._accumulatedText += token;

      // Invoke token callback if provided
      if (this.config.onTokenReceived) {
        this.config.onTokenReceived(token);
      }
    }
  }

  /**
   * Pauses streaming.
   * Tokens cannot be appended while paused.
   * Can be resumed with resumeStreaming().
   */
  pauseStreaming(): void {
    if (this._streamState === StreamState.Streaming) {
      this._streamState = StreamState.Paused;
    }
  }

  /**
   * Resumes streaming after pause.
   * Transitions from Paused to Streaming state.
   */
  resumeStreaming(): void {
    if (this._streamState === StreamState.Paused) {
      this._streamState = StreamState.Streaming;
    }
  }

  /**
   * Stops streaming (user interruption).
   * Preserves accumulated text but marks stream as interrupted.
   * Cannot resume - must call startStreaming() to begin new stream.
   */
  stopStreaming(): void {
    if (this._streamState === StreamState.Streaming || this._streamState === StreamState.Paused) {
      this._streamState = StreamState.Interrupted;
    }
  }

  /**
   * Completes streaming successfully.
   * Marks stream as complete and invokes onComplete callback.
   *
   * @throws Error if not currently streaming
   */
  completeStreaming(): void {
    if (this._streamState !== StreamState.Streaming && this._streamState !== StreamState.Paused) {
      throw new Error('Cannot complete when not streaming');
    }

    this._streamState = StreamState.Complete;
    this.config.onComplete(this._accumulatedText);
  }

  /**
   * Handles an error during streaming.
   * Transitions to Error state and invokes onError callback.
   * Preserves accumulated text for partial results.
   *
   * @param error - The error that occurred
   */
  handleError(error: Error): void {
    this._streamState = StreamState.Error;
    this._lastError = error;
    this.config.onError(error);
  }

  /**
   * Clears the last error.
   * Does not change state - use startStreaming() to retry.
   */
  clearError(): void {
    this._lastError = null;
  }

  /**
   * Creates a checkpoint at the current position.
   * Captures an immutable snapshot of accumulated text.
   * Can only be called while streaming.
   *
   * @param label - User-provided label for this checkpoint
   * @returns The created checkpoint
   * @throws Error if not currently streaming
   */
  createCheckpoint(label: string): StreamingCheckpoint {
    if (this._streamState !== StreamState.Streaming && this._streamState !== StreamState.Paused) {
      throw new Error('Cannot create checkpoint when not streaming');
    }

    const checkpoint: StreamingCheckpoint = {
      id: `checkpoint-${Date.now()}-${Math.random().toString(36).substring(2, 9)}`,
      text: this._accumulatedText, // Immutable snapshot
      label,
      createdAt: new Date().toISOString(),
    };

    this._checkpoints.push(checkpoint);
    return checkpoint;
  }

  /**
   * Restores state from a checkpoint.
   * Sets accumulated text to checkpoint text and transitions to Idle.
   * Use startStreaming() to begin branching from this point.
   *
   * @param checkpointId - ID of the checkpoint to restore
   * @throws Error if checkpoint not found
   */
  restoreFromCheckpoint(checkpointId: string): void {
    const checkpoint = this._checkpoints.find(cp => cp.id === checkpointId);

    if (!checkpoint) {
      throw new Error(`Checkpoint not found: ${checkpointId}`);
    }

    this._accumulatedText = checkpoint.text;
    this._streamState = StreamState.Idle;
    this._lastError = null;
  }

  /**
   * Clears all checkpoints.
   */
  clearCheckpoints(): void {
    this._checkpoints = [];
  }

  /**
   * Gets current accumulated text.
   */
  get accumulatedText(): string {
    return this._accumulatedText;
  }

  /**
   * Gets current stream state.
   */
  get streamState(): StreamState {
    return this._streamState;
  }

  /**
   * Checks if currently streaming (active only, not paused).
   */
  get isStreaming(): boolean {
    return this._streamState === StreamState.Streaming;
  }

  /**
   * Checks if stream completed successfully.
   */
  get isComplete(): boolean {
    return this._streamState === StreamState.Complete;
  }

  /**
   * Checks if stream has error.
   */
  get hasError(): boolean {
    return this._lastError !== null;
  }

  /**
   * Gets last error (if any).
   */
  get lastError(): Error | null {
    return this._lastError;
  }

  /**
   * Gets all checkpoints.
   */
  get checkpoints(): readonly StreamingCheckpoint[] {
    return this._checkpoints;
  }

  /**
   * Gets session ID.
   */
  get sessionId(): string {
    return this.config.sessionId;
  }
}
