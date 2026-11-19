/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PLANNING execution strategy implementation.
 *
 * The PLANNING strategy is designed for complex tasks requiring structured
 * development with milestones. It implements the full 4-step execution loop:
 *
 * Flow:
 * 1. Create or load status.org file
 * 2. Enter main loop:
 *    a. Implementation Agent works on current milestone
 *    b. Coordinator reviews and selects reviewers
 *    c. Review Agents run (sequential for now)
 *    d. Supervisor decides next action
 * 3. Handle supervisor decisions:
 *    - CONTINUE_DEVELOPMENT: loop back to step 2a
 *    - NEW_REVIEW_ROUND: loop back to step 2c
 *    - MILESTONE_COMPLETE: advance to next milestone, loop to 2a
 *    - DEVELOPMENT_COMPLETE: exit with success
 *
 * @see specs/Long-Horizon-Task-Execution.md
 * @see specs/Long-Horizon-Loop-Driver.status.org - M15 milestone
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import {
  parseStatusFileFromPath,
  getCurrentMilestone,
  findFirstIncompleteMilestone,
  isMilestoneIncomplete,
  writeStatusFileToPath,
  setCurrentMilestoneInFile,
  setMilestoneStatusInFile,
  updateDocumentProperties,
  updateMilestone,
  type StatusFile,
  type Milestone,
} from '@agent-harbor/milestones-file';
import { collectSessionEventsWithStatusFallback } from '../session-events.js';
import { buildPlanningPrompt } from '../prompts/planning-prompt.js';
import { ADDRESSED_LINE_RULE, formatDeliverableLines } from '../prompts/deliverables.js';
import { renderSynthesizerPrompt } from '../prompts/synthesizer-prompt.js';
import {
  readLearnedContext,
  renderLearnedContextSection,
  LEARNED_CONTEXT_RELATIVE_PATH,
  LEARNED_CONTEXT_DEFAULT_MAX_TOKENS,
} from '../learned-context.js';
import { appendProcessObservation, computeMetrics, type TranscriptEvent } from '../meta-review.js';
import { recordStatusFileSnapshotFromPath } from '../status-file-snapshot.js';
import { SupervisorDecision } from '../types.js';
import { z } from 'zod';
import type {
  ExecutionStrategy,
  StrategyExecutionContext,
  StrategyResult,
  SessionRole,
  CreateTaskRequest,
  Strategy,
  SpawnSubSessionRequest,
} from '../types.js';
import { buildAgentSettingsFields, parseAcpCmd, buildExecutionModeFields } from './utils.js';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);

/**
 * Announce a milestone the supervisor just accepted on the agent notification
 * channel, as `workflow.milestone_landed`
 * (`specs/Agent-Notification-Channel.md` § "2. Progress from sessions this
 * agent spawned").
 *
 * Every engine loop mode closes a milestone through `ah review milestone`,
 * which announces it itself. This native strategy records an accepted
 * milestone as completed on its supervisor's decision instead, so it hands
 * the boundary to `ah milestone announce`, which publishes only for a
 * milestone the file records as completed and resolves the recipient from the
 * environment this process inherited from `ah implement` — the agent that
 * launched the workflow. `AH_BIN` is set by `ah implement` to its own binary;
 * a driver started any other way announces nothing.
 *
 * Best-effort: the milestone is accepted whether or not the announcement
 * lands, and a failure is logged rather than thrown, because failing a
 * campaign over a notification would be worse than the silence it replaces.
 *
 * @returns whether the announcement command succeeded.
 */
export async function announceLandedMilestone(
  statusFilePath: string,
  milestoneId: string,
  log: (message: string) => void,
  run: (file: string, args: string[]) => Promise<unknown> = (file, args) =>
    execFileAsync(file, args),
  ahBinary: string | undefined = process.env['AH_BIN'],
): Promise<boolean> {
  // `ah implement` exports its own binary as `AH_BIN` when it launches this
  // driver. Without it the driver was not launched by a workflow that has a
  // supervisor to tell — a bare `node dist/cli.js` run, or a test — and an
  // `ah` found on PATH could be any installation.
  if (!ahBinary) {
    log(
      `Milestone ${milestoneId} accepted; not announced (AH_BIN is unset: not launched by ah implement)`,
    );
    return false;
  }
  try {
    await run(ahBinary, ['milestone', 'announce', milestoneId, statusFilePath]);
    return true;
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    log(
      `Announcing milestone ${milestoneId} on the notification channel failed (non-fatal): ${message}`,
    );
    return false;
  }
}
const INTERNAL_SCENARIO_ROLE_KEY = 'scenarioRole';
const AGENT_OUTPUTS_RELATIVE_DIR = '.ah/loop-state/agent-outputs';

// =============================================================================
// Types
// =============================================================================

/**
 * Result from a single phase execution.
 *
 * Exported so SmartLoopStrategy can reference it in the onAfterImplementationPhase hook.
 */
export interface PhaseResult {
  success: boolean;
  sessionId: string;
  status: string;
  output?: string | undefined;
  error?: string | undefined;
  /** Captured SSE events from the session — populated for the implementation phase
   *  so the meta-review metrics extractor can analyse the transcript. */
  events?: unknown[] | undefined;
}

function normalizeScenarioRolePart(value: string): string {
  return value
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '_')
    .replace(/^_+|_+$/g, '');
}

function milestoneScenarioRole(role: string, milestone: Milestone, iteration?: number): string {
  const base = `${normalizeScenarioRolePart(role)}_${normalizeScenarioRolePart(milestone.id)}`;
  return iteration === undefined ? base : `${base}_iter${iteration}`;
}

function reviewerScenarioRole(
  reviewerType: string,
  milestone: Milestone,
  iteration?: number,
): string {
  const base = `reviewer_${normalizeScenarioRolePart(reviewerType)}_${normalizeScenarioRolePart(milestone.id)}`;
  return iteration === undefined ? base : `${base}_iter${iteration}`;
}

function parseAcpCmdForScenarioRole(
  command: string,
  scenarioRole: string,
): { binary: string; args: string[] } {
  const parsed = parseAcpCmd(command);
  const binaryName = path.basename(parsed.binary).toLowerCase();
  if (binaryName !== 'mock-agent' && binaryName !== 'mock-agent.exe') {
    return parsed;
  }

  const args: string[] = [];
  for (let index = 0; index < parsed.args.length; index += 1) {
    const arg = parsed.args[index];
    if (!arg) {
      continue;
    }
    if (arg === '--role') {
      index += 1;
      continue;
    }
    if (arg.startsWith('--role=')) {
      continue;
    }
    args.push(arg);
  }

  args.push('--role', scenarioRole);
  return { binary: parsed.binary, args };
}

async function fileExists(filePath: string): Promise<boolean> {
  try {
    await fs.access(filePath);
    return true;
  } catch {
    return false;
  }
}

interface AgentOutputPath {
  relative: string;
  absolute: string;
}

function resolveWorkspaceRelativePath(workspace: string, relativePath: string): string {
  const workspaceRoot = path.resolve(workspace);
  const absolute = path.resolve(workspaceRoot, relativePath);
  const relativeToRoot = path.relative(workspaceRoot, absolute);

  if (relativeToRoot.startsWith('..') || path.isAbsolute(relativeToRoot)) {
    throw new Error(`Loop-driver output path escapes workspace: ${relativePath}`);
  }

  return absolute;
}

function agentOutputPath(workspace: string, fileName: string): AgentOutputPath {
  const relative = path.posix.join(AGENT_OUTPUTS_RELATIVE_DIR, fileName);
  return {
    relative,
    absolute: resolveWorkspaceRelativePath(workspace, relative),
  };
}

function coordinatorOutputPath(workspace: string, milestone: Milestone): AgentOutputPath {
  const milestoneId = normalizeScenarioRolePart(milestone.id) || 'milestone';
  return agentOutputPath(workspace, `${milestoneId}_coordinator_output.json`);
}

function reviewerOutputPath(
  workspace: string,
  reviewerType: string,
  milestone: Milestone,
): AgentOutputPath {
  const milestoneId = normalizeScenarioRolePart(milestone.id) || 'milestone';
  const reviewerId = normalizeScenarioRolePart(reviewerType) || 'reviewer';
  return agentOutputPath(workspace, `${milestoneId}_reviewer_${reviewerId}_output.json`);
}

function supervisorDecisionPath(workspace: string, milestone: Milestone): AgentOutputPath {
  const milestoneId = normalizeScenarioRolePart(milestone.id) || 'milestone';
  return agentOutputPath(workspace, `${milestoneId}_supervisor_decision.json`);
}

/**
 * Coordinator output with reviewer selection.
 */
interface CoordinatorOutput {
  selectedReviewers: string[];
  reasoning: string;
  abandoned?: boolean;
  abandonmentReason?: string;
}

/**
 * Reviewer output following Shared Review Harness schema.
 */
interface ReviewerOutput {
  reviewerType: string;
  fixesApplied: string[];
  blockingIssues: string[];
  warnings: string[];
}

/**
 * Supervisor output with decision.
 */
interface SupervisorOutput {
  decision: SupervisorDecision;
  reasoning: string;
  statusUpdates?: {
    deliverablesCompleted?: number[] | undefined;
    verificationStatus?: Record<string, 'passing' | 'failing'> | undefined;
    notes?: string | undefined;
  };
}

const SupervisorStatusUpdatesSchema = z.strictObject({
  deliverablesCompleted: z.array(z.number().int().nonnegative()).optional(),
  verificationStatus: z.record(z.string(), z.enum(['passing', 'failing'])).optional(),
  notes: z.string().optional(),
});

const SupervisorOutputSchema = z.strictObject({
  decision: SupervisorDecision,
  reasoning: z.string().trim().min(1),
  statusUpdates: SupervisorStatusUpdatesSchema.optional(),
});

const DEFAULT_REVIEWERS = ['code-quality'] as const;

type PlanningWorkPhase = 'implementation' | 'coordination' | 'review' | 'supervision';

// =============================================================================
// PLANNING Strategy Implementation
// =============================================================================

/**
 * PLANNING execution strategy.
 *
 * Executes the full 4-step loop with status file management.
 * Best suited for complex, multi-milestone projects.
 *
 * @example
 * ```typescript
 * const strategy = new PlanningStrategy();
 * const result = await strategy.execute(context);
 * ```
 */
export class PlanningStrategy implements ExecutionStrategy {
  // Typed as the full `Strategy` union (not the `'PLANNING'` literal) so that
  // subclasses such as `SmartLoopStrategy` can override it with another strategy
  // id (e.g. `'SMART'`) without violating the base type. Instances constructed
  // directly are still `'PLANNING'`.
  readonly name: Strategy = 'PLANNING';

  /**
   * Executes the PLANNING strategy.
   *
   * @param context - Strategy execution context
   * @returns Strategy execution result
   */
  async execute(context: StrategyExecutionContext): Promise<StrategyResult> {
    const { config, decision, log, transitionTo, recorder } = context;
    const persistedPhaseAtEntry = context.state.phase;

    log('Executing PLANNING strategy');

    if (persistedPhaseAtEntry === 'completed' || persistedPhaseAtEntry === 'failed') {
      log(`PLANNING strategy will not re-enter terminal ${persistedPhaseAtEntry} state`);
      return {
        success: persistedPhaseAtEntry === 'completed',
        decision: persistedPhaseAtEntry === 'completed' ? 'DEVELOPMENT_COMPLETE' : null,
        summary: `PLANNING already ${persistedPhaseAtEntry}`,
        completedMilestones: [],
      };
    }

    // Log planning hints if available
    if (decision.planningHints) {
      log(`Planning hints - Complexity: ${decision.planningHints.estimatedComplexity}`);
      log(`Suggested milestones: ${decision.planningHints.suggestedMilestones.length}`);
      for (const milestone of decision.planningHints.suggestedMilestones) {
        log(`  - ${milestone}`);
      }
    }

    // A recovered loop already has a durable active phase. Re-entering through
    // `planning` would both discard that recovery signal and be an invalid
    // state-machine transition from implementation/review/supervision.
    if (persistedPhaseAtEntry === 'startup') {
      await transitionTo('planning', 'Starting planning phase');
    } else {
      log(`Resuming PLANNING strategy from persisted ${persistedPhaseAtEntry} phase`);
    }

    // Check for cancellation
    if (context.isCancelled()) {
      await transitionTo('failed', 'Loop cancelled during planning');
      return {
        success: false,
        decision: null,
        summary: 'Loop cancelled during planning phase',
        completedMilestones: [],
      };
    }

    // Step 1: Load or create status file
    let statusFile: StatusFile | null = null;
    const statusFilePath = this.findStatusFilePath(config);

    try {
      if (config.statusFilePath || (await fileExists(statusFilePath))) {
        try {
          statusFile = await parseStatusFileFromPath(statusFilePath);
          if (persistedPhaseAtEntry === 'startup' || !context.state.currentMilestone) {
            await context.setCurrentMilestone(statusFile.document.currentMilestone);
          }
          log(`Loaded status file, current milestone: ${statusFile.document.currentMilestone}`);

          // Record initial snapshot
          if (recorder) {
            await recordStatusFileSnapshotFromPath(recorder, statusFilePath, 'initial', statusFile);
          }
        } catch (error) {
          log(`Status file not found or parse error: ${error}`);
        }
      }

      // If no status file exists, create one via planning session
      if (!statusFile) {
        // M14 design (commit 648cc73c7) moved strategy/plan selection to the
        // manager agent which runs BEFORE the loop driver. In that model the
        // loop driver receives a `--strategy` decision and the manager has
        // already shaped the work in the user prompt. Spawning a separate
        // planning session inside the loop driver is therefore an expensive
        // no-op for most managed runs, AND it produces a long planning prompt
        // that is dispatched to whichever agent CLI the manager chose. In
        // mock-scenario tests with role filtering the planning session
        // matches zero events and writes nothing; in real production runs
        // the planning agent often duplicates work the manager already did.
        //
        // To keep the pipeline fast and predictable we now synthesize a
        // minimal single-milestone status file directly from the user prompt
        // whenever the workspace doesn't already have one. The
        // implementation/coordinator/reviewer/supervisor sessions still run
        // exactly as the spec requires — they just operate on the prompt
        // directly rather than waiting for a redundant planning round-trip.
        //
        // Scenarios that genuinely need multi-milestone planning supply
        // `--milestones-file <path>` to the loop driver (which pre-creates the
        // status file) or commit a `.status.org` into the workspace before
        // invoking the loop.
        log('No status file found, synthesizing single-milestone fallback');
        statusFile = await this.synthesizeFallbackStatusFile(context, statusFilePath);

        if (!statusFile) {
          await context.setError('Failed to create status file');
          await transitionTo('failed', 'Failed to create status file');
          return {
            success: false,
            decision: null,
            summary: 'PLANNING failed: could not create status file',
            completedMilestones: [],
          };
        }

        await context.setCurrentMilestone(statusFile.document.currentMilestone);
        log(`Created status file with ${statusFile.milestones.length} milestones`);
      }

      // Step 2: Execute the main loop
      return await this.executeMainLoop(context, statusFile, statusFilePath);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      await context.setError(message);
      log(`Error in PLANNING execution: ${message}`);
      await transitionTo('failed', message);

      return {
        success: false,
        decision: null,
        summary: `PLANNING failed: ${message}`,
        completedMilestones: [],
      };
    }
  }

  /**
   * Creates a status file using a planning session.
   *
   * @param context - Strategy execution context
   * @param statusFilePath - Path where the status file should be created
   * @returns Created status file or null if failed
   */
  private async createStatusFile(
    context: StrategyExecutionContext,
    statusFilePath: string,
  ): Promise<StatusFile | null> {
    const { config, decision, apiClient, recorder, log, emit } = context;

    // Build planning prompt
    const prompt = buildPlanningPrompt({
      taskPrompt: config.prompt,
      planningHints: decision.planningHints,
      workspace: config.workspace,
      statusFilePath,
    });

    const sessionId = await this.createSessionForRole(context, 'planning', prompt);
    if (!sessionId) {
      throw new Error('No session ID returned from planning task creation');
    }

    await context.setActiveSessionId(sessionId);
    await context.addSessionId(sessionId);

    emit({
      type: 'session_start',
      loopId: context.state.loopId,
      sessionId,
      role: 'planning',
      iteration: context.state.iteration,
      timestamp: new Date(),
    });

    // Record session
    let sessionDir: string | undefined;
    if (recorder) {
      sessionDir = await recorder.startSession(sessionId, 'planning', context.state.iteration);
      await recorder.recordSessionPrompt(sessionDir, prompt);
    }

    // Wait for completion
    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
      eventsUrl,
      sessionId,
      timeoutMs: config.sessionTimeoutMs,
      signal: context.abortSignal,
      getSession: id => apiClient.getSession(id),
      cancelSession: id => apiClient.cancelSession(id),
      log: context.log,
    });

    await context.setActiveSessionId(null);

    emit({
      type: 'session_end',
      loopId: context.state.loopId,
      sessionId,
      role: 'planning',
      status: finalStatus,
      timestamp: new Date(),
    });

    // Record events
    if (recorder && sessionDir) {
      for (const event of events) {
        await recorder.recordSseEvent(event);
        await recorder.recordSessionTranscriptEvent(sessionDir, event);
      }
      await recorder.endSession(sessionDir, {
        sessionId,
        role: 'planning',
        iteration: context.state.iteration,
        status: finalStatus,
        startedAt: new Date().toISOString(),
        endedAt: new Date().toISOString(),
      });
    }

    if (finalStatus !== 'completed') {
      log(`Planning session failed with status: ${finalStatus}`);
      return null;
    }

    // Read the created status file
    try {
      const statusFile = await parseStatusFileFromPath(statusFilePath);

      // Record snapshot
      if (recorder) {
        await recordStatusFileSnapshotFromPath(
          recorder,
          statusFilePath,
          'after-planning',
          statusFile,
        );
      }

      return statusFile;
    } catch (error) {
      log(`Failed to read created status file: ${error}`);
      return null;
    }
  }

  /**
   * Synthesizes a minimal single-milestone status file from the user prompt
   * and writes it to disk. Used as a fallback when the planning agent does not
   * write a `.status.org` file (e.g. mock scenarios that delegate strategy
   * selection to a manager agent, or real planning agents that fail to follow
   * the prompt instructions).
   *
   * The synthesized file contains exactly one milestone derived from the user
   * prompt. The implementation/coordinator/reviewer/supervisor pipeline will
   * then run once against this milestone — sufficient for single-task
   * scenarios while still exercising the full multi-role orchestration.
   *
   * @param context - Strategy execution context
   * @param statusFilePath - Path to write the synthesized status file
   * @returns The synthesized StatusFile, or null if writing failed
   */
  private async synthesizeFallbackStatusFile(
    context: StrategyExecutionContext,
    statusFilePath: string,
  ): Promise<StatusFile | null> {
    const { config, recorder, log } = context;
    const today = new Date().toISOString().slice(0, 10);
    const promptSummary = config.prompt.trim().split(/\s+/).slice(0, 12).join(' ');
    const milestoneId = 'M1';

    const statusFile: StatusFile = {
      title: 'Synthesized Single-Task Plan',
      document: {
        nextSteps: `Execute ${milestoneId}`,
        lastUpdated: today,
        currentMilestone: milestoneId,
      },
      introduction: {
        initiativeGoals: promptSummary || 'Implement the requested change',
        relatedSpecs: [],
        content:
          'This status file was synthesized by the loop driver because the planning agent ' +
          'did not write one. It contains a single milestone derived from the user prompt; ' +
          'the implementation/coordinator/reviewer/supervisor pipeline will run once against it.',
      },
      milestones: [
        {
          id: milestoneId,
          name: promptSummary || 'Single-task implementation',
          status: 'in_progress',
          deliverables: [
            {
              description: config.prompt.trim() || 'Implement the requested change',
              completed: false,
            },
          ],
          verification: [],
          implementationDetails: '',
          keySourceFiles: [],
          outstandingTasks: [],
        },
      ],
    };

    try {
      await writeStatusFileToPath(statusFilePath, statusFile);
    } catch (error) {
      log(`Failed to write synthesized status file: ${error}`);
      return null;
    }

    if (recorder) {
      try {
        await recordStatusFileSnapshotFromPath(
          recorder,
          statusFilePath,
          'synthesized-fallback',
          statusFile,
        );
      } catch {
        // Snapshot is best-effort
      }
    }

    return statusFile;
  }

  /**
   * Hook fired after each implementation phase, before coordination.
   *
   * Base implementation is a no-op (PLANNING strategy behavior is unchanged).
   * SmartLoopStrategy overrides this to run the Manager heartbeat decision,
   * delivering a continue/steer via `ah session prompt` or answering a parked
   * question via `ah feedback respond`.
   *
   * Any error thrown here is caught by the caller and logged as non-fatal so
   * a heartbeat failure never blocks the implementation loop.
   *
   * @see milestones/Adaptive-Execution-Loops.milestones.org M4
   */

  protected async onAfterImplementationPhase(
    _context: StrategyExecutionContext,
    _implResult: PhaseResult,
    _milestone: Milestone,
  ): Promise<void> {
    // no-op for PLANNING; SmartLoopStrategy overrides
  }

  /**
   * Executes the main 4-step loop.
   *
   * @param context - Strategy execution context
   * @param statusFile - Current status file
   * @param statusFilePath - Path to the status file
   * @returns Strategy result
   */
  private async executeMainLoop(
    context: StrategyExecutionContext,
    statusFile: StatusFile,
    statusFilePath: string,
  ): Promise<StrategyResult> {
    const { config, log, transitionTo, recorder } = context;

    let currentStatusFile = statusFile;
    const completedMilestones: string[] = [];
    let lastDecision: SupervisorDecision | null = null;
    // Read the recovery cursor after the optional startup -> planning
    // transition. Strategy contexts expose the driver's live state, so this is
    // the exact phase the state machine just persisted.
    const persistedPhase = context.state.phase;
    const persistedMilestoneId = context.state.currentMilestone;
    const persistedWorkPhase: PlanningWorkPhase | null =
      persistedPhase === 'implementation' ||
      persistedPhase === 'coordination' ||
      persistedPhase === 'review' ||
      persistedPhase === 'supervision'
        ? persistedPhase
        : null;
    let currentMilestone =
      (persistedWorkPhase || persistedPhase === 'paused') && persistedMilestoneId
        ? currentStatusFile.milestones.find(milestone => milestone.id === persistedMilestoneId)
        : undefined;
    let selectedReviewers: string[] = [];
    let reviewOutputs: ReviewerOutput[] = [];
    let implementationResult: PhaseResult | null =
      persistedPhase === 'coordination'
        ? {
            success: true,
            sessionId: context.state.sessionIds.at(-1) ?? '',
            status: 'completed before loop-driver recovery',
          }
        : null;
    let nextPhase: PlanningWorkPhase = persistedWorkPhase ?? 'implementation';
    let nextPhaseAlreadyPersisted = persistedWorkPhase !== null;

    if (
      (persistedWorkPhase || persistedPhase === 'paused') &&
      (!persistedMilestoneId || !currentMilestone)
    ) {
      throw new Error(
        `Cannot recover ${persistedPhase} phase: persisted milestone ` +
          `${persistedMilestoneId ?? '<missing>'} is not present in the status file`,
      );
    }

    if ((persistedPhase === 'review' || persistedPhase === 'supervision') && currentMilestone) {
      selectedReviewers = (await this.readCoordinatorOutput(config.workspace, currentMilestone))
        .selectedReviewers;
    }

    if (persistedPhase === 'supervision' && currentMilestone) {
      reviewOutputs = await this.readReviewerOutputs(
        config.workspace,
        selectedReviewers,
        currentMilestone,
      );
    }

    if (persistedPhase === 'paused') {
      // A recovered paused planning run represents an explicit operator resume
      // after human intervention. Restart implementation for the same owned
      // milestone; never re-select from potentially optimistic status markers.
      await transitionTo('implementation', `Resuming paused work on ${currentMilestone!.id}`);
      nextPhase = 'implementation';
      nextPhaseAlreadyPersisted = true;
    }

    // Main loop - iterate until completion or max iterations
    while (context.state.iteration < config.maxIterations) {
      // Check for cancellation
      if (context.isCancelled()) {
        await transitionTo('failed', 'Loop cancelled during iteration');
        return {
          success: false,
          decision: lastDecision,
          summary: `PLANNING cancelled after ${context.state.iteration} iterations`,
          completedMilestones,
        };
      }

      // Select from status markers only when no milestone is under active
      // supervision. Once selected, reloaded milestone data remains evidence,
      // but its status cannot release the milestone: only an accepted
      // MILESTONE_COMPLETE or DEVELOPMENT_COMPLETE decision may do that.
      // This keeps an explicit CONTINUE_DEVELOPMENT / NEW_REVIEW_ROUND
      // authoritative when an earlier agent optimistically marked the
      // milestone complete before supervisor acceptance.
      const selectingMilestone = !currentMilestone;
      if (selectingMilestone) {
        currentMilestone = getCurrentMilestone(currentStatusFile);
        if (!currentMilestone || !isMilestoneIncomplete(currentMilestone)) {
          const nextIncomplete = findFirstIncompleteMilestone(currentStatusFile);
          if (nextIncomplete && nextIncomplete.id !== currentMilestone?.id) {
            if (currentMilestone) {
              log(
                `Current milestone ${currentMilestone.id} is already complete; ` +
                  `skipping to first incomplete milestone ${nextIncomplete.id}`,
              );
            }
            // Advance both the in-memory document pointer and the durable
            // context pointer to the selected incomplete milestone.
            currentStatusFile = updateDocumentProperties(currentStatusFile, {
              currentMilestone: nextIncomplete.id,
            });
            // Surgical write: only the `:current_milestone:` pointer changes on
            // disk; all other (human-authored) content is preserved byte-for-byte.
            // A full re-serialization here would strip org emphasis and drop
            // properties like `:depends_on:` that the ordering logic relies on.
            await this.persistCurrentMilestonePointer(
              statusFilePath,
              currentStatusFile,
              nextIncomplete.id,
            );
            await context.setCurrentMilestone(nextIncomplete.id);
            currentMilestone = nextIncomplete;
          }
        }
      }
      if (!currentMilestone || (selectingMilestone && !isMilestoneIncomplete(currentMilestone))) {
        log('No incomplete milestone found, development complete');
        // The formal graph intentionally has no planning -> completed edge.
        // Cross the implementation boundary without launching a session, then
        // terminate through the legal implementation -> completed edge.
        if (persistedPhase === 'planning') {
          await transitionTo('implementation', 'No incomplete milestones require execution');
        }
        await transitionTo('completed', 'All milestones were already completed');
        return {
          success: true,
          decision: 'DEVELOPMENT_COMPLETE',
          summary: `PLANNING completed all milestones in ${context.state.iteration + 1} iterations`,
          completedMilestones,
        };
      }

      log(`Starting iteration ${context.state.iteration + 1} for milestone ${currentMilestone.id}`);

      // Emit iteration start event
      context.emit({
        type: 'iteration_start',
        loopId: context.state.loopId,
        iteration: context.state.iteration,
        milestone: currentMilestone.id,
        timestamp: new Date(),
      });

      if (nextPhase === 'implementation') {
        // Step 2a: Implementation Agent. Supervisor decisions transition to
        // their next phase immediately so that the directive is durable before
        // another loop pass begins; consume that already-persisted transition
        // instead of attempting an invalid self-transition here.
        if (nextPhaseAlreadyPersisted) {
          nextPhaseAlreadyPersisted = false;
        } else {
          await transitionTo('implementation', `Working on ${currentMilestone.id}`);
        }
        implementationResult = await this.executeImplementationPhase(
          context,
          currentMilestone,
          currentStatusFile,
        );

        if (!implementationResult.success) {
          log(`Implementation phase failed: ${implementationResult.error}`);
          // Continue to coordinator to assess the situation
        }

        // Smart-loop hook (M4): Manager heartbeat fires here when the strategy
        // overrides onAfterImplementationPhase (e.g. SmartLoopStrategy). The
        // base PlanningStrategy no-op keeps PLANNING behavior identical.
        try {
          await this.onAfterImplementationPhase(context, implementationResult, currentMilestone);
        } catch (err) {
          log(
            `Manager heartbeat failed (non-fatal, loop continues): ` +
              `${err instanceof Error ? err.message : String(err)}`,
          );
        }

        // Process meta-review (Enhancement 3) — best-effort, non-fatal.
        // Computes objective metrics from this iteration's transcript and
        // appends them to .ah/process-observations.md.
        if (implementationResult.sessionId && implementationResult.events) {
          try {
            const metrics = computeMetrics({
              iterationId: `${currentMilestone.id}-iter-${context.state.iteration + 1}`,
              sessionId: implementationResult.sessionId,
              finalStatus: implementationResult.status,
              events: implementationResult.events as TranscriptEvent[],
            });
            await appendProcessObservation(config.workspace, metrics);
          } catch (err) {
            log(
              `Meta-review metrics step failed (non-fatal): ` +
                `${err instanceof Error ? err.message : String(err)}`,
            );
          }
        }

        // Record status file snapshot after implementation
        if (recorder) {
          try {
            await recordStatusFileSnapshotFromPath(
              recorder,
              statusFilePath,
              `iter-${context.state.iteration}-impl`,
            );
          } catch {
            // Status file might not have been updated
          }
        }
        // Reload status file in case the agent updated it. This is separate from
        // snapshot recording so split-directory inputs are not skipped by EISDIR.
        try {
          currentStatusFile = await parseStatusFileFromPath(statusFilePath);
          currentMilestone =
            currentStatusFile.milestones.find(milestone => milestone.id === currentMilestone?.id) ??
            currentMilestone;
        } catch {
          // Status file might not have been updated
        }

        // Check for cancellation
        if (context.isCancelled()) {
          await transitionTo('failed', 'Loop cancelled after implementation');
          return {
            success: false,
            decision: null,
            summary: `PLANNING cancelled after implementation in iteration ${context.state.iteration + 1}`,
            completedMilestones,
          };
        }

        reviewOutputs = [];
        nextPhase = 'coordination';
        nextPhaseAlreadyPersisted = false;
      }

      if (nextPhase === 'coordination') {
        // Step 2b: Coordinator Review Agent. A recovered coordination phase
        // uses the durable phase as its cursor and a minimal description of
        // the already-finished implementation session; it never re-runs the
        // implementation merely to reconstruct an in-memory PhaseResult.
        if (nextPhaseAlreadyPersisted) {
          nextPhaseAlreadyPersisted = false;
        } else {
          await transitionTo('coordination', 'Coordinator reviewing implementation');
        }
        implementationResult ??= {
          success: true,
          sessionId: context.state.sessionIds.at(-1) ?? '',
          status: 'completed before loop-driver recovery',
        };
        const coordResult = await this.executeCoordinationPhase(
          context,
          implementationResult,
          currentMilestone,
        );

        if (!coordResult.success) {
          log(`Coordination phase failed: ${coordResult.error}`);
          await context.incrementIteration();
          nextPhase = 'coordination';
          nextPhaseAlreadyPersisted = true;
          continue;
        }

        // Parse coordinator output
        const coordOutput = this.parseCoordinatorOutput(coordResult.output ?? '');

        if (coordOutput.abandoned) {
          log(`Coordinator signaled abandonment: ${coordOutput.abandonmentReason}`);
          await context.setError(`Abandoned: ${coordOutput.abandonmentReason}`);
          await transitionTo('failed', 'Task abandoned by coordinator');
          return {
            success: false,
            decision: 'ABANDONED',
            summary: `PLANNING abandoned: ${coordOutput.abandonmentReason}`,
            completedMilestones,
          };
        }
        selectedReviewers = coordOutput.selectedReviewers;
        nextPhase = 'review';
        nextPhaseAlreadyPersisted = false;
      }

      // Step 2c: Review Agents (sequential for M15)
      if (nextPhase === 'review') {
        if (nextPhaseAlreadyPersisted) {
          nextPhaseAlreadyPersisted = false;
        } else {
          await transitionTo(
            'review',
            selectedReviewers.length > 0 ? 'Running review agents' : 'No review agents selected',
          );
        }
        reviewOutputs = [];
        if (selectedReviewers.length > 0) {
          reviewOutputs = await this.executeReviewPhase(
            context,
            selectedReviewers,
            currentMilestone,
          );

          // Record status file snapshot after reviews
          if (recorder) {
            try {
              await recordStatusFileSnapshotFromPath(
                recorder,
                statusFilePath,
                `iter-${context.state.iteration}-review`,
              );
            } catch {
              // Status file might not have been updated
            }
          }
          try {
            currentStatusFile = await parseStatusFileFromPath(statusFilePath);
            currentMilestone =
              currentStatusFile.milestones.find(
                milestone => milestone.id === currentMilestone?.id,
              ) ?? currentMilestone;
          } catch {
            // Status file might not have been updated
          }
        } else {
          log('No reviewers selected, skipping review phase');
        }
        nextPhase = 'supervision';
        nextPhaseAlreadyPersisted = false;
      }

      // Check for cancellation
      if (context.isCancelled()) {
        await transitionTo('failed', 'Loop cancelled after reviews');
        return {
          success: false,
          decision: null,
          summary: `PLANNING cancelled after reviews in iteration ${context.state.iteration + 1}`,
          completedMilestones,
        };
      }

      // Step 2d: Supervisor Agent
      if (nextPhaseAlreadyPersisted) {
        nextPhaseAlreadyPersisted = false;
      } else {
        await transitionTo('supervision', 'Supervisor evaluating progress');
      }
      const supResult = await this.executeSupervisionPhase(
        context,
        currentMilestone,
        reviewOutputs,
        currentStatusFile,
      );

      if (!supResult.success) {
        log(`Supervision phase failed: ${supResult.error}`);
        await context.incrementIteration();
        nextPhase = 'supervision';
        nextPhaseAlreadyPersisted = true;
        continue;
      }

      // Only a schema-valid JSON decision may release active work. Missing,
      // malformed, free-form, or unknown output safely means more development,
      // including for synthesized single-task plans.
      const supOutput = this.parseSupervisorOutput(supResult.output ?? '');
      lastDecision = supOutput.decision;

      // Emit decision event
      context.emit({
        type: 'decision',
        loopId: context.state.loopId,
        decision: supOutput.decision,
        reasoning: supOutput.reasoning,
        timestamp: new Date(),
      });

      log(`Supervisor decision: ${supOutput.decision} - ${supOutput.reasoning}`);

      // Record status file snapshot after supervision
      if (recorder) {
        try {
          await recordStatusFileSnapshotFromPath(
            recorder,
            statusFilePath,
            `iter-${context.state.iteration}-sup`,
          );
        } catch {
          // Status file might not have been updated
        }
      }
      try {
        currentStatusFile = await parseStatusFileFromPath(statusFilePath);
        currentMilestone =
          currentStatusFile.milestones.find(milestone => milestone.id === currentMilestone?.id) ??
          currentMilestone;
      } catch {
        // Status file might not have been updated
      }

      // Handle supervisor decision
      switch (supOutput.decision) {
        case 'CONTINUE_DEVELOPMENT':
          log('Continuing development on current milestone');
          await context.incrementIteration();
          await transitionTo(
            'implementation',
            `Supervisor requested more development on ${currentMilestone.id}`,
            supOutput.decision,
          );
          implementationResult = null;
          selectedReviewers = [];
          reviewOutputs = [];
          nextPhase = 'implementation';
          nextPhaseAlreadyPersisted = true;
          break;

        case 'NEW_REVIEW_ROUND':
          log('Starting new review round');
          if (selectedReviewers.length === 0) {
            selectedReviewers = [...DEFAULT_REVIEWERS];
          }
          // Persist the exact reviewer set before the phase transition. A
          // restart from `review` can therefore execute a real review even
          // when the preceding coordinator selected zero reviewers.
          await this.writeCoordinatorOutput(
            config.workspace,
            currentMilestone,
            selectedReviewers,
            'Reviewer set persisted for supervisor-requested re-review',
          );
          reviewOutputs = [];
          await context.incrementIteration();
          await transitionTo(
            'review',
            `Supervisor requested another review round for ${currentMilestone.id}`,
            supOutput.decision,
          );
          nextPhase = 'review';
          nextPhaseAlreadyPersisted = true;
          break;

        case 'MILESTONE_COMPLETE': {
          log(`Milestone ${currentMilestone.id} completed`);
          completedMilestones.push(currentMilestone.id);

          // Run the Synthesizer between milestones to refresh
          // .ah/learned-context.md with conventions / worked-example SHAs /
          // pitfalls from this milestone. Best-effort — synthesizer failures
          // do not block milestone advancement (the next milestone simply
          // sees the prior learned-context, which is still useful).
          try {
            await this.executeSynthesizerPhase(context, currentMilestone);
          } catch (synthErr) {
            const synthMsg = synthErr instanceof Error ? synthErr.message : String(synthErr);
            log(`Synthesizer phase failed (non-fatal): ${synthMsg}`);
          }

          // Advance from the milestone the supervisor accepted, never from a
          // status-file pointer an earlier agent may have moved. Mirror only
          // the accepted status and next pointer to disk; wiki writes use the
          // milestone library's surgical page/index updater.
          const completedMilestoneId = currentMilestone.id;
          let acceptedStatus = updateMilestone(currentStatusFile, completedMilestoneId, {
            status: 'completed',
          });
          acceptedStatus = updateDocumentProperties(acceptedStatus, {
            currentMilestone: completedMilestoneId,
          });
          const acceptedIndex = acceptedStatus.milestones.findIndex(
            milestone => milestone.id === completedMilestoneId,
          );
          if (acceptedIndex < 0) {
            throw new Error(
              `Supervisor accepted missing milestone ${completedMilestoneId}; refusing to advance`,
            );
          }
          const orderedRemaining = [
            ...acceptedStatus.milestones.slice(acceptedIndex + 1),
            ...acceptedStatus.milestones.slice(0, Math.max(acceptedIndex, 0)),
          ];
          const nextMilestone = orderedRemaining.find(isMilestoneIncomplete);
          if (nextMilestone) {
            currentStatusFile = updateDocumentProperties(acceptedStatus, {
              currentMilestone: nextMilestone.id,
            });
            await this.persistAcceptedMilestone(
              statusFilePath,
              currentStatusFile,
              completedMilestoneId,
              nextMilestone.id,
              log,
            );
            await context.setCurrentMilestone(nextMilestone.id);
            log(`Advanced to milestone ${nextMilestone.id}`);

            // Record snapshot after milestone advance
            if (recorder) {
              await recordStatusFileSnapshotFromPath(
                recorder,
                statusFilePath,
                `milestone-${currentMilestone.id}-complete`,
                currentStatusFile,
              );
            }
            currentMilestone = undefined;
            implementationResult = null;
            selectedReviewers = [];
            reviewOutputs = [];
            await context.incrementIteration();
            await transitionTo(
              'implementation',
              `Supervisor accepted ${completedMilestoneId}; advancing to ${nextMilestone.id}`,
              supOutput.decision,
            );
            nextPhase = 'implementation';
            nextPhaseAlreadyPersisted = true;
          } else {
            // No more milestones
            currentStatusFile = acceptedStatus;
            await this.persistAcceptedMilestone(
              statusFilePath,
              currentStatusFile,
              completedMilestoneId,
              completedMilestoneId,
              log,
            );
            await transitionTo('completed', 'All milestones completed', supOutput.decision);
            return {
              success: true,
              decision: 'DEVELOPMENT_COMPLETE',
              summary: `PLANNING completed all ${completedMilestones.length} milestones`,
              completedMilestones,
            };
          }
          break;
        }

        case 'DEVELOPMENT_COMPLETE':
          log('Development complete');
          completedMilestones.push(currentMilestone.id);
          currentStatusFile = updateMilestone(currentStatusFile, currentMilestone.id, {
            status: 'completed',
          });
          currentStatusFile = updateDocumentProperties(currentStatusFile, {
            currentMilestone: currentMilestone.id,
          });
          await this.persistAcceptedMilestone(
            statusFilePath,
            currentStatusFile,
            currentMilestone.id,
            currentMilestone.id,
            log,
          );
          await transitionTo('completed', 'Development complete', supOutput.decision);
          return {
            success: true,
            decision: 'DEVELOPMENT_COMPLETE',
            summary: `PLANNING completed in ${context.state.iteration + 1} iterations`,
            completedMilestones,
          };

        case 'BLOCKED':
          log('Development blocked, needs human intervention');
          await context.setError('Blocked: requires human intervention');
          await transitionTo('paused', 'Development blocked', supOutput.decision);
          return {
            success: false,
            decision: 'BLOCKED',
            summary: `PLANNING blocked: ${supOutput.reasoning}`,
            completedMilestones,
          };

        case 'ABANDONED':
          log('Development abandoned');
          await context.setError(`Abandoned: ${supOutput.reasoning}`);
          await transitionTo('failed', 'Development abandoned', supOutput.decision);
          return {
            success: false,
            decision: 'ABANDONED',
            summary: `PLANNING abandoned: ${supOutput.reasoning}`,
            completedMilestones,
          };
      }
    }

    // Max iterations reached
    log(`Max iterations (${config.maxIterations}) reached`);
    await transitionTo('failed', 'Max iterations reached');
    return {
      success: false,
      decision: lastDecision,
      summary: `PLANNING stopped after ${config.maxIterations} iterations`,
      completedMilestones,
    };
  }

  /**
   * Executes the implementation phase.
   */
  private async executeImplementationPhase(
    context: StrategyExecutionContext,
    milestone: Milestone,
    statusFile: StatusFile,
  ): Promise<PhaseResult> {
    const { config, apiClient, recorder, emit } = context;

    // Read learned-context once per implementation phase. It is rewritten
    // only at milestone boundaries by the Synthesizer, so within a milestone
    // each iteration sees the same content (cache-stable). An empty result
    // means no carry-forward (first milestone, or feature disabled).
    const learnedContext = await readLearnedContext(config.workspace);

    // Build implementation prompt
    const prompt = this.buildImplementationPrompt(
      config.prompt,
      milestone,
      statusFile,
      learnedContext,
    );

    const sessionId = await this.createSessionForRole(context, 'implementation', prompt, {
      [INTERNAL_SCENARIO_ROLE_KEY]: milestoneScenarioRole(
        'implementation',
        milestone,
        context.state.iteration,
      ),
    });
    if (!sessionId) {
      return { success: false, sessionId: '', status: 'failed', error: 'No session ID returned' };
    }

    await context.setActiveSessionId(sessionId);
    await context.addSessionId(sessionId);

    emit({
      type: 'session_start',
      loopId: context.state.loopId,
      sessionId,
      role: 'implementation',
      iteration: context.state.iteration,
      timestamp: new Date(),
    });

    let sessionDir: string | undefined;
    if (recorder) {
      sessionDir = await recorder.startSession(
        sessionId,
        'implementation',
        context.state.iteration,
      );
      await recorder.recordSessionPrompt(sessionDir, prompt);
    }

    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
      eventsUrl,
      sessionId,
      timeoutMs: config.sessionTimeoutMs,
      signal: context.abortSignal,
      getSession: id => apiClient.getSession(id),
      cancelSession: id => apiClient.cancelSession(id),
      log: context.log,
    });

    await context.setActiveSessionId(null);

    emit({
      type: 'session_end',
      loopId: context.state.loopId,
      sessionId,
      role: 'implementation',
      status: finalStatus,
      timestamp: new Date(),
    });

    if (recorder && sessionDir) {
      for (const event of events) {
        await recorder.recordSseEvent(event);
        await recorder.recordSessionTranscriptEvent(sessionDir, event);
      }
      await recorder.endSession(sessionDir, {
        sessionId,
        role: 'implementation',
        iteration: context.state.iteration,
        status: finalStatus,
        startedAt: new Date().toISOString(),
        endedAt: new Date().toISOString(),
      });
    }

    return {
      success: finalStatus === 'completed',
      sessionId,
      status: finalStatus,
      error: finalStatus !== 'completed' ? `Session ended with status: ${finalStatus}` : undefined,
      events,
    };
  }

  /**
   * Executes the coordination phase.
   */
  private async executeCoordinationPhase(
    context: StrategyExecutionContext,
    implResult: PhaseResult,
    milestone: Milestone,
  ): Promise<PhaseResult> {
    const { config, apiClient, recorder, emit } = context;

    // Build coordinator prompt
    const outputPath = coordinatorOutputPath(config.workspace, milestone);
    await fs.mkdir(path.dirname(outputPath.absolute), { recursive: true });
    await fs.rm(outputPath.absolute, { force: true });

    const prompt = this.buildCoordinatorPrompt(implResult, milestone, outputPath.relative);

    const sessionId = await this.createSessionForRole(context, 'coordinator', prompt, {
      [INTERNAL_SCENARIO_ROLE_KEY]: milestoneScenarioRole(
        'coordinator',
        milestone,
        context.state.iteration,
      ),
    });
    if (!sessionId) {
      return { success: false, sessionId: '', status: 'failed', error: 'No session ID returned' };
    }

    await context.setActiveSessionId(sessionId);
    await context.addSessionId(sessionId);

    emit({
      type: 'session_start',
      loopId: context.state.loopId,
      sessionId,
      role: 'coordinator',
      iteration: context.state.iteration,
      timestamp: new Date(),
    });

    let sessionDir: string | undefined;
    if (recorder) {
      sessionDir = await recorder.startSession(sessionId, 'coordinator', context.state.iteration);
      await recorder.recordSessionPrompt(sessionDir, prompt);
    }

    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
      eventsUrl,
      sessionId,
      timeoutMs: config.sessionTimeoutMs,
      signal: context.abortSignal,
      getSession: id => apiClient.getSession(id),
      cancelSession: id => apiClient.cancelSession(id),
      log: context.log,
    });

    await context.setActiveSessionId(null);

    emit({
      type: 'session_end',
      loopId: context.state.loopId,
      sessionId,
      role: 'coordinator',
      status: finalStatus,
      timestamp: new Date(),
    });

    if (recorder && sessionDir) {
      for (const event of events) {
        await recorder.recordSseEvent(event);
        await recorder.recordSessionTranscriptEvent(sessionDir, event);
      }
      await recorder.endSession(sessionDir, {
        sessionId,
        role: 'coordinator',
        iteration: context.state.iteration,
        status: finalStatus,
        startedAt: new Date().toISOString(),
        endedAt: new Date().toISOString(),
      });
    }

    // Try to read coordinator output
    let output: string | undefined;
    try {
      output = await fs.readFile(outputPath.absolute, 'utf-8');
    } catch {
      // Output file might not exist
    }

    return {
      success: finalStatus === 'completed',
      sessionId,
      status: finalStatus,
      output,
      error: finalStatus !== 'completed' ? `Session ended with status: ${finalStatus}` : undefined,
    };
  }

  /**
   * Executes the review phase with sequential reviewers.
   */
  private async executeReviewPhase(
    context: StrategyExecutionContext,
    reviewers: string[],
    milestone: Milestone,
  ): Promise<ReviewerOutput[]> {
    const outputs: ReviewerOutput[] = [];

    for (const reviewerType of reviewers) {
      const result = await this.executeReviewer(context, reviewerType, milestone);
      outputs.push(result);
    }

    return outputs;
  }

  /**
   * Executes a single reviewer.
   */
  private async executeReviewer(
    context: StrategyExecutionContext,
    reviewerType: string,
    milestone: Milestone,
  ): Promise<ReviewerOutput> {
    const { config, apiClient, recorder, emit, log } = context;

    log(`Running reviewer: ${reviewerType}`);

    // Build reviewer prompt
    const outputPath = reviewerOutputPath(config.workspace, reviewerType, milestone);
    await fs.mkdir(path.dirname(outputPath.absolute), { recursive: true });
    await fs.rm(outputPath.absolute, { force: true });

    const prompt = this.buildReviewerPrompt(reviewerType, milestone, outputPath.relative);

    const sessionId = await this.createSessionForRole(context, 'reviewer', prompt, {
      reviewerType,
      [INTERNAL_SCENARIO_ROLE_KEY]: reviewerScenarioRole(
        reviewerType,
        milestone,
        context.state.iteration,
      ),
    });
    if (!sessionId) {
      log(`No session ID returned for reviewer ${reviewerType}`);
      return this.invalidReviewerOutput(reviewerType, 'reviewer session returned no session ID');
    }

    await context.setActiveSessionId(sessionId);
    await context.addSessionId(sessionId);

    emit({
      type: 'session_start',
      loopId: context.state.loopId,
      sessionId,
      role: 'reviewer',
      iteration: context.state.iteration,
      timestamp: new Date(),
    });

    let sessionDir: string | undefined;
    if (recorder) {
      sessionDir = await recorder.startSession(sessionId, 'reviewer', context.state.iteration);
      await recorder.recordSessionPrompt(sessionDir, prompt);
    }

    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
      eventsUrl,
      sessionId,
      timeoutMs: config.sessionTimeoutMs,
      signal: context.abortSignal,
      getSession: id => apiClient.getSession(id),
      cancelSession: id => apiClient.cancelSession(id),
      log,
    });

    await context.setActiveSessionId(null);

    emit({
      type: 'session_end',
      loopId: context.state.loopId,
      sessionId,
      role: 'reviewer',
      status: finalStatus,
      timestamp: new Date(),
    });

    if (recorder && sessionDir) {
      for (const event of events) {
        await recorder.recordSseEvent(event);
        await recorder.recordSessionTranscriptEvent(sessionDir, event);
      }
      await recorder.endSession(sessionDir, {
        sessionId,
        role: 'reviewer',
        iteration: context.state.iteration,
        status: finalStatus,
        startedAt: new Date().toISOString(),
        endedAt: new Date().toISOString(),
      });
    }

    if (finalStatus !== 'completed') {
      log(`Reviewer ${reviewerType} failed with status: ${finalStatus}`);
      // A failed session's artifact is not valid review evidence. Removing it
      // also keeps restart recovery from trusting output produced by a session
      // that never reached the completed lifecycle state.
      await fs.rm(outputPath.absolute, { force: true });
      return this.invalidReviewerOutput(
        reviewerType,
        `reviewer session ended with status: ${finalStatus}`,
      );
    }

    // Try to read reviewer output
    try {
      const output = await fs.readFile(outputPath.absolute, 'utf-8');
      return this.parseReviewerOutput(output, reviewerType);
    } catch {
      return this.invalidReviewerOutput(reviewerType, 'missing reviewer output JSON');
    }
  }

  /**
   * Executes the supervision phase.
   */
  private async executeSupervisionPhase(
    context: StrategyExecutionContext,
    milestone: Milestone,
    reviewOutputs: ReviewerOutput[],
    _statusFile: StatusFile,
  ): Promise<PhaseResult> {
    const { config, apiClient, recorder, emit } = context;

    const decisionPath = supervisorDecisionPath(config.workspace, milestone);
    await fs.mkdir(path.dirname(decisionPath.absolute), { recursive: true });
    await fs.rm(decisionPath.absolute, { force: true });

    // Build supervisor prompt
    const prompt = this.buildSupervisorPrompt(
      milestone,
      reviewOutputs,
      _statusFile,
      decisionPath.relative,
    );

    const sessionId = await this.createSessionForRole(context, 'supervisor', prompt, {
      [INTERNAL_SCENARIO_ROLE_KEY]: milestoneScenarioRole(
        'supervisor',
        milestone,
        context.state.iteration,
      ),
    });
    if (!sessionId) {
      return { success: false, sessionId: '', status: 'failed', error: 'No session ID returned' };
    }

    await context.setActiveSessionId(sessionId);
    await context.addSessionId(sessionId);

    emit({
      type: 'session_start',
      loopId: context.state.loopId,
      sessionId,
      role: 'supervisor',
      iteration: context.state.iteration,
      timestamp: new Date(),
    });

    let sessionDir: string | undefined;
    if (recorder) {
      sessionDir = await recorder.startSession(sessionId, 'supervisor', context.state.iteration);
      await recorder.recordSessionPrompt(sessionDir, prompt);
    }

    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
      eventsUrl,
      sessionId,
      timeoutMs: config.sessionTimeoutMs,
      signal: context.abortSignal,
      getSession: id => apiClient.getSession(id),
      cancelSession: id => apiClient.cancelSession(id),
      log: context.log,
    });

    await context.setActiveSessionId(null);

    emit({
      type: 'session_end',
      loopId: context.state.loopId,
      sessionId,
      role: 'supervisor',
      status: finalStatus,
      timestamp: new Date(),
    });

    if (recorder && sessionDir) {
      for (const event of events) {
        await recorder.recordSseEvent(event);
        await recorder.recordSessionTranscriptEvent(sessionDir, event);
      }
      await recorder.endSession(sessionDir, {
        sessionId,
        role: 'supervisor',
        iteration: context.state.iteration,
        status: finalStatus,
        startedAt: new Date().toISOString(),
        endedAt: new Date().toISOString(),
      });
    }

    // Only the required decision artifact is authoritative. Transcript text is
    // intentionally not a fallback: an agent that printed otherwise-valid JSON
    // but failed to write the requested file has not satisfied the output gate.
    let output: string | undefined;
    try {
      output = await fs.readFile(decisionPath.absolute, 'utf-8');
    } catch {
      // Missing decision artifact is parsed conservatively below.
    }

    return {
      success: finalStatus === 'completed',
      sessionId,
      status: finalStatus,
      output,
      error: finalStatus !== 'completed' ? `Session ended with status: ${finalStatus}` : undefined,
    };
  }

  // ===========================================================================
  // Helper Methods
  // ===========================================================================

  /**
   * Finds the status file path.
   */
  private findStatusFilePath(config: StrategyExecutionContext['config']): string {
    if (config.statusFilePath) {
      return config.statusFilePath;
    }
    // Default to workspace/.status.org
    return path.join(config.workspace, '.status.org');
  }

  /**
   * Persists only the document pointer while preserving human-authored Org
   * content. Wiki status files need the library's page-aware surgical writer;
   * ordinary single-file plans use the narrower pointer helper.
   */
  private async persistCurrentMilestonePointer(
    statusFilePath: string,
    statusFile: StatusFile,
    milestoneId: string,
  ): Promise<void> {
    if (statusFile.wiki) {
      await writeStatusFileToPath(statusFilePath, statusFile);
      return;
    }
    await setCurrentMilestoneInFile(statusFilePath, milestoneId);
  }

  /**
   * Persists an accepted milestone status and optional next pointer surgically,
   * then announces the landed milestone (see {@link announceLandedMilestone}).
   */
  private async persistAcceptedMilestone(
    statusFilePath: string,
    statusFile: StatusFile,
    acceptedMilestoneId: string,
    nextMilestoneId: string | undefined,
    log: (message: string) => void,
  ): Promise<void> {
    if (statusFile.wiki) {
      await writeStatusFileToPath(statusFilePath, statusFile);
    } else {
      await setMilestoneStatusInFile(
        statusFilePath,
        acceptedMilestoneId,
        'completed',
        nextMilestoneId,
      );
    }
    // Announced only after the file records the milestone as completed:
    // `ah milestone announce` refuses anything else.
    await announceLandedMilestone(statusFilePath, acceptedMilestoneId, log);
  }

  private async readCoordinatorOutput(
    workspace: string,
    milestone: Milestone,
  ): Promise<CoordinatorOutput> {
    const outputPath = coordinatorOutputPath(workspace, milestone);
    try {
      return this.parseCoordinatorOutput(await fs.readFile(outputPath.absolute, 'utf8'));
    } catch {
      return this.parseCoordinatorOutput('');
    }
  }

  private async writeCoordinatorOutput(
    workspace: string,
    milestone: Milestone,
    selectedReviewers: string[],
    reasoning: string,
  ): Promise<void> {
    const outputPath = coordinatorOutputPath(workspace, milestone);
    await fs.mkdir(path.dirname(outputPath.absolute), { recursive: true });
    await fs.writeFile(
      outputPath.absolute,
      JSON.stringify({ selectedReviewers, reasoning, abandoned: false }, null, 2),
      'utf8',
    );
  }

  private async readReviewerOutputs(
    workspace: string,
    reviewers: string[],
    milestone: Milestone,
  ): Promise<ReviewerOutput[]> {
    return Promise.all(
      reviewers.map(async reviewerType => {
        const outputPath = reviewerOutputPath(workspace, reviewerType, milestone);
        try {
          return this.parseReviewerOutput(
            await fs.readFile(outputPath.absolute, 'utf8'),
            reviewerType,
          );
        } catch {
          return this.invalidReviewerOutput(reviewerType, 'missing persisted reviewer output JSON');
        }
      }),
    );
  }

  private parseReviewerOutput(output: string, reviewerType: string): ReviewerOutput {
    try {
      const parsed: unknown = JSON.parse(output);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        return this.invalidReviewerOutput(reviewerType, 'reviewer output is not a JSON object');
      }
      const candidate = parsed as Record<string, unknown>;
      const claimedReviewerType = candidate['reviewerType'];
      if (typeof claimedReviewerType !== 'string' || claimedReviewerType !== reviewerType) {
        return this.invalidReviewerOutput(
          reviewerType,
          typeof claimedReviewerType === 'string'
            ? `reviewerType mismatch: expected ${reviewerType}, received ${claimedReviewerType}`
            : 'reviewerType is missing or invalid',
        );
      }
      const fixesApplied = candidate['fixesApplied'];
      const blockingIssues = candidate['blockingIssues'];
      const warnings = candidate['warnings'];
      if (
        !Array.isArray(fixesApplied) ||
        !fixesApplied.every(item => typeof item === 'string') ||
        !Array.isArray(blockingIssues) ||
        !blockingIssues.every(item => typeof item === 'string') ||
        !Array.isArray(warnings) ||
        !warnings.every(item => typeof item === 'string')
      ) {
        return this.invalidReviewerOutput(reviewerType, 'reviewer output fields are invalid');
      }
      return {
        reviewerType,
        fixesApplied,
        blockingIssues,
        warnings,
      };
    } catch {
      return this.invalidReviewerOutput(reviewerType, 'reviewer output is malformed JSON');
    }
  }

  private invalidReviewerOutput(reviewerType: string, reason: string): ReviewerOutput {
    return {
      reviewerType,
      fixesApplied: [],
      blockingIssues: [`Invalid ${reviewerType} review: ${reason}`],
      warnings: [],
    };
  }

  private async createSessionForRole(
    context: StrategyExecutionContext,
    role: SessionRole,
    prompt: string,
    extra?: Record<string, string>,
  ): Promise<string | undefined> {
    const { config, apiClient, recorder, state } = context;
    const taskRequest = this.createTaskRequest(context, role, prompt, extra);

    if (config.taskId) {
      const agent = taskRequest.agents[0];
      if (!agent) {
        throw new Error(`No agent configured for ${role} sub-session`);
      }

      const parentSessionIds = config.parentSessionId ? [config.parentSessionId] : [];
      // M19. A configured tier REPLACES the agent rather than accompanying it:
      // they are two answers to one question, and the server refuses both
      // together rather than deciding which of the two callers it ignored.
      // Naming the tier is also the safer of the two — the driver never learns
      // which agent backs it, and a tier the task did not declare is refused
      // instead of resolving to its most capable agent.
      const tier = config.milestoneTier;
      const requires = (config.milestoneRequires ?? []).map(feature => ({ feature }));
      const subSessionRequest: SpawnSubSessionRequest = {
        role,
        prompt,
        ...(tier ? { tier } : { agent }),
        ...(requires.length > 0 ? { requires } : {}),
        ...(parentSessionIds.length > 0 ? { parentSessionIds } : {}),
        ...(taskRequest.labels ? { labels: taskRequest.labels } : {}),
        metadata: {
          loopId: state.loopId,
          iteration: state.iteration,
          strategy: 'PLANNING',
        },
      };
      const url = `/tasks/${config.taskId}/sub-sessions`;

      if (recorder) {
        await recorder.recordApiRequest({ method: 'POST', url, body: subSessionRequest });
      }
      const response = await apiClient.spawnSubSession(config.taskId, subSessionRequest);
      if (recorder) {
        await recorder.recordApiResponse({
          method: 'POST',
          url,
          status: 201,
          body: response,
        });
      }
      return response.id;
    }

    if (recorder) {
      await recorder.recordApiRequest({
        method: 'POST',
        url: '/tasks',
        body: taskRequest,
      });
    }

    const response = await apiClient.createTask(taskRequest);

    if (recorder) {
      await recorder.recordApiResponse({
        method: 'POST',
        url: '/tasks',
        status: 200,
        body: response,
      });
    }

    return response.session_ids[0];
  }

  /**
   * Creates a task request for a specific role.
   */
  private createTaskRequest(
    context: StrategyExecutionContext,
    role: SessionRole,
    prompt: string,
    extra?: Record<string, string>,
  ): CreateTaskRequest {
    const { config, state } = context;
    const { [INTERNAL_SCENARIO_ROLE_KEY]: scenarioRoleOverride, ...labelExtras } = extra ?? {};
    const scenarioRole = scenarioRoleOverride ?? role;
    const titleLabels = config.taskTitle
      ? {
          agentHarborTaskTitle: config.taskTitle,
          'agentHarbor.taskTitle': config.taskTitle,
        }
      : {};

    return {
      prompt,
      repo: {
        mode: 'none' as const,
      },
      runtime: {
        type: 'local' as const,
      },
      agents: [
        {
          type: config.agentType,
          version: 'latest',
          ...buildAgentSettingsFields(config.model),
          ...(config.acpAgentCmd
            ? {
                acpStdioLaunchCommand: parseAcpCmdForScenarioRole(config.acpAgentCmd, scenarioRole),
              }
            : {}),
        },
      ],
      workspace_path: config.workspace,
      ...buildExecutionModeFields({
        workingCopyMode: config.workingCopyMode,
        noSandbox: config.noSandbox,
      }),
      output: {
        format: 'stream-json' as const,
        flavor: 'ah' as const,
        nonInteractive: true,
      },
      ...(config.llmProvider
        ? {
            llmProvider: {
              ...config.llmProvider,
              // Override API key with role-specific key for LlmMockServer routing
              apiKey: config.llmProvider.apiKey.startsWith('test-key-')
                ? `test-key-${role}`
                : config.llmProvider.apiKey,
            },
          }
        : {}),
      ...(config.parentSessionId ? { parentSessionId: config.parentSessionId } : {}),
      labels: {
        'loop-driver': 'true',
        'loop-id': state.loopId,
        role,
        iteration: String(state.iteration),
        strategy: 'PLANNING',
        ...titleLabels,
        ...labelExtras,
      },
    };
  }

  /**
   * Synthesizer phase — runs once per MILESTONE_COMPLETE, before advancing
   * to the next milestone. Spawns a brief agent session whose entire job is
   * to rewrite `.ah/learned-context.md` so the next milestone benefits from
   * conventions / worked-example commits / pitfalls discovered in the
   * milestone that just completed.
   *
   * The synthesizer agent itself writes the file (via fs.writeFile). The
   * loop driver's only responsibilities here are: gather the inputs, hand
   * them to the agent, and verify the file changed afterward.
   */
  private async executeSynthesizerPhase(
    context: StrategyExecutionContext,
    completedMilestone: Milestone,
  ): Promise<void> {
    const { config, apiClient, recorder, emit, log } = context;

    const priorLearnedContext = await readLearnedContext(config.workspace);

    // Capture git log of the recent commits — bounded so the synthesizer
    // doesn't choke on a huge history. The synthesizer is responsible for
    // identifying which commits belong to the just-completed milestone vs
    // earlier (commit messages typically carry milestone tags).
    let gitLogOneline = '';
    try {
      const { stdout } = await execFileAsync('git', ['log', '--oneline', '-n', '50'], {
        cwd: config.workspace,
      });
      gitLogOneline = stdout;
    } catch {
      gitLogOneline = '(git log failed — non-git workspace or no commits yet)';
    }

    const learnedContextPath = path.join(config.workspace, LEARNED_CONTEXT_RELATIVE_PATH);
    const mtimeBefore = await fs
      .stat(learnedContextPath)
      .then(s => s.mtimeMs)
      .catch(() => 0);

    const synthPrompt = renderSynthesizerPrompt({
      learnedContextRelPath: LEARNED_CONTEXT_RELATIVE_PATH,
      priorLearnedContext,
      milestoneId: completedMilestone.id,
      milestoneName: completedMilestone.name,
      gitLogOneline,
      maxTokens: LEARNED_CONTEXT_DEFAULT_MAX_TOKENS,
    });

    const sessionId = await this.createSessionForRole(context, 'synthesizer', synthPrompt, {
      [INTERNAL_SCENARIO_ROLE_KEY]: milestoneScenarioRole(
        'synthesizer',
        completedMilestone,
        context.state.iteration,
      ),
    });
    if (!sessionId) {
      log('Synthesizer: no session ID returned, skipping');
      return;
    }
    await context.setActiveSessionId(sessionId);
    await context.addSessionId(sessionId);

    emit({
      type: 'session_start',
      loopId: context.state.loopId,
      sessionId,
      role: 'synthesizer',
      iteration: context.state.iteration,
      timestamp: new Date(),
    });

    let sessionDir: string | undefined;
    if (recorder) {
      sessionDir = await recorder.startSession(sessionId, 'synthesizer', context.state.iteration);
      await recorder.recordSessionPrompt(sessionDir, synthPrompt);
    }

    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
      eventsUrl,
      sessionId,
      timeoutMs: config.sessionTimeoutMs,
      signal: context.abortSignal,
      getSession: id => apiClient.getSession(id),
      cancelSession: id => apiClient.cancelSession(id),
      log,
    });

    await context.setActiveSessionId(null);
    emit({
      type: 'session_end',
      loopId: context.state.loopId,
      sessionId,
      role: 'synthesizer',
      status: finalStatus,
      timestamp: new Date(),
    });

    if (recorder && sessionDir) {
      for (const event of events) {
        await recorder.recordSseEvent(event);
        await recorder.recordSessionTranscriptEvent(sessionDir, event);
      }
      await recorder.endSession(sessionDir, {
        sessionId,
        role: 'synthesizer',
        iteration: context.state.iteration,
        status: finalStatus,
        startedAt: new Date().toISOString(),
        endedAt: new Date().toISOString(),
      });
    }

    // Verify the synthesizer actually wrote the file. If it didn't, log a
    // warning — the next milestone will still get the prior learned-context,
    // it just won't reflect the milestone that just completed.
    const mtimeAfter = await fs
      .stat(learnedContextPath)
      .then(s => s.mtimeMs)
      .catch(() => 0);
    if (mtimeAfter > mtimeBefore) {
      log(
        `Synthesizer updated ${LEARNED_CONTEXT_RELATIVE_PATH} for milestone ${completedMilestone.id}`,
      );
    } else {
      log(
        `Synthesizer did not modify ${LEARNED_CONTEXT_RELATIVE_PATH}; ` +
          `next milestone will see the prior content unchanged.`,
      );
    }
  }

  /**
   * Builds the implementation prompt.
   *
   * If `learnedContext` is non-empty (i.e. the Synthesizer has run between at
   * least one prior milestone and this one), it is injected as a STATIC
   * section between the framework's invariant content and the milestone-
   * specific dynamic content. The cache layout is:
   *   [STATIC base] [STATIC learned-context] [DYNAMIC milestone+task]
   * The learned-context block is rewritten only at milestone boundaries by
   * the Synthesizer, so within a milestone it remains cache-stable.
   */
  private buildImplementationPrompt(
    taskPrompt: string,
    milestone: Milestone,
    _statusFile: StatusFile,
    learnedContext = '',
  ): string {
    const deliverables = formatDeliverableLines(milestone);

    const verification = milestone.verification
      .map(v => `- ${v.testName}: ${v.description} (${v.status})`)
      .join('\n');

    const learnedSection = renderLearnedContextSection(learnedContext);

    return `${learnedSection}# Implementation Task

## Original Task
${taskPrompt}

## Current Milestone: ${milestone.id} - ${milestone.name}
Status: ${milestone.status}

## Deliverables to Complete
${deliverables}

## Verification Criteria
${verification}

## Instructions
1. Work on the deliverables listed above
2. Run tests to verify your changes
3. Update the status file with completed deliverables
4. Focus on quality and correctness

## Important
- Update the status file (.status.org) as you complete deliverables
- Mark deliverables as [x] when completed
- ${ADDRESSED_LINE_RULE}
- Ensure all verification tests pass before considering the milestone complete
`;
  }

  /**
   * Builds the coordinator prompt.
   */
  private buildCoordinatorPrompt(
    implResult: PhaseResult,
    milestone: Milestone,
    outputPath: string,
  ): string {
    return `# Coordinator Review Task

## Context
The implementation agent has completed its work on milestone ${milestone.id}: ${milestone.name}.
Implementation session status: ${implResult.status}

## Your Task
1. Review the changes made by the implementation agent
2. Determine which reviewers should examine the changes
3. If the implementation appears to have failed completely, you may signal abandonment

## Available Reviewers
- code-quality: Reviews code style, patterns, and best practices
- security: Reviews for security vulnerabilities
- testing: Reviews test coverage and quality
- documentation: Reviews documentation completeness

## Output Format
Write a JSON file to this exact workspace-relative path:
${outputPath}

Use this structure:
{
  "selectedReviewers": ["reviewer1", "reviewer2"],
  "reasoning": "explanation of why these reviewers were selected",
  "abandoned": false
}

Or if abandoning:
{
  "selectedReviewers": [],
  "reasoning": "",
  "abandoned": true,
  "abandonmentReason": "explanation of why the task cannot proceed"
}
`;
  }

  /**
   * Builds a reviewer prompt.
   */
  private buildReviewerPrompt(
    reviewerType: string,
    milestone: Milestone,
    outputPath: string,
  ): string {
    const reviewerInstructions: Record<string, string> = {
      'code-quality': 'Review the code for style, patterns, and best practices. Fix any issues.',
      security: 'Review the code for security vulnerabilities. Fix any issues found.',
      testing: 'Review test coverage and quality. Add missing tests or improve existing ones.',
      documentation: 'Review documentation completeness. Update or add documentation as needed.',
    };

    const instructions =
      reviewerInstructions[reviewerType] ?? 'Review the code and fix any issues.';

    return `# ${reviewerType} Review Task

## Context
Reviewing changes for milestone ${milestone.id}: ${milestone.name}

## Your Task
${instructions}

## Output Format
Write a JSON file to this exact workspace-relative path:
${outputPath}

Use this structure:
{
  "reviewerType": "${reviewerType}",
  "fixesApplied": ["description of fix 1", "description of fix 2"],
  "blockingIssues": ["issue that must be fixed before proceeding"],
  "warnings": ["non-blocking concerns"]
}

## Important
- Make fixes directly in the code where possible
- Document all changes in your output
- Blocking issues should only be used for critical problems
`;
  }

  /**
   * Builds the supervisor prompt.
   */
  private buildSupervisorPrompt(
    milestone: Milestone,
    reviewOutputs: ReviewerOutput[],
    _statusFile: StatusFile,
    decisionPath: string,
  ): string {
    const reviewSummary = reviewOutputs
      .map(
        r =>
          `### ${r.reviewerType}\n- Fixes: ${r.fixesApplied.length}\n- Blocking: ${r.blockingIssues.length}\n- Warnings: ${r.warnings.length}`,
      )
      .join('\n\n');

    const blockingIssues = reviewOutputs.flatMap(r => r.blockingIssues);

    return `# Supervisor Decision Task

## Current Milestone: ${milestone.id} - ${milestone.name}

## Review Summary
${reviewSummary || 'No reviews conducted'}

## Blocking Issues
${blockingIssues.length > 0 ? blockingIssues.map(i => `- ${i}`).join('\n') : 'None'}

## Your Task
Evaluate the current state and decide the next action:

1. **CONTINUE_DEVELOPMENT**: More implementation work needed on this milestone
2. **NEW_REVIEW_ROUND**: Request additional reviews with different reviewers
3. **MILESTONE_COMPLETE**: All deliverables done and verified, advance to next milestone
4. **DEVELOPMENT_COMPLETE**: All milestones are complete, task finished
5. **BLOCKED**: Cannot proceed without human intervention
6. **ABANDONED**: Task cannot be completed

## Output Format
Write a JSON file to this exact workspace-relative path:
${decisionPath}

Use this structure:
{
  "decision": "CONTINUE_DEVELOPMENT | NEW_REVIEW_ROUND | MILESTONE_COMPLETE | DEVELOPMENT_COMPLETE | BLOCKED | ABANDONED",
  "reasoning": "detailed explanation of your decision",
  "statusUpdates": {
    "deliverablesCompleted": [0],
    "verificationStatus": {
      "test_name": "passing"
    },
    "notes": "optional notes to add to implementation details"
  }
}

The \`statusUpdates\` object is optional. If present, deliverable indices are
zero-based nonnegative integers, verification values are exactly \`passing\` or
\`failing\`, and \`notes\` is optional. Do not add fields outside this structure.

## Decision Guidelines
- Choose MILESTONE_COMPLETE only if all deliverables are checked and tests pass
- Choose CONTINUE_DEVELOPMENT if there are unfixed blocking issues
- Choose NEW_REVIEW_ROUND if reviews were incomplete or you need different reviewers
- Choose BLOCKED if waiting on external resources or human input
- Choose ABANDONED only as a last resort when the task is clearly impossible
`;
  }

  /**
   * Parses coordinator output.
   */
  private parseCoordinatorOutput(output: string): CoordinatorOutput {
    try {
      const parsed: unknown = JSON.parse(output);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new Error('Coordinator output must be a JSON object');
      }
      const candidate = parsed as Record<string, unknown>;
      const selectedReviewers = candidate['selectedReviewers'];
      const abandoned = candidate['abandoned'];
      if (
        !Array.isArray(selectedReviewers) ||
        !selectedReviewers.every(reviewer => typeof reviewer === 'string') ||
        (abandoned !== undefined && typeof abandoned !== 'boolean')
      ) {
        throw new Error('Coordinator output fields are invalid');
      }
      return {
        selectedReviewers: [...new Set(selectedReviewers.map(reviewer => reviewer.trim()))].filter(
          Boolean,
        ),
        reasoning: typeof candidate['reasoning'] === 'string' ? candidate['reasoning'] : '',
        abandoned: abandoned ?? false,
        ...(typeof candidate['abandonmentReason'] === 'string'
          ? { abandonmentReason: candidate['abandonmentReason'] }
          : {}),
      };
    } catch {
      return {
        selectedReviewers: [...DEFAULT_REVIEWERS],
        reasoning: 'Default reviewer selection due to parse failure',
      };
    }
  }

  /**
   * Parses supervisor output.
   *
   * @param output - Raw supervisor decision file. Only schema-valid JSON is
   *   authoritative; transcript prose and malformed/unknown JSON are rejected.
   */
  private parseSupervisorOutput(output: string): SupervisorOutput {
    try {
      const result = SupervisorOutputSchema.safeParse(JSON.parse(output) as unknown);
      if (!result.success) {
        return {
          decision: 'CONTINUE_DEVELOPMENT',
          reasoning: 'Default decision due to invalid supervisor decision JSON',
        };
      }

      return {
        decision: result.data.decision,
        reasoning: result.data.reasoning,
        ...(result.data.statusUpdates ? { statusUpdates: result.data.statusUpdates } : {}),
      };
    } catch {
      return {
        decision: 'CONTINUE_DEVELOPMENT',
        reasoning: 'Default decision due to parse failure',
      };
    }
  }
}

/**
 * Creates a new PLANNING strategy instance.
 *
 * @returns Configured PLANNING strategy
 */
export function createPlanningStrategy(): PlanningStrategy {
  return new PlanningStrategy();
}
