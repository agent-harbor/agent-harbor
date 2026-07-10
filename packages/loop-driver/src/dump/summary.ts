/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SUMMARY.md generator for dump directories.
 *
 * Generates a human-readable markdown summary from dump data, including:
 * - Strategy selection by Start-Up Agent
 * - Iteration history
 * - Phase transitions
 * - Session outcomes
 * - Errors and warnings
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import type { LoopConfig, SessionRole, StartupDecision } from '../types.js';
import type { SessionResult } from './recorder.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Data collected from a dump directory for summary generation.
 */
interface DumpData {
  config?: LoopConfig;
  startupDecision?: StartupDecision;
  loopState?: SerializedLoopState;
  stateTransitions: SerializedPhaseTransition[];
  sessions: SessionSummary[];
  statusSnapshots: string[];
  apiRequestCount: number;
  apiResponseCount: number;
  sseEventCount: number;
}

/**
 * Serialized version of LoopState (with string dates).
 */
interface SerializedLoopState {
  loopId: string;
  phase: string;
  strategy: string | null;
  iteration: number;
  currentMilestone: string | null;
  sessionIds: string[];
  activeSessionId: string | null;
  phaseHistory: SerializedPhaseTransition[];
  error: string | null;
  startedAt: string;
  endedAt: string | null;
}

/**
 * Serialized version of PhaseTransition.
 */
interface SerializedPhaseTransition {
  from: string;
  to: string;
  timestamp: string;
  reason: string;
  sessionId: string | null;
}

/**
 * Summary information about a session.
 */
interface SessionSummary {
  dirName: string;
  metadata?: {
    sessionId: string;
    role: SessionRole;
    iteration: number;
    startedAt: string;
  };
  result?: SessionResult;
  promptPreview: string;
  transcriptLineCount: number;
}

// =============================================================================
// Summary Generator
// =============================================================================

/**
 * Generates a SUMMARY.md file from dump data.
 *
 * @param dumpDir - Path to the dump directory
 * @returns Path to the generated SUMMARY.md file
 */
export async function generateSummary(dumpDir: string): Promise<string> {
  const data = await collectDumpData(dumpDir);
  const content = formatSummary(data);
  const summaryPath = path.join(dumpDir, 'SUMMARY.md');
  await fs.writeFile(summaryPath, content, 'utf-8');
  return summaryPath;
}

/**
 * Collects all relevant data from a dump directory.
 *
 * @param dumpDir - Path to the dump directory
 * @returns Collected dump data
 */
async function collectDumpData(dumpDir: string): Promise<DumpData> {
  const data: DumpData = {
    stateTransitions: [],
    sessions: [],
    statusSnapshots: [],
    apiRequestCount: 0,
    apiResponseCount: 0,
    sseEventCount: 0,
  };

  // Read task config
  try {
    const configPath = path.join(dumpDir, 'task-config.json');
    const configContent = await fs.readFile(configPath, 'utf-8');
    data.config = JSON.parse(configContent) as LoopConfig;
  } catch {
    // Config may not exist yet
  }

  // Read startup decision
  try {
    const decisionPath = path.join(dumpDir, 'startup-decision.json');
    const decisionContent = await fs.readFile(decisionPath, 'utf-8');
    data.startupDecision = JSON.parse(decisionContent) as StartupDecision;
  } catch {
    // Decision may not exist yet
  }

  // Read loop state
  try {
    const statePath = path.join(dumpDir, 'loop-state.json');
    const stateContent = await fs.readFile(statePath, 'utf-8');
    data.loopState = JSON.parse(stateContent) as SerializedLoopState;
  } catch {
    // State may not exist yet
  }

  // Read state transitions
  try {
    const transitionsPath = path.join(dumpDir, 'loop-state-log.jsonl');
    const transitionsContent = await fs.readFile(transitionsPath, 'utf-8');
    data.stateTransitions = transitionsContent
      .split('\n')
      .filter(line => line.trim())
      .map(line => JSON.parse(line) as SerializedPhaseTransition);
  } catch {
    // Transitions may not exist
  }

  // Count API traffic
  try {
    const requestsPath = path.join(dumpDir, 'api-traffic', 'requests.jsonl');
    const requestsContent = await fs.readFile(requestsPath, 'utf-8');
    data.apiRequestCount = requestsContent.split('\n').filter(l => l.trim()).length;
  } catch {
    // May not exist
  }

  try {
    const responsesPath = path.join(dumpDir, 'api-traffic', 'responses.jsonl');
    const responsesContent = await fs.readFile(responsesPath, 'utf-8');
    data.apiResponseCount = responsesContent.split('\n').filter(l => l.trim()).length;
  } catch {
    // May not exist
  }

  try {
    const eventsPath = path.join(dumpDir, 'api-traffic', 'sse-events.jsonl');
    const eventsContent = await fs.readFile(eventsPath, 'utf-8');
    data.sseEventCount = eventsContent.split('\n').filter(l => l.trim()).length;
  } catch {
    // May not exist
  }

  // Collect session summaries
  try {
    const sessionsDir = path.join(dumpDir, 'sessions');
    const sessionDirs = await fs.readdir(sessionsDir);

    for (const dirName of sessionDirs) {
      const sessionDir = path.join(sessionsDir, dirName);
      const stat = await fs.stat(sessionDir);
      if (!stat.isDirectory()) continue;

      const summary: SessionSummary = {
        dirName,
        promptPreview: '',
        transcriptLineCount: 0,
      };

      // Read metadata
      try {
        const metadataPath = path.join(sessionDir, 'metadata.json');
        const metadataContent = await fs.readFile(metadataPath, 'utf-8');
        const parsed = JSON.parse(metadataContent) as NonNullable<SessionSummary['metadata']>;
        summary.metadata = parsed;
      } catch {
        // May not exist
      }

      // Read result
      try {
        const resultPath = path.join(sessionDir, 'result.json');
        const resultContent = await fs.readFile(resultPath, 'utf-8');
        summary.result = JSON.parse(resultContent) as SessionResult;
      } catch {
        // May not exist (session still running)
      }

      // Read prompt preview
      try {
        const promptPath = path.join(sessionDir, 'prompt.txt');
        const promptContent = await fs.readFile(promptPath, 'utf-8');
        summary.promptPreview =
          promptContent.slice(0, 200) + (promptContent.length > 200 ? '...' : '');
      } catch {
        // May not exist
      }

      // Count transcript lines
      try {
        const transcriptPath = path.join(sessionDir, 'transcript.jsonl');
        const transcriptContent = await fs.readFile(transcriptPath, 'utf-8');
        summary.transcriptLineCount = transcriptContent.split('\n').filter(l => l.trim()).length;
      } catch {
        // May not exist
      }

      data.sessions.push(summary);
    }
  } catch {
    // Sessions dir may not exist
  }

  // List status file snapshots
  try {
    const snapshotsDir = path.join(dumpDir, 'status-file-snapshots');
    const snapshots = await fs.readdir(snapshotsDir);
    data.statusSnapshots = snapshots.filter(f => f.endsWith('.org')).sort();
  } catch {
    // Snapshots dir may not exist
  }

  return data;
}

/**
 * Formats collected data into a markdown summary.
 *
 * @param data - Collected dump data
 * @returns Markdown content
 */
function formatSummary(data: DumpData): string {
  const lines: string[] = [];

  // Header
  lines.push('# Loop Driver Execution Summary');
  lines.push('');
  lines.push(`Generated: ${new Date().toISOString()}`);
  lines.push('');

  // Overview
  lines.push('## Overview');
  lines.push('');

  if (data.config) {
    lines.push(`- **Workspace**: \`${data.config.workspace}\``);
    lines.push(`- **Prompt**: ${truncate(data.config.prompt, 100)}`);
    lines.push(`- **Agent**: ${data.config.agentType}`);
    lines.push(`- **Model**: ${data.config.model ?? '(agent default)'}`);
  }

  if (data.loopState) {
    lines.push(`- **Loop ID**: ${data.loopState.loopId}`);
    lines.push(`- **Final Phase**: ${data.loopState.phase}`);
    lines.push(`- **Iterations**: ${data.loopState.iteration}`);
    if (data.loopState.error) {
      lines.push(`- **Error**: ${data.loopState.error}`);
    }
  }

  lines.push('');

  // Strategy Selection
  if (data.startupDecision) {
    lines.push('## Strategy Selection');
    lines.push('');
    lines.push(`**Strategy**: ${data.startupDecision.strategy}`);
    lines.push('');
    lines.push('**Reasoning**:');
    lines.push('');
    lines.push(`> ${data.startupDecision.reasoning}`);
    lines.push('');

    if (data.startupDecision.planningHints) {
      lines.push('**Planning Hints**:');
      lines.push(
        `- Estimated Complexity: ${data.startupDecision.planningHints.estimatedComplexity}`,
      );
      if (data.startupDecision.planningHints.suggestedMilestones.length > 0) {
        lines.push('- Suggested Milestones:');
        for (const milestone of data.startupDecision.planningHints.suggestedMilestones) {
          lines.push(`  - ${milestone}`);
        }
      }
      if (data.startupDecision.planningHints.keyTechnicalChallenges?.length) {
        lines.push('- Key Technical Challenges:');
        for (const challenge of data.startupDecision.planningHints.keyTechnicalChallenges) {
          lines.push(`  - ${challenge}`);
        }
      }
      lines.push('');
    }

    if (data.startupDecision.researchQuestions?.length) {
      lines.push('**Research Questions**:');
      for (const q of data.startupDecision.researchQuestions) {
        lines.push(`- ${q}`);
      }
      lines.push('');
    }
  }

  // Phase Transitions
  if (data.stateTransitions.length > 0) {
    lines.push('## Phase Transitions');
    lines.push('');
    lines.push('| Time | From | To | Reason |');
    lines.push('|------|------|-----|--------|');

    for (const transition of data.stateTransitions) {
      const time = formatTimestamp(transition.timestamp);
      lines.push(
        `| ${time} | ${transition.from} | ${transition.to} | ${truncate(transition.reason, 50)} |`,
      );
    }
    lines.push('');
  }

  // Sessions
  if (data.sessions.length > 0) {
    lines.push('## Sessions');
    lines.push('');

    for (const session of data.sessions) {
      const role = session.metadata?.role ?? 'unknown';
      const iteration = session.metadata?.iteration ?? 0;
      const status = session.result?.status ?? 'in_progress';
      const statusEmoji = getStatusEmoji(status);

      lines.push(`### ${session.dirName}`);
      lines.push('');
      lines.push(`- **Role**: ${role}`);
      lines.push(`- **Iteration**: ${iteration}`);
      lines.push(`- **Status**: ${statusEmoji} ${status}`);
      lines.push(`- **Transcript Events**: ${session.transcriptLineCount}`);

      if (session.promptPreview) {
        lines.push('');
        lines.push('**Prompt Preview**:');
        lines.push('```');
        lines.push(session.promptPreview);
        lines.push('```');
      }

      if (session.result?.error) {
        lines.push('');
        lines.push(`**Error**: ${session.result.error}`);
      }

      lines.push('');
    }
  }

  // Status File Snapshots
  if (data.statusSnapshots.length > 0) {
    lines.push('## Status File Snapshots');
    lines.push('');
    for (const snapshot of data.statusSnapshots) {
      lines.push(`- \`${snapshot}\``);
    }
    lines.push('');
  }

  // API Traffic Statistics
  lines.push('## API Traffic');
  lines.push('');
  lines.push(`- **Requests**: ${data.apiRequestCount}`);
  lines.push(`- **Responses**: ${data.apiResponseCount}`);
  lines.push(`- **SSE Events**: ${data.sseEventCount}`);
  lines.push('');

  // Files Reference
  lines.push('## Files Reference');
  lines.push('');
  lines.push('| File | Description |');
  lines.push('|------|-------------|');
  lines.push('| `task-config.json` | Task configuration and prompt |');
  lines.push('| `startup-decision.json` | Start-Up Agent strategy selection |');
  lines.push('| `loop-state.json` | Final loop state |');
  lines.push('| `loop-state-log.jsonl` | State machine transitions |');
  lines.push('| `api-traffic/requests.jsonl` | All REST API requests |');
  lines.push('| `api-traffic/responses.jsonl` | All REST API responses |');
  lines.push('| `api-traffic/sse-events.jsonl` | All SSE events |');
  lines.push('| `sessions/` | Session prompts, transcripts, results |');
  lines.push('| `status-file-snapshots/` | Status file progression |');
  lines.push('| `feedback-requests/` | Feedback requests and responses |');
  lines.push('');

  // Footer
  lines.push('---');
  lines.push('');
  lines.push('*This summary was auto-generated by the Loop Driver.*');

  return lines.join('\n');
}

// =============================================================================
// Helpers
// =============================================================================

/**
 * Truncates a string to a maximum length.
 */
function truncate(text: string, maxLength: number): string {
  if (text.length <= maxLength) return text;
  return text.slice(0, maxLength - 3) + '...';
}

/**
 * Formats an ISO timestamp as a short time string.
 */
function formatTimestamp(isoTimestamp: string): string {
  try {
    const date = new Date(isoTimestamp);
    return date.toISOString().slice(11, 19); // HH:MM:SS
  } catch {
    return isoTimestamp;
  }
}

/**
 * Gets an emoji indicator for a session status.
 */
function getStatusEmoji(status: string): string {
  switch (status) {
    case 'completed':
      return '[OK]';
    case 'failed':
      return '[FAIL]';
    case 'cancelled':
      return '[CANCELLED]';
    case 'stopped':
      return '[STOPPED]';
    case 'running':
      return '[RUNNING]';
    default:
      return '[?]';
  }
}

/**
 * Reads and summarizes a SUMMARY.md file.
 *
 * @param dumpDir - Path to the dump directory
 * @returns Summary content or null if not found
 */
export async function readSummary(dumpDir: string): Promise<string | null> {
  try {
    const summaryPath = path.join(dumpDir, 'SUMMARY.md');
    return await fs.readFile(summaryPath, 'utf-8');
  } catch {
    return null;
  }
}
