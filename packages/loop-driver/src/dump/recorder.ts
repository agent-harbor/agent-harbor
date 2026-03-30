/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Data dump recorder for capturing loop driver activity.
 *
 * Creates and manages the dump directory structure as defined in the
 * Long-Horizon-Loop-Driver.status.org specification:
 *
 * dumps/task-001/
 * ├── task-config.json           # Task configuration and prompt
 * ├── startup-decision.json      # Start-Up Agent's strategy selection
 * ├── loop-state-log.jsonl       # State machine transitions
 * ├── api-traffic/
 * │   ├── requests.jsonl         # All REST API requests
 * │   ├── responses.jsonl        # All REST API responses
 * │   └── sse-events.jsonl       # All SSE events received
 * ├── sessions/
 * │   ├── sess-001-implementation/
 * │   │   ├── prompt.txt         # Prompt sent to agent
 * │   │   ├── transcript.jsonl   # Full ACP message log
 * │   │   └── result.json        # Session outcome
 * │   ├── sess-002-coordinator/
 * │   └── ...
 * ├── status-file-snapshots/
 * │   ├── 00-initial.org
 * │   ├── 01-after-impl.org
 * │   └── ...
 * ├── feedback-requests/         # Any feedback requests created
 * ├── auxiliary/                 # Sidecar browser research/review artifacts
 * └── SUMMARY.md                 # Auto-generated summary for review
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import type { SessionEvent } from '@agent-harbor/rest-client';
import type {
  LoopConfig,
  LoopState,
  PhaseTransition,
  SessionRole,
  StartupDecision,
} from '../types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * API request record.
 */
export interface ApiRequestRecord {
  timestamp: string;
  method: string;
  url: string;
  body?: unknown;
}

/**
 * API response record.
 */
export interface ApiResponseRecord {
  timestamp: string;
  method: string;
  url: string;
  status: number;
  body?: unknown;
}

/**
 * Session result record.
 */
export interface SessionResult {
  sessionId: string;
  role: SessionRole;
  iteration: number;
  status: string;
  startedAt: string;
  endedAt: string;
  exitReason?: string;
  error?: string;
}

// =============================================================================
// Recorder Implementation
// =============================================================================

/**
 * Data dump recorder for capturing loop driver activity.
 *
 * Provides methods to record various aspects of loop execution:
 * - Task configuration
 * - API traffic (requests, responses, SSE events)
 * - Session data (prompts, transcripts, results)
 * - Status file snapshots
 * - State transitions
 *
 * @example
 * ```typescript
 * const recorder = new DumpRecorder('/path/to/dump');
 * await recorder.initialize();
 *
 * await recorder.recordTaskConfig(config);
 * await recorder.recordApiRequest({ method: 'POST', url: '/tasks', body: {...} });
 *
 * // Session recording
 * await recorder.startSession('sess-001', 'implementation', 0);
 * await recorder.recordSessionPrompt('sess-001', 'Implement feature X');
 * await recorder.recordSessionEvent('sess-001', event);
 * await recorder.endSession('sess-001', result);
 *
 * // Generate summary when done
 * await recorder.finalize();
 * ```
 */
export class DumpRecorder {
  private readonly dumpDir: string;
  private initialized = false;
  private sessionCount = 0;
  private snapshotCount = 0;

  /**
   * Creates a new dump recorder.
   *
   * @param dumpDir - Path to the dump directory
   */
  constructor(dumpDir: string) {
    this.dumpDir = dumpDir;
  }

  /**
   * Initializes the dump directory structure.
   *
   * Creates all required subdirectories.
   */
  async initialize(): Promise<void> {
    if (this.initialized) return;

    // Create directory structure
    const dirs = [
      this.dumpDir,
      path.join(this.dumpDir, 'api-traffic'),
      path.join(this.dumpDir, 'sessions'),
      path.join(this.dumpDir, 'status-file-snapshots'),
      path.join(this.dumpDir, 'feedback-requests'),
      path.join(this.dumpDir, 'auxiliary'),
    ];

    for (const dir of dirs) {
      await fs.mkdir(dir, { recursive: true });
    }

    // Create empty JSONL files
    const jsonlFiles = [
      'loop-state-log.jsonl',
      'api-traffic/requests.jsonl',
      'api-traffic/responses.jsonl',
      'api-traffic/sse-events.jsonl',
    ];

    for (const file of jsonlFiles) {
      await fs.writeFile(path.join(this.dumpDir, file), '', 'utf-8');
    }

    this.initialized = true;
  }

  /**
   * Records the task configuration.
   *
   * @param config - Loop configuration
   */
  async recordTaskConfig(config: LoopConfig): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'task-config.json');
    await fs.writeFile(filePath, JSON.stringify(config, null, 2), 'utf-8');
  }

  /**
   * Records the Start-Up Agent's strategy decision.
   *
   * @param decision - Start-Up decision output
   */
  async recordStartupDecision(decision: StartupDecision): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'startup-decision.json');
    await fs.writeFile(filePath, JSON.stringify(decision, null, 2), 'utf-8');
  }

  /**
   * Records a state transition in the loop.
   *
   * @param transition - Phase transition record
   */
  async recordStateTransition(transition: PhaseTransition): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'loop-state-log.jsonl');
    const record = {
      ...transition,
      timestamp: transition.timestamp.toISOString(),
    };
    await this.appendJsonl(filePath, record);
  }

  /**
   * Records the full loop state.
   *
   * @param state - Current loop state
   */
  async recordLoopState(state: LoopState): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'loop-state.json');
    const serializable = {
      ...state,
      startedAt: state.startedAt.toISOString(),
      endedAt: state.endedAt?.toISOString() ?? null,
      phaseHistory: state.phaseHistory.map(t => ({
        ...t,
        timestamp: t.timestamp.toISOString(),
      })),
    };
    await fs.writeFile(filePath, JSON.stringify(serializable, null, 2), 'utf-8');
  }

  // ===========================================================================
  // API Traffic Recording
  // ===========================================================================

  /**
   * Records an API request.
   *
   * @param request - Request record
   */
  async recordApiRequest(request: Omit<ApiRequestRecord, 'timestamp'>): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'api-traffic', 'requests.jsonl');
    const record: ApiRequestRecord = {
      ...request,
      timestamp: new Date().toISOString(),
    };
    await this.appendJsonl(filePath, record);
  }

  /**
   * Records an API response.
   *
   * @param response - Response record
   */
  async recordApiResponse(response: Omit<ApiResponseRecord, 'timestamp'>): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'api-traffic', 'responses.jsonl');
    const record: ApiResponseRecord = {
      ...response,
      timestamp: new Date().toISOString(),
    };
    await this.appendJsonl(filePath, record);
  }

  /**
   * Records an SSE event.
   *
   * @param event - Session event
   */
  async recordSseEvent(event: SessionEvent): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'api-traffic', 'sse-events.jsonl');
    const record = {
      ...event,
      recordedAt: new Date().toISOString(),
    };
    await this.appendJsonl(filePath, record);
  }

  // ===========================================================================
  // Session Recording
  // ===========================================================================

  /**
   * Starts recording a new session.
   *
   * Creates the session directory and returns the session path.
   *
   * @param sessionId - Session ID
   * @param role - Session role
   * @param iteration - Current iteration
   * @returns Path to the session directory
   */
  async startSession(sessionId: string, role: SessionRole, iteration: number): Promise<string> {
    await this.ensureInitialized();
    this.sessionCount++;
    const sessionDirName = `sess-${String(this.sessionCount).padStart(3, '0')}-${role}`;
    const sessionDir = path.join(this.dumpDir, 'sessions', sessionDirName);
    await fs.mkdir(sessionDir, { recursive: true });

    // Write session metadata
    const metadata = {
      sessionId,
      role,
      iteration,
      startedAt: new Date().toISOString(),
    };
    await fs.writeFile(
      path.join(sessionDir, 'metadata.json'),
      JSON.stringify(metadata, null, 2),
      'utf-8',
    );

    // Create empty transcript file
    await fs.writeFile(path.join(sessionDir, 'transcript.jsonl'), '', 'utf-8');

    return sessionDir;
  }

  /**
   * Records the prompt sent to a session.
   *
   * @param sessionDir - Session directory path
   * @param prompt - Prompt text
   */
  async recordSessionPrompt(sessionDir: string, prompt: string): Promise<void> {
    const filePath = path.join(sessionDir, 'prompt.txt');
    await fs.writeFile(filePath, prompt, 'utf-8');
  }

  /**
   * Records an event in a session's transcript.
   *
   * @param sessionDir - Session directory path
   * @param event - Session event
   */
  async recordSessionTranscriptEvent(sessionDir: string, event: SessionEvent): Promise<void> {
    const filePath = path.join(sessionDir, 'transcript.jsonl');
    await this.appendJsonl(filePath, event);
  }

  /**
   * Ends a session and records the result.
   *
   * @param sessionDir - Session directory path
   * @param result - Session result
   */
  async endSession(sessionDir: string, result: SessionResult): Promise<void> {
    const filePath = path.join(sessionDir, 'result.json');
    await fs.writeFile(filePath, JSON.stringify(result, null, 2), 'utf-8');
  }

  // ===========================================================================
  // Status File Snapshots
  // ===========================================================================

  /**
   * Records a snapshot of the status file.
   *
   * @param content - Status file content
   * @param label - Label for the snapshot (e.g., 'initial', 'after-impl')
   * @returns Path to the snapshot file
   */
  async recordStatusFileSnapshot(content: string, label: string): Promise<string> {
    await this.ensureInitialized();
    const filename = `${String(this.snapshotCount).padStart(2, '0')}-${label}.org`;
    const filePath = path.join(this.dumpDir, 'status-file-snapshots', filename);
    await fs.writeFile(filePath, content, 'utf-8');
    this.snapshotCount++;
    return filePath;
  }

  // ===========================================================================
  // Auxiliary Artifact Recording
  // ===========================================================================

  /**
   * Records an auxiliary text artifact under the dump directory.
   *
   * Used for browser-backed research, planning, and review briefs that inform
   * the loop without being part of an agent session transcript.
   *
   * @param relativePath - Path relative to the auxiliary directory
   * @param content - Text content to record
   * @returns Full artifact path
   */
  async recordAuxiliaryArtifact(relativePath: string, content: string): Promise<string> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'auxiliary', relativePath);
    await fs.mkdir(path.dirname(filePath), { recursive: true });
    await fs.writeFile(filePath, content, 'utf-8');
    return filePath;
  }

  // ===========================================================================
  // Feedback Recording
  // ===========================================================================

  /**
   * Records a feedback request.
   *
   * @param feedbackId - Feedback request ID
   * @param request - Feedback request data
   */
  async recordFeedbackRequest(feedbackId: string, request: Record<string, unknown>): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'feedback-requests', `${feedbackId}-request.json`);
    await fs.writeFile(filePath, JSON.stringify(request, null, 2), 'utf-8');
  }

  /**
   * Records a feedback response.
   *
   * @param feedbackId - Feedback request ID
   * @param response - Feedback response data
   */
  async recordFeedbackResponse(
    feedbackId: string,
    response: Record<string, unknown>,
  ): Promise<void> {
    await this.ensureInitialized();
    const filePath = path.join(this.dumpDir, 'feedback-requests', `${feedbackId}-response.json`);
    await fs.writeFile(filePath, JSON.stringify(response, null, 2), 'utf-8');
  }

  // ===========================================================================
  // Finalization
  // ===========================================================================

  /**
   * Finalizes the dump by writing the final state.
   *
   * Should be called when the loop completes (success or failure).
   *
   * @param state - Final loop state
   */
  async finalize(state: LoopState): Promise<void> {
    await this.ensureInitialized();
    await this.recordLoopState(state);
  }

  /**
   * Gets the dump directory path.
   */
  getDumpDir(): string {
    return this.dumpDir;
  }

  // ===========================================================================
  // Private Helpers
  // ===========================================================================

  /**
   * Ensures the recorder is initialized.
   */
  private async ensureInitialized(): Promise<void> {
    if (!this.initialized) {
      await this.initialize();
    }
  }

  /**
   * Appends a JSON record to a JSONL file.
   *
   * @param filePath - Path to the JSONL file
   * @param record - Record to append
   */
  private async appendJsonl(filePath: string, record: unknown): Promise<void> {
    const line = JSON.stringify(record) + '\n';
    await fs.appendFile(filePath, line, 'utf-8');
  }
}

/**
 * Creates a new dump recorder.
 *
 * @param dumpDir - Path to the dump directory
 * @returns Configured dump recorder
 */
export function createDumpRecorder(dumpDir: string): DumpRecorder {
  return new DumpRecorder(dumpDir);
}

/**
 * Creates a unique dump directory path with timestamp.
 *
 * @param baseDir - Base directory for dumps
 * @param taskName - Optional task name to include
 * @returns Timestamped dump directory path
 */
export function createDumpPath(baseDir: string, taskName?: string): string {
  const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
  const dirName = taskName ? `${timestamp}_${sanitizeFileName(taskName)}` : timestamp;
  return path.join(baseDir, dirName);
}

/**
 * Sanitizes a string for use as a filename.
 *
 * @param name - String to sanitize
 * @returns Sanitized filename
 */
function sanitizeFileName(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 50);
}
