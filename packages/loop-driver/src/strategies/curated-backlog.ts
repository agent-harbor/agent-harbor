/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Curated Backlog Loop strategy — the default execution pattern for the
 * CUSTOM strategy. Supersedes the naive Ralph-Loop pattern with one that
 * accumulates conventions, worked-example commit SHAs, and discovered
 * issues across iterations via a persistent `.ah/backlog.md` file.
 *
 * Per-iteration loop:
 *   1. Parse backlog file → identify open items in section 5
 *   2. If section 5 empty → mission complete, return DEVELOPMENT_COMPLETE
 *   3. Pick the first open item (deterministic v1; LLM-picker is a TODO)
 *   4. Spawn an implementation session with a short dispatch prompt that
 *      points the agent at the relevant backlog sections + a worked-example
 *      commit SHA if available
 *   5. Wait for the session to complete
 *   6. Verify cheaply: `git log` shows new commits + backlog file has a new
 *      1.X entry. If verification fails, log a warning but continue.
 *
 * Outer restart signal:
 *   When `inner_max_iterations` is reached without draining section 5, the
 *   strategy returns success=true with decision=CONTINUE_DEVELOPMENT. The
 *   loop driver interprets this as a request to spawn a fresh strategy
 *   instance against the same backlog file. The backlog file IS the handoff
 *   — fresh strategy reads it and resumes from current state.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md (CUSTOM LOOP Strategy)
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { collectSessionEvents } from '@agent-harbor/sse-client';
import type {
  ExecutionStrategy,
  StrategyExecutionContext,
  StrategyResult,
  CustomLoopConfig,
} from '../types.js';
import { parseAcpCmd } from './utils.js';
import { renderCuratedBacklogPrompt } from '../prompts/curated-backlog-prompt.js';

const execFileAsync = promisify(execFile);

// =============================================================================
// Backlog File Schema
// =============================================================================

/**
 * Parsed view of the backlog file. Sections are extracted by grepping for
 * canonical section markers; the file itself is plain Markdown.
 */
export interface ParsedBacklog {
  /** Section 0 — Mission. Raw text, no parsing of inner status lines. */
  mission: string;
  /** Section 5 — Open items. Each entry has an id, title, and body. */
  openItems: BacklogItem[];
  /** Most recent appended iteration numbers (descending), capped at 5. */
  recentIterationNumbers: string[];
  /** Highest current 1.X entry number (used to compute next iteration's id). */
  highestIterationNumber: number;
}

export interface BacklogItem {
  /** Item id from section 5, e.g. "5.2" or "M3-bug-hunt-7". */
  id: string;
  /** First line / heading after the id. */
  title: string;
  /** Full body of this item (everything between this id and the next item). */
  body: string;
  /** Optional pointer to a worked-example commit SHA for this item type. */
  workedExampleSha?: string | undefined;
}

// =============================================================================
// CuratedBacklogStrategy
// =============================================================================

export class CuratedBacklogStrategy implements ExecutionStrategy {
  readonly name = 'CUSTOM' as const;

  async execute(context: StrategyExecutionContext): Promise<StrategyResult> {
    const { config, decision, log, transitionTo, emit } = context;

    log('Executing CUSTOM strategy (curated-backlog loop)');

    const customConfig = decision.customLoopConfig;
    const backlogRelPath = '.ah/backlog.md';
    const backlogPath = path.join(config.workspace, backlogRelPath);
    const maxIterations = customConfig?.maxIterations ?? config.maxIterations;

    // Make sure the backlog file exists; seed it from the user's prompt if not.
    await this.ensureBacklogFile(backlogPath, config.prompt, customConfig);

    let completedIterations = 0;
    let lastDecision: StrategyResult['decision'] = null;

    for (let i = 0; i < maxIterations; i++) {
      if (context.isCancelled()) {
        await transitionTo('failed', 'Loop cancelled');
        return {
          success: false,
          decision: null,
          summary: `Cancelled after ${completedIterations} iteration(s)`,
          completedMilestones: [],
        };
      }
      if (!(await context.pauseCheckpoint())) break;

      const backlog = await this.parseBacklog(backlogPath);

      if (backlog.openItems.length === 0) {
        await transitionTo('completed', 'Curated backlog fully drained');
        return {
          success: true,
          decision: 'DEVELOPMENT_COMPLETE',
          summary: `Closed ${completedIterations} backlog item(s); section 5 empty`,
          completedMilestones: [],
        };
      }

      // Deterministic picker: first open item. LLM-based picker is a follow-up
      // (would let the agent balance leverage, alternate work types, etc.).
      const picked = backlog.openItems[0]!;
      const nextIterationId = `1.${backlog.highestIterationNumber + 1}`;

      log(
        `Iteration ${completedIterations + 1}/${maxIterations} — picked ${picked.id}: ` +
          `${picked.title.slice(0, 80)}`,
      );

      // Snapshot HEAD so we can verify a commit landed.
      const headBefore = await this.gitHead(config.workspace).catch(() => null);

      const dispatchPrompt = renderCuratedBacklogPrompt({
        userPrompt: config.prompt,
        backlogRelPath,
        nextIterationId,
        pickedItem: picked,
        recentIterationNumbers: backlog.recentIterationNumbers,
      });

      const sessionResult = await this.runDispatchedSession(context, dispatchPrompt);

      if (!sessionResult.success) {
        await transitionTo('failed', sessionResult.error ?? 'Dispatched session failed');
        return {
          success: false,
          decision: 'BLOCKED',
          summary: `Iteration ${completedIterations + 1} failed: ${sessionResult.error ?? 'unknown'}`,
          completedMilestones: [],
        };
      }

      // Cheap verification: did HEAD move + did the backlog file gain a new entry?
      const headAfter = await this.gitHead(config.workspace).catch(() => null);
      const movedHead = !!headBefore && !!headAfter && headBefore !== headAfter;
      const backlogAfter = await this.parseBacklog(backlogPath);
      const newEntryAppended = backlogAfter.highestIterationNumber > backlog.highestIterationNumber;

      if (!movedHead) {
        log(
          `[curated-backlog] Warning: iteration ${nextIterationId} produced no new commit on ` +
            `${path.basename(config.workspace)}; the agent may have made no meaningful progress.`,
        );
      }
      if (!newEntryAppended) {
        log(
          `[curated-backlog] Warning: iteration ${nextIterationId} did not append a 1.X entry ` +
            `to ${backlogRelPath}; the next iteration's "recent" pointer will be incomplete.`,
        );
      }

      completedIterations++;
      context.incrementIteration();
      lastDecision = 'CONTINUE_DEVELOPMENT';

      emit({
        type: 'progress',
        loopId: context.state.loopId,
        message: `Closed iteration ${nextIterationId}; ${backlogAfter.openItems.length} item(s) remain`,
        timestamp: new Date(),
      });
    }

    // Hit the per-session iteration cap with work still on the backlog.
    // Signal the outer driver to spawn a fresh strategy instance — the
    // backlog file IS the handoff.
    await transitionTo(
      'paused',
      'Inner iteration cap reached; outer restart loop will resume on the same backlog',
    );
    return {
      success: true,
      decision: lastDecision ?? 'CONTINUE_DEVELOPMENT',
      summary:
        `Closed ${completedIterations} item(s) in this dispatcher session; ` +
        `outer restart needed to drain remaining backlog`,
      completedMilestones: [],
    };
  }

  // ===========================================================================
  // Backlog file management
  // ===========================================================================

  /**
   * Initializes `.ah/backlog.md` from a template if it doesn't yet exist.
   * The user's task prompt seeds Section 0 (mission); Section 5 (open items)
   * starts as a single seed entry the implementation agent will refine.
   */
  private async ensureBacklogFile(
    backlogPath: string,
    userPrompt: string,
    customConfig: CustomLoopConfig | undefined,
  ): Promise<void> {
    try {
      await fs.access(backlogPath);
      return; // already exists
    } catch {
      // not present — fall through to seed
    }

    await fs.mkdir(path.dirname(backlogPath), { recursive: true });

    const loopType = customConfig?.loopType ?? 'custom';
    const description = customConfig?.description ?? userPrompt;

    const template = `# Curated Backlog: ${loopType}

> Generated by the loop driver. The implementation agent owns this file from
> here; refine sections 0 and 5 on the first iteration. Append \`1.X\` entries
> on subsequent iterations. Section markers must remain grep-able.

# Section 0 — Mission

${description}

STATUS: pending — first iteration should refine mission goals into per-goal status lines.

# Section 2 — Status Snapshots

(Aggregate counts that change across iterations land here. The supervisor
or the implementation agent updates this periodically.)

# Section 5 — Open Items

${this.seedOpenItemsForLoopType(loopType, userPrompt, customConfig)}

# Section 6 — Picker Heuristics

When picking the next item:
- Alternate work types to avoid context fatigue (audit → fix → migrate → audit).
- Prefer items with the highest leverage hint.
- Cluster low-friction items first to build momentum and worked-example commits.
- For partial fixes that "narrow the root cause", record the next-layer fix
  shape as a new section-5 entry and pivot to a different work type.

# Iterations
`;

    await fs.writeFile(backlogPath, template, 'utf8');
  }

  private seedOpenItemsForLoopType(
    loopType: string,
    userPrompt: string,
    customConfig: CustomLoopConfig | undefined,
  ): string {
    const target = customConfig?.targetPath ?? '<workspace>';
    switch (loopType) {
      case 'bug_hunt':
        return `## 5.1 Audit modules for defects

Sweep ${target} for bugs. On the first iteration, refine this entry into a
list of specific modules/files to audit; each becomes its own section-5 item.
Leverage: high (can spawn many follow-up items).
`;
      case 'security_audit':
        return `## 5.1 Initial threat enumeration

Enumerate threat surfaces in ${target}. First iteration should produce a
prioritized list of audit targets in this file's section 5.
Leverage: high.
`;
      case 'spec_validation':
        return `## 5.1 Enumerate specs to validate

List specs in ${target} requiring validation; each becomes its own
section-5 item.
Leverage: high.
`;
      case 'performance_tuning':
        return `## 5.1 Identify hotspots

Profile ${target} and list hotspots. Each hotspot becomes a section-5 item
with a benchmark target.
Leverage: high.
`;
      default:
        return `## 5.1 Refine the backlog

User task: ${userPrompt.slice(0, 200)}${userPrompt.length > 200 ? '...' : ''}

First iteration: read the user's task, decompose it into specific
work items, and replace this seed entry with a real section-5 list.
Leverage: high (unblocks the rest of the campaign).
`;
    }
  }

  /**
   * Parses the backlog file into a structured view. Tolerant of formatting
   * variations — section detection uses simple heading-prefix matching, and
   * iteration entries are matched as `^1\.<number>` anywhere in the file.
   */
  async parseBacklog(backlogPath: string): Promise<ParsedBacklog> {
    const text = await fs.readFile(backlogPath, 'utf8');

    // A "section break" is a heading line whose text starts with one of the
    // canonical top-level section keywords. Item headings (`## 5.1 ...`) and
    // iteration headings (`## 1.4 ...`) must NOT count as section breaks.
    const sectionBreakLookahead = String.raw`(?=^#+\s+(?:Section|Iterations|Mission|Status|Picker|Notes)|$(?![\s\S]))`;

    // Section 0 — match a heading that contains either "Section 0" or "Mission"
    // and capture everything until the next top-level section or end of input.
    const missionMatch = text.match(
      new RegExp(
        String.raw`^#+\s+[^\n]*?(?:Section\s*0|Mission)[^\n]*\n([\s\S]*?)${sectionBreakLookahead}`,
        'im',
      ),
    );
    const mission = (missionMatch?.[1] ?? '').trim();

    // Section 5 — open items. Each item starts with `## 5.<id>` or `## <id>`.
    const section5Match = text.match(
      new RegExp(
        String.raw`^#+\s+[^\n]*?Section\s*5[^\n]*\n([\s\S]*?)${sectionBreakLookahead}`,
        'im',
      ),
    );
    const section5Body = section5Match?.[1] ?? '';
    const openItems = this.parseSection5Items(section5Body);

    // Iteration numbers — match `^## 1\.<n>` or `^# 1\.<n>` at any depth.
    const iterationRegex = /^#+\s*1\.(\d+)\b/gm;
    const iterationNumbers: number[] = [];
    let m: RegExpExecArray | null;
    while ((m = iterationRegex.exec(text)) !== null) {
      iterationNumbers.push(Number(m[1]));
    }
    iterationNumbers.sort((a, b) => b - a);
    const recent = iterationNumbers.slice(0, 5).map(n => `1.${n}`);
    const highest = iterationNumbers[0] ?? 0;

    return {
      mission,
      openItems,
      recentIterationNumbers: recent,
      highestIterationNumber: highest,
    };
  }

  private parseSection5Items(body: string): BacklogItem[] {
    const items: BacklogItem[] = [];
    // Match `## <id> <title>` or `## 5.<n> <title>`.
    const itemRegex = /^##\s+(\S+)\s+(.+?)\n([\s\S]*?)(?=^##\s+\S|$(?![\s\S]))/gm;
    let m: RegExpExecArray | null;
    while ((m = itemRegex.exec(body)) !== null) {
      const id = m[1]!;
      const title = m[2]!.trim();
      const itemBody = m[3]!.trim();
      // Look for a worked-example SHA hint anywhere in the body.
      const shaMatch = itemBody.match(/worked[- ]example[\s\S]*?\b([0-9a-f]{7,40})\b/i);
      items.push({
        id,
        title,
        body: itemBody,
        workedExampleSha: shaMatch?.[1] ?? undefined,
      });
    }
    return items;
  }

  // ===========================================================================
  // Session orchestration
  // ===========================================================================

  private async runDispatchedSession(
    context: StrategyExecutionContext,
    dispatchPrompt: string,
  ): Promise<{ success: boolean; sessionId?: string; error?: string }> {
    const { config, apiClient, recorder, emit } = context;

    const taskRequest = {
      prompt: dispatchPrompt,
      repo: { mode: 'none' as const },
      runtime: { type: 'local' as const },
      agents: [
        {
          type: config.agentType,
          version: 'latest',
          settings: { model: config.model },
          ...(config.acpAgentCmd ? { acpStdioLaunchCommand: parseAcpCmd(config.acpAgentCmd) } : {}),
        },
      ],
      workspace_path: config.workspace,
      working_copy_mode: config.workingCopyMode,
      output: {
        format: 'stream-json' as const,
        flavor: 'ah' as const,
        nonInteractive: true,
      },
      ...(config.llmProvider
        ? {
            llmProvider: {
              ...config.llmProvider,
              apiKey: config.llmProvider.apiKey.startsWith('test-key-')
                ? 'test-key-implementation'
                : config.llmProvider.apiKey,
            },
          }
        : {}),
      ...(config.parentSessionId ? { parentSessionId: config.parentSessionId } : {}),
      labels: {
        'loop-driver': 'true',
        'loop-id': context.state.loopId,
        role: 'implementation',
        iteration: String(context.state.iteration),
        strategy: 'CUSTOM',
        'custom-loop': 'curated_backlog',
      },
    };

    if (recorder) {
      await recorder.recordApiRequest({ method: 'POST', url: '/tasks', body: taskRequest });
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

    const sessionId = response.session_ids[0];
    if (!sessionId) {
      return { success: false, error: 'No session ID returned from task creation' };
    }
    context.setActiveSessionId(sessionId);
    context.addSessionId(sessionId);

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
      await recorder.recordSessionPrompt(sessionDir, dispatchPrompt);
    }

    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const events = await collectSessionEvents(eventsUrl, config.sessionTimeoutMs);
    const statusEvents = events.filter(e => e.type === 'status');
    const finalStatus = statusEvents[statusEvents.length - 1]?.status ?? 'unknown';

    context.setActiveSessionId(null);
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

    return finalStatus === 'completed'
      ? { success: true, sessionId }
      : { success: false, sessionId, error: `Session ended with status: ${finalStatus}` };
  }

  private async gitHead(workspace: string): Promise<string> {
    const { stdout } = await execFileAsync('git', ['rev-parse', 'HEAD'], { cwd: workspace });
    return stdout.trim();
  }
}

export function createCuratedBacklogStrategy(): CuratedBacklogStrategy {
  return new CuratedBacklogStrategy();
}
