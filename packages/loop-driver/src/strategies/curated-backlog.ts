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
 *      1.X entry. In in-place dogfooding mode, a missing commit is allowed
 *      only when the backlog advances; a no-commit/no-backlog-entry pass is
 *      treated as blocked so the outer restart loop cannot spin forever.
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
import type { ContextFile } from '@agent-harbor/rest-client';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import type {
  ExecutionStrategy,
  StrategyExecutionContext,
  StrategyResult,
  CustomLoopConfig,
} from '../types.js';
import { buildAgentSettingsFields, parseAcpCmd, buildExecutionModeFields } from './utils.js';
import { renderCuratedBacklogPrompt } from '../prompts/curated-backlog-prompt.js';
import { appendProcessObservation, computeMetrics, type TranscriptEvent } from '../meta-review.js';
import {
  readLearnedContext,
  LEARNED_CONTEXT_RELATIVE_PATH,
  LEARNED_CONTEXT_DEFAULT_MAX_TOKENS,
} from '../learned-context.js';
import { renderSynthesizerPrompt } from '../prompts/synthesizer-prompt.js';

const execFileAsync = promisify(execFile);
const TERMINAL_SESSION_STATUSES = new Set(['completed', 'failed', 'cancelled', 'stopped']);
const ACTIVE_SESSION_STATUSES = new Set([
  'queued',
  'provisioning',
  'running',
  'pausing',
  'paused',
  'resuming',
  'stopping',
]);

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

    // The state machine forbids `startup -> paused` directly; once we
    // start the per-iteration loop we are conceptually in 'implementation'.
    // Skip the transition on outer-restart re-entries: the driver's
    // outer-restart wrapper has already transitioned 'paused -> implementation',
    // and the state machine rejects 'implementation -> implementation'.
    if (context.state.phase !== 'implementation') {
      await transitionTo('implementation', 'Curated-backlog dispatcher entering iteration loop');
    }

    const customConfig = decision.customLoopConfig;
    // Milestone-as-backlog source (M3): when set, seed .ah/backlog.md from the
    // milestone's incomplete deliverables and inject the milestone reference into
    // each dispatch prompt so sub-agents update the milestone file directly.
    const milestoneSource = config.milestoneBacklogSource;

    // Override hooks (used by the test harness): an absolute backlog path
    // points at a pre-existing handoff document (e.g. an external migration
    // file) instead of `<workspace>/.ah/backlog.md`. When set, the relative
    // path embedded in dispatch prompts is the absolute path itself, so the
    // dispatched agent reads the same file.
    const overridePath = config.curatedBacklogPath;
    const backlogPath = overridePath
      ? path.isAbsolute(overridePath)
        ? overridePath
        : path.join(config.workspace, overridePath)
      : path.join(config.workspace, '.ah/backlog.md');
    const backlogRelPath = overridePath ?? '.ah/backlog.md';
    const maxIterations = customConfig?.maxIterations ?? config.maxIterations;
    const requiredContextRelPaths = await this.requiredContextRelPaths(config.workspace);

    // Build the task-associated context files list once per dispatcher run.
    // This advertises the loop-driver-owned files that the user (and the
    // manager agent) are encouraged to edit while the campaign runs:
    //   - backlog                 (the curated backlog file, full edits ok)
    //   - dispatcher-prompt       (override prompt template; if configured)
    //   - learned-context         (cross-milestone memory; if enabled)
    //   - process-observations    (loop-driver-owned, append-only inbox)
    //   - instructions            (user-instruction inbox; append-only)
    //
    // The list is generic — the daemon does not interpret what any
    // individual file means. Each subsequent createTask call passes
    // this list through to the daemon so the four
    // /api/v1/tasks/{id}/context-files endpoints can serve it.
    const contextFiles = this.buildContextFiles(config, backlogPath);

    // Make sure the backlog file exists. When a milestone source is configured,
    // seed it from the milestone's incomplete deliverables instead of the
    // generic template. Otherwise fall back to the generic template seeded from
    // the user's prompt. Both paths are skipped when an override path was
    // supplied — the override is expected to already exist on disk.
    if (!overridePath) {
      if (milestoneSource) {
        await this.seedBacklogFromMilestone(backlogPath, milestoneSource, log);
      } else {
        await this.ensureBacklogFile(backlogPath, config.prompt, customConfig);
      }
    } else {
      try {
        await fs.access(backlogPath);
      } catch {
        const msg = `Curated-backlog override path does not exist: ${backlogPath}`;
        log(msg);
        await transitionTo('failed', msg);
        return {
          success: false,
          decision: null,
          summary: msg,
          completedMilestones: [],
        };
      }
    }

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
        // Run Synthesizer to roll milestone learnings into .ah/learned-context.md
        // before signalling completion — mirrors what the cross-milestone PLANNING
        // Synthesizer does at each MILESTONE_COMPLETE boundary. Best-effort: a
        // synthesizer failure must not block the DEVELOPMENT_COMPLETE signal.
        if (milestoneSource) {
          try {
            await this.runSynthesizerForMilestone(context, milestoneSource);
          } catch (synthErr) {
            log(
              `[curated-backlog] Synthesizer phase failed (non-fatal): ` +
                `${synthErr instanceof Error ? synthErr.message : String(synthErr)}`,
            );
          }
        }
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

      // Optional override: load the dispatch prompt verbatim from a file.
      // Template substitutions are applied so the same file can serve all
      // iterations. Variables: ${pickedItemId}, ${pickedItemTitle},
      // ${nextIterationId}, ${backlogRelPath}, ${recentIterationNumbers}.
      let dispatchPrompt: string;
      if (config.curatedBacklogPromptOverridePath) {
        try {
          const template = await fs.readFile(config.curatedBacklogPromptOverridePath, 'utf8');
          dispatchPrompt = template
            .replace(/\$\{pickedItemId\}/g, picked.id)
            .replace(/\$\{pickedItemTitle\}/g, picked.title)
            .replace(/\$\{nextIterationId\}/g, nextIterationId)
            .replace(/\$\{backlogRelPath\}/g, backlogRelPath)
            .replace(
              /\$\{recentIterationNumbers\}/g,
              backlog.recentIterationNumbers.join(', ') || '(none yet)',
            );
        } catch (err) {
          log(
            `Failed to read dispatch-prompt override at ` +
              `${config.curatedBacklogPromptOverridePath}: ` +
              `${err instanceof Error ? err.message : String(err)}; falling back to default template`,
          );
          dispatchPrompt = renderCuratedBacklogPrompt({
            userPrompt: config.prompt,
            backlogRelPath,
            requiredContextRelPaths,
            nextIterationId,
            pickedItem: picked,
            recentIterationNumbers: backlog.recentIterationNumbers,
          });
        }
      } else {
        dispatchPrompt = renderCuratedBacklogPrompt({
          userPrompt: config.prompt,
          backlogRelPath,
          requiredContextRelPaths,
          nextIterationId,
          pickedItem: picked,
          recentIterationNumbers: backlog.recentIterationNumbers,
        });
      }

      // Inject milestone context prefix when the backlog is sourced from a
      // milestone file. This tells sub-agents to update the milestone file's
      // deliverables in addition to maintaining the backlog.
      if (milestoneSource) {
        dispatchPrompt = this.buildMilestoneContextPrefix(milestoneSource) + dispatchPrompt;
      }

      dispatchPrompt = await this.applyInstructionInbox(context, dispatchPrompt, nextIterationId);

      const sessionResult = await this.runDispatchedSession(context, dispatchPrompt, contextFiles);

      // Compute and persist meta-review metrics for this iteration.
      // Best-effort — failures here do not block iteration progress.
      if (sessionResult.sessionId && sessionResult.events) {
        try {
          const metrics = computeMetrics({
            iterationId: nextIterationId,
            sessionId: sessionResult.sessionId,
            finalStatus: sessionResult.finalStatus ?? 'unknown',
            events: sessionResult.events as TranscriptEvent[],
          });
          await appendProcessObservation(config.workspace, metrics);
        } catch (err) {
          log(
            `[curated-backlog] meta-review metrics step failed (non-fatal): ` +
              `${err instanceof Error ? err.message : String(err)}`,
          );
        }
      }

      if (!sessionResult.success) {
        if (
          this.isRecoverableSessionBoundary(sessionResult.finalStatus) &&
          !context.isCancelled()
        ) {
          const msg =
            `[curated-backlog] Iteration ${nextIterationId} session ended with recoverable ` +
            `status '${sessionResult.finalStatus}'; requesting an outer restart so a fresh ` +
            `agent session can resume from ${backlogRelPath}.`;
          log(msg);
          await transitionTo('paused', msg, 'CONTINUE_DEVELOPMENT');
          return {
            success: true,
            decision: 'CONTINUE_DEVELOPMENT',
            summary: msg,
            completedMilestones: [],
          };
        }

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

      if (!movedHead && !newEntryAppended) {
        const msg =
          `[curated-backlog] Iteration ${nextIterationId} produced no new commit and did not ` +
          `append a 1.X entry to ${backlogRelPath}; stopping before outer restart to avoid ` +
          `spinning on a no-progress session.`;
        log(msg);
        await transitionTo('failed', msg, 'BLOCKED');
        return {
          success: false,
          decision: 'BLOCKED',
          summary: msg,
          completedMilestones: [],
        };
      }
      if (!movedHead && config.workingCopyMode !== 'in_place') {
        const msg =
          `[curated-backlog] Iteration ${nextIterationId} produced no new commit on ` +
          `${path.basename(config.workspace)}; stopping before outer restart to avoid continuing ` +
          `on an uncommitted dirty workspace.`;
        log(msg);
        await transitionTo('failed', msg, 'BLOCKED');
        return {
          success: false,
          decision: 'BLOCKED',
          summary: msg,
          completedMilestones: [],
        };
      }
      if (!movedHead) {
        log(
          `[curated-backlog] Iteration ${nextIterationId} did not create a commit; continuing ` +
            `because workingCopyMode=in_place allows dogfooding on an intentionally dirty workspace.`,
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

    // Two heading conventions are supported:
    //   Markdown: `# Section 0 — Mission`, `## 5.1 Item title`
    //   Plain  : `===rule\n<N>. UPPERCASE\n===rule` for top-level sections;
    //            `5.1 Item title` (bare, no `##`) for items.
    // A "section break" is a heading line that starts a NEW top-level
    // section. Sub-item lines like `## 5.1 ...` or `5.1 ...` must NOT
    // count as section breaks, only top-level numbered/named sections.
    // For the plain-text style, the boundary is the COMBINED pattern of
    // a `===` rule line followed by a numbered uppercase heading — a bare
    // `===` rule on its own (e.g. immediately under a heading we just
    // matched) is body content, not a section break.
    const sectionBreakLookahead = String.raw`(?=^(?:#\s+|#+\s+(?:Section|Iterations|Mission|Status|Picker|Notes)\b|=={3,}\n\s*\d+\.\s+[A-Z]|\d+\.\s+[A-Z][A-Z /]*$)|$(?![\s\S]))`;

    // Section 0 / Mission — heading with "Section 0", "Mission",
    // or a plain "0. MISSION" line. Accepts an optional `===` rule line
    // directly under the plain-text heading.
    const missionMatch = text.match(
      new RegExp(
        String.raw`^(?:#+\s+[^\n]*?(?:Section\s*0|Mission)[^\n]*|0\.\s+MISSION[^\n]*)\n(?:=={3,}\n)?([\s\S]*?)${sectionBreakLookahead}`,
        'im',
      ),
    );
    const mission = (missionMatch?.[1] ?? '').trim();

    // Section 5 / Open Items — heading with "Section 5", "5. NEXT STEPS",
    // "Open Items", etc. The capture stops at the next top-level section.
    // Permits an optional `===` rule line directly under the plain-text
    // heading (consumed as part of the heading match, not body).
    const section5Match = text.match(
      new RegExp(
        String.raw`^(?:#+\s+[^\n]*?(?:Section\s*5|Open\s+Items)[^\n]*|5\.\s+NEXT\s+STEPS[^\n]*|5\.\s+OPEN[^\n]*)\n(?:=={3,}\n)?([\s\S]*?)${sectionBreakLookahead}`,
        'im',
      ),
    );
    const section5Body = section5Match?.[1] ?? '';
    const openItems = this.parseSection5Items(section5Body);

    // Iteration numbers: `## 1.<n>`, `# 1.<n>`, or bare `1.<n> <title>`
    // (line-anchored, optionally followed by punctuation/space).
    const iterationRegex = /^(?:#+\s*)?1\.(\d+)\b/gm;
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
    // Match top-level items: `## 5.<n> <title>` (Markdown) or `5.<n> <title>` (plain).
    // The negative lookahead `(?![A-Za-z(])` excludes sub-items like
    // `5.2(a) ...` and false positives like `5.1(a) tests` inside body text.
    const itemRegex =
      /^(?:##\s+)?(\d+\.\d+)(?![\d(])\s+(.+?)$([\s\S]*?)(?=^(?:##\s+)?\d+\.\d+(?![\d(])\s|$(?![\s\S]))/gm;
    let m: RegExpExecArray | null;
    while ((m = itemRegex.exec(body)) !== null) {
      const id = m[1]!;
      const title = m[2]!.trim();
      const itemBody = m[3]!.trim();
      // Skip items whose title contains an obvious closed marker.
      if (/\b(CLOSED|DONE|RESOLVED)\b/.test(title)) continue;
      // Look for a worked-example SHA hint anywhere in the body.
      const shaMatch = itemBody.match(/worked[- ]example[\s\S]*?\b([0-9a-f]{7,40})\b/i);
      items.push({
        id,
        title,
        body: itemBody,
        workedExampleSha: shaMatch?.[1] ?? undefined,
      });
    }

    // Campaign backlogs maintained by issue-fixing agents often use a simple
    // numbered form under `# Open Items`, e.g. `1. Fix task/session visibility`.
    // Treat those as dispatchable items too. This parser operates only on the
    // captured Open Items section, so `1.12` iteration entries elsewhere in the
    // file are not in scope; `\d+\. ` also avoids decimal item ids like `5.1`.
    const numberedItemRegex =
      /^(?:[-*]\s*)?(\d+)\.\s+(.+?)$([\s\S]*?)(?=^(?:[-*]\s*)?\d+\.\s+|$(?![\s\S]))/gm;
    while ((m = numberedItemRegex.exec(body)) !== null) {
      const id = m[1]!;
      const title = m[2]!.trim();
      const itemBody = m[3]!.trim();
      if (/\b(CLOSED|DONE|RESOLVED)\b/i.test(title)) continue;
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

  private isRecoverableSessionBoundary(finalStatus: string | undefined): boolean {
    return finalStatus === 'stopped';
  }

  // ===========================================================================
  // Session orchestration
  // ===========================================================================

  private async runDispatchedSession(
    context: StrategyExecutionContext,
    dispatchPrompt: string,
    contextFiles: ContextFile[],
  ): Promise<{
    success: boolean;
    sessionId?: string;
    error?: string;
    /** Captured SSE transcript — fed to the meta-review metrics extractor. */
    events?: unknown[];
    finalStatus?: string;
  }> {
    // Direct-spawn mode bypasses the agent-harbor daemon entirely and runs
    // the agent CLI as a subprocess. Useful for lightweight end-to-end
    // validation of prompts and loop algorithm — no daemon required.
    // The default daemon path remains for production use.
    if (context.config.directSpawn) {
      // Direct-spawn does not go through the daemon, so the
      // taskContextFiles list isn't published to any REST endpoint;
      // it's still computed for parity with the daemon path so the
      // strategy's behaviour stays the same shape regardless of mode.
      //
      // The concrete CLI invocation is selected by `config.agentType`:
      //   'codex' → `codex exec --json …`
      //   anything else → claude (the default direct-spawn target).
      const at = (context.config.agentType ?? '').toLowerCase();
      if (at === 'codex') {
        return this.runDirectCodex(context, dispatchPrompt);
      }
      return this.runDirectClaude(context, dispatchPrompt);
    }
    return this.runViaDaemon(context, dispatchPrompt, contextFiles);
  }

  private async applyInstructionInbox(
    context: StrategyExecutionContext,
    dispatchPrompt: string,
    iterationId: string,
  ): Promise<string> {
    const instructionsPath = path.join(context.config.workspace, '.ah/instructions.md');
    let text: string;
    try {
      text = await fs.readFile(instructionsPath, 'utf8');
    } catch (err) {
      if (this.isMissingFileError(err)) return dispatchPrompt;
      context.log(
        `[curated-backlog] Could not read instructions inbox at ${instructionsPath}: ` +
          `${err instanceof Error ? err.message : String(err)}`,
      );
      return dispatchPrompt;
    }

    const instructions = this.unappliedInstructionText(text).trim();
    if (!instructions) return dispatchPrompt;

    const appliedAt = new Date().toISOString();
    await fs.appendFile(
      instructionsPath,
      `\n\n# Applied ${appliedAt} by iteration ${iterationId}\n`,
      'utf8',
    );

    context.log(
      `[curated-backlog] Applied instructions inbox for iteration ${iterationId} ` +
        `(${instructions.length} chars)`,
    );

    return (
      `# USER INSTRUCTIONS (received before ${appliedAt})\n\n` +
      `${instructions}\n\n---\n\n` +
      dispatchPrompt
    );
  }

  private unappliedInstructionText(text: string): string {
    const marker = /^# Applied .+ by iteration .+\s*$/gm;
    let lastAppliedEnd = 0;
    while (marker.exec(text) !== null) {
      lastAppliedEnd = marker.lastIndex;
    }
    return text.slice(lastAppliedEnd);
  }

  private isMissingFileError(err: unknown): boolean {
    return (
      typeof err === 'object' &&
      err !== null &&
      'code' in err &&
      (err as { code?: unknown }).code === 'ENOENT'
    );
  }

  /**
   * Direct-spawn runner for OpenAI Codex.
   *
   * Invocation: `codex exec --skip-git-repo-check
   * --dangerously-bypass-approvals-and-sandbox --json --cd <workspace>
   * [-m <model>] <prompt>`. The `--json` flag streams per-line JSON
   * events to stdout; the meta-review metrics extractor is tolerant of
   * the schema and matches by substring on `type` / `name` fields.
   *
   * Lifecycle mirrors `runDirectClaude`: emits session_start/end,
   * captures events into the recorder, applies the timeout, and treats
   * OUR-timeout SIGTERM as cap-reached so the outer-restart wrapper
   * chains correctly.
   */
  private async runDirectCodex(
    context: StrategyExecutionContext,
    dispatchPrompt: string,
  ): Promise<{
    success: boolean;
    sessionId: string;
    error?: string;
    events: unknown[];
    finalStatus: string;
  }> {
    const { config, log, emit, recorder } = context;
    const { spawn } = await import('node:child_process');

    const sessionId = `direct-codex-${Date.now()}-${Math.floor(Math.random() * 1e6)}`;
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
      await recorder.recordSessionPrompt(sessionDir, dispatchPrompt);
    }

    const args = [
      'exec',
      '--skip-git-repo-check',
      '--dangerously-bypass-approvals-and-sandbox',
      '--json',
      '--cd',
      config.workspace,
    ];
    if (config.model) {
      args.push('-m', config.model);
    }
    args.push(dispatchPrompt);

    log(`[direct-codex] spawning ${config.codexBinary} (cwd=${config.workspace})`);

    const events: unknown[] = [];
    let finalStatus = 'unknown';
    let stderrBuf = '';

    return new Promise(resolve => {
      const child = spawn(config.codexBinary, args, {
        cwd: config.workspace,
        env: process.env,
        stdio: ['ignore', 'pipe', 'pipe'],
      });

      let stdoutBuf = '';
      child.stdout.on('data', (chunk: Buffer) => {
        stdoutBuf += chunk.toString('utf8');
        let nl = stdoutBuf.indexOf('\n');
        while (nl !== -1) {
          const line = stdoutBuf.slice(0, nl);
          stdoutBuf = stdoutBuf.slice(nl + 1);
          if (line.trim().length > 0) {
            try {
              const ev = JSON.parse(line);
              events.push(ev);
              if (recorder && sessionDir) {
                recorder
                  .recordSseEvent(ev as never)
                  .catch((e: unknown) => log(`[direct-codex] recordSseEvent failed: ${String(e)}`));
                recorder
                  .recordSessionTranscriptEvent(sessionDir, ev as never)
                  .catch((e: unknown) =>
                    log(`[direct-codex] recordSessionTranscriptEvent failed: ${String(e)}`),
                  );
              }
            } catch {
              events.push({ type: 'raw', text: line, timestamp: Date.now() });
            }
          }
          nl = stdoutBuf.indexOf('\n');
        }
      });

      child.stderr.on('data', (chunk: Buffer) => {
        stderrBuf += chunk.toString('utf8');
      });

      let timedOutByUs = false;
      const timer = setTimeout(() => {
        timedOutByUs = true;
        log(`[direct-codex] timeout — killing codex after ${config.sessionTimeoutMs}ms`);
        child.kill('SIGTERM');
      }, config.sessionTimeoutMs);

      child.on('close', async (code: number | null) => {
        clearTimeout(timer);
        const wasOurTimeout = timedOutByUs && (code === 143 || code === null);
        finalStatus =
          code === 0
            ? 'completed'
            : wasOurTimeout
              ? 'timeout (cap reached, work-in-progress preserved)'
              : `failed (exit ${code})`;
        if (stderrBuf) {
          log(`[direct-codex] stderr: ${stderrBuf.slice(0, 500)}`);
        }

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
          await recorder.endSession(sessionDir, {
            sessionId,
            role: 'implementation',
            iteration: context.state.iteration,
            status: finalStatus,
            startedAt: new Date().toISOString(),
            endedAt: new Date().toISOString(),
            ...(stderrBuf ? { error: stderrBuf.slice(0, 4000) } : {}),
          });
        }

        if (code === 0 || wasOurTimeout) {
          resolve({ success: true, sessionId, events, finalStatus });
        } else {
          resolve({
            success: false,
            sessionId,
            error: stderrBuf || finalStatus,
            events,
            finalStatus,
          });
        }
      });

      child.on('error', (err: Error) => {
        clearTimeout(timer);
        log(`[direct-codex] spawn error: ${err.message}`);
        resolve({
          success: false,
          sessionId,
          error: err.message,
          events,
          finalStatus: 'spawn_error',
        });
      });
    });
  }

  /**
   * Runs the dispatched session by spawning the agent CLI directly as a
   * subprocess. The agent runs in `--print` mode (single-turn,
   * autonomously executing tools until it produces a final response or
   * exits), with `bypassPermissions` so unattended runs don't stall on
   * permission prompts. The agent's stream-json output is captured
   * verbatim to disk and parsed into events for the meta-review
   * metrics extractor.
   */
  private async runDirectClaude(
    context: StrategyExecutionContext,
    dispatchPrompt: string,
  ): Promise<{
    success: boolean;
    sessionId: string;
    error?: string;
    events: unknown[];
    finalStatus: string;
  }> {
    const { config, log, emit, recorder } = context;
    const { spawn } = await import('node:child_process');

    const sessionId = `direct-${Date.now()}-${Math.floor(Math.random() * 1e6)}`;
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
      await recorder.recordSessionPrompt(sessionDir, dispatchPrompt);
    }

    const args = [
      '--print',
      '--verbose', // required when combining --print + --output-format=stream-json
      '--permission-mode',
      'bypassPermissions',
      '--output-format',
      'stream-json',
      '--include-partial-messages',
      '--no-session-persistence',
    ];
    if (config.model) {
      args.push('--model', config.model);
    }
    args.push(dispatchPrompt);

    log(`[direct] spawning ${config.claudeBinary} (cwd=${config.workspace})`);

    const events: unknown[] = [];
    let finalStatus = 'unknown';
    let stderrBuf = '';

    return new Promise(resolve => {
      const child = spawn(config.claudeBinary, args, {
        cwd: config.workspace,
        env: process.env,
        stdio: ['ignore', 'pipe', 'pipe'],
      });

      let stdoutBuf = '';
      child.stdout.on('data', (chunk: Buffer) => {
        stdoutBuf += chunk.toString('utf8');
        let nl = stdoutBuf.indexOf('\n');
        while (nl !== -1) {
          const line = stdoutBuf.slice(0, nl);
          stdoutBuf = stdoutBuf.slice(nl + 1);
          if (line.trim().length > 0) {
            try {
              const ev = JSON.parse(line);
              events.push(ev);
              if (recorder && sessionDir) {
                recorder
                  .recordSseEvent(ev as never)
                  .catch((e: unknown) => log(`[direct] recordSseEvent failed: ${String(e)}`));
                recorder
                  .recordSessionTranscriptEvent(sessionDir, ev as never)
                  .catch((e: unknown) =>
                    log(`[direct] recordSessionTranscriptEvent failed: ${String(e)}`),
                  );
              }
            } catch {
              // Non-JSON line — keep raw
              events.push({ type: 'raw', text: line, timestamp: Date.now() });
            }
          }
          nl = stdoutBuf.indexOf('\n');
        }
      });

      child.stderr.on('data', (chunk: Buffer) => {
        stderrBuf += chunk.toString('utf8');
      });

      // Track whether WE killed the child (timeout) vs. it crashed on its
      // own. If our timer fired, treat the session as cap-reached: the
      // agent did real work up to that point and the iteration loop
      // should chain into the next outer-restart so iteration 2 picks up
      // from the modified backlog. Treating SIGTERM as failure was the
      // single biggest reason a long unattended run never produced a
      // second iteration.
      let timedOutByUs = false;
      const timer = setTimeout(() => {
        timedOutByUs = true;
        log(`[direct] timeout — killing claude after ${config.sessionTimeoutMs}ms`);
        child.kill('SIGTERM');
      }, config.sessionTimeoutMs);

      child.on('close', async (code: number | null) => {
        clearTimeout(timer);
        // exit 143 = 128 + SIGTERM, which is also what we send.
        const wasOurTimeout = timedOutByUs && (code === 143 || code === null);
        finalStatus =
          code === 0
            ? 'completed'
            : wasOurTimeout
              ? 'timeout (cap reached, work-in-progress preserved)'
              : `failed (exit ${code})`;
        if (stderrBuf) {
          log(`[direct] stderr: ${stderrBuf.slice(0, 500)}`);
        }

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
          await recorder.endSession(sessionDir, {
            sessionId,
            role: 'implementation',
            iteration: context.state.iteration,
            status: finalStatus,
            startedAt: new Date().toISOString(),
            endedAt: new Date().toISOString(),
            ...(stderrBuf ? { error: stderrBuf.slice(0, 4000) } : {}),
          });
        }

        // Treat OUR timeout as a soft cap-reached: any commits / backlog
        // edits the agent landed before SIGTERM are durable, and the
        // iteration loop chains into the outer-restart against the
        // post-iteration state of the backlog.
        if (code === 0 || wasOurTimeout) {
          resolve({ success: true, sessionId, events, finalStatus });
        } else {
          resolve({
            success: false,
            sessionId,
            error: stderrBuf || finalStatus,
            events,
            finalStatus,
          });
        }
      });

      child.on('error', (err: Error) => {
        clearTimeout(timer);
        log(`[direct] spawn error: ${err.message}`);
        resolve({
          success: false,
          sessionId,
          error: err.message,
          events,
          finalStatus: 'spawn_error',
        });
      });
    });
  }

  /**
   * Daemon-backed dispatch — the production path. Unchanged behaviour;
   * runs through apiClient.createTask + collectSessionEvents.
   */
  private async runViaDaemon(
    context: StrategyExecutionContext,
    dispatchPrompt: string,
    contextFiles: ContextFile[],
  ): Promise<{
    success: boolean;
    sessionId?: string;
    error?: string;
    events?: unknown[];
    finalStatus?: string;
  }> {
    const { config, apiClient, recorder, emit } = context;

    const agentRequest = {
      type: config.agentType,
      version: 'latest',
      ...buildAgentSettingsFields(config.model),
      ...(config.acpAgentCmd ? { acpStdioLaunchCommand: parseAcpCmd(config.acpAgentCmd) } : {}),
    };
    const labels = {
      'loop-driver': 'true',
      'loop-id': context.state.loopId,
      role: 'implementation',
      iteration: String(context.state.iteration),
      strategy: 'CUSTOM',
      'custom-loop': 'curated_backlog',
    };
    let sessionId: string | undefined;

    if (config.taskId) {
      const subSessionRequest = {
        role: 'implementation',
        prompt: dispatchPrompt,
        agent: agentRequest,
        ...(config.parentSessionId ? { parentSessionIds: [config.parentSessionId] } : {}),
        labels,
        metadata: {
          loopId: context.state.loopId,
          iteration: context.state.iteration,
          strategy: 'CUSTOM',
          customLoop: 'curated_backlog',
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
      sessionId = response.id;
    } else {
      const taskRequest = {
        prompt: dispatchPrompt,
        repo: { mode: 'none' as const },
        runtime: { type: 'local' as const },
        agents: [agentRequest],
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
                apiKey: config.llmProvider.apiKey.startsWith('test-key-')
                  ? 'test-key-implementation'
                  : config.llmProvider.apiKey,
              },
            }
          : {}),
        ...(config.parentSessionId ? { parentSessionId: config.parentSessionId } : {}),
        // Forward the loop-driver-managed context files so the daemon's
        // /api/v1/tasks/{id}/context-files endpoints expose them to the
        // UI and the user.
        ...(contextFiles.length > 0 ? { taskContextFiles: contextFiles } : {}),
        labels,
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
      sessionId = response.session_ids[0];
    }

    if (!sessionId) {
      return { success: false, error: 'No session ID returned from dispatched session creation' };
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
      await recorder.recordSessionPrompt(sessionDir, dispatchPrompt);
    }

    const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
    const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
      eventsUrl,
      sessionId,
      timeoutMs: config.sessionTimeoutMs,
      getSession: apiClient.getSession,
      log: message => context.log(`[curated-backlog] ${message}`),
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

    return finalStatus === 'completed'
      ? { success: true, sessionId, events, finalStatus }
      : {
          success: false,
          sessionId,
          error: `Session ended with status: ${finalStatus}`,
          events,
          finalStatus,
        };
  }

  private async gitHead(workspace: string): Promise<string> {
    const { stdout } = await execFileAsync('git', ['rev-parse', 'HEAD'], { cwd: workspace });
    return stdout.trim();
  }

  // ===========================================================================
  // Milestone-as-backlog source (M3)
  // ===========================================================================

  /**
   * Runs the Synthesizer agent to update `.ah/learned-context.md` after the
   * milestone backlog drains. Mirrors the cross-milestone Synthesizer in the
   * PLANNING strategy. Best-effort — caller is responsible for catching errors.
   */
  private async runSynthesizerForMilestone(
    context: StrategyExecutionContext,
    milestoneSource: { filePath: string; milestoneId: string },
  ): Promise<void> {
    const { config, log, emit, recorder, apiClient } = context;

    const priorLearnedContext = await readLearnedContext(config.workspace);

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
      milestoneId: milestoneSource.milestoneId,
      milestoneName: milestoneSource.milestoneId,
      gitLogOneline,
      maxTokens: LEARNED_CONTEXT_DEFAULT_MAX_TOKENS,
    });

    if (config.directSpawn) {
      // In direct-spawn mode, run the synthesizer as a subprocess (mirrors
      // the dispatch session path) — no daemon required.
      const at = (config.agentType ?? '').toLowerCase();
      if (at === 'codex') {
        await this.runDirectCodex(context, synthPrompt);
      } else {
        await this.runDirectClaude(context, synthPrompt);
      }
    } else {
      const taskRequest = {
        prompt: synthPrompt,
        repo: { mode: 'none' as const },
        runtime: { type: 'local' as const },
        agents: [
          {
            type: config.agentType,
            version: 'latest',
            ...buildAgentSettingsFields(config.model),
            ...(config.acpAgentCmd
              ? { acpStdioLaunchCommand: parseAcpCmd(config.acpAgentCmd) }
              : {}),
          },
        ],
        workspace_path: config.workspace,
        ...buildExecutionModeFields({
          workingCopyMode: config.workingCopyMode,
          noSandbox: config.noSandbox,
        }),
        output: { format: 'stream-json' as const, flavor: 'ah' as const, nonInteractive: true },
        ...(config.llmProvider
          ? {
              llmProvider: {
                ...config.llmProvider,
                apiKey: config.llmProvider.apiKey.startsWith('test-key-')
                  ? 'test-key-synthesizer'
                  : config.llmProvider.apiKey,
              },
            }
          : {}),
        ...(config.parentSessionId ? { parentSessionId: config.parentSessionId } : {}),
        labels: {
          'loop-driver': 'true',
          'loop-id': context.state.loopId,
          role: 'synthesizer',
          iteration: String(context.state.iteration),
          strategy: 'CUSTOM',
          'custom-loop': 'curated_backlog',
          milestone: milestoneSource.milestoneId,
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
        log('[curated-backlog] Synthesizer: no session ID returned, skipping');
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
      const events = await collectSessionEvents(eventsUrl, config.sessionTimeoutMs);
      const statusEvents = events.filter(e => e.type === 'status');
      const finalStatus = statusEvents[statusEvents.length - 1]?.status ?? 'unknown';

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
    }

    const mtimeAfter = await fs
      .stat(learnedContextPath)
      .then(s => s.mtimeMs)
      .catch(() => 0);
    if (mtimeAfter > mtimeBefore) {
      log(
        `[curated-backlog] Synthesizer updated ${LEARNED_CONTEXT_RELATIVE_PATH} ` +
          `for milestone ${milestoneSource.milestoneId}`,
      );
    } else {
      log(
        `[curated-backlog] Synthesizer did not modify ${LEARNED_CONTEXT_RELATIVE_PATH}; ` +
          `next run will see the prior content unchanged.`,
      );
    }
  }

  /**
   * Seeds `.ah/backlog.md` from the milestone's incomplete deliverables.
   *
   * If the file already exists (e.g. outer-restart re-entry), it is left
   * untouched — the sub-agents are responsible for updating it. On first run
   * this converts the milestone's deliverable list into section-5 open items
   * so the curated-backlog loop body can proceed unchanged.
   *
   * @internal — exposed as `seedBacklogFromMilestoneForTest` for unit tests.
   */
  private async seedBacklogFromMilestone(
    backlogPath: string,
    milestoneSource: { filePath: string; milestoneId: string },
    log: (msg: string) => void,
  ): Promise<void> {
    // Idempotent for same-milestone restarts only: a stale repo-level backlog
    // from some other milestone would make a fresh run exit immediately.
    try {
      const existing = await fs.readFile(backlogPath, 'utf8');
      if (this.backlogMatchesMilestoneSource(existing, milestoneSource)) {
        return;
      }
      log(
        `[curated-backlog] Replacing stale backlog at ${backlogPath} with ` +
          `milestone ${milestoneSource.milestoneId} from ${milestoneSource.filePath}`,
      );
    } catch {
      // not present — fall through to seed
    }

    await fs.mkdir(path.dirname(backlogPath), { recursive: true });

    let openItemsText: string;
    let missionText: string;

    try {
      const statusFile = await parseStatusFileFromPath(milestoneSource.filePath);
      const milestone = statusFile.milestones.find(m => m.id === milestoneSource.milestoneId);

      if (!milestone) {
        log(
          `[curated-backlog] Milestone ${milestoneSource.milestoneId} not found in ` +
            `${milestoneSource.filePath}; creating a placeholder backlog item`,
        );
        missionText = `Implement milestone ${milestoneSource.milestoneId}`;
        openItemsText =
          `## ${milestoneSource.milestoneId}-init Complete all deliverables\n\n` +
          `See milestone \`${milestoneSource.milestoneId}\` in \`${milestoneSource.filePath}\` ` +
          `for the full deliverable list. Mark each deliverable [x] in the milestone file ` +
          `as you complete it.\nLeverage: high.\n`;
      } else {
        missionText = milestone.name ?? `Implement milestone ${milestoneSource.milestoneId}`;
        const incomplete = milestone.deliverables.filter(d => !d.completed);
        if (incomplete.length > 0) {
          openItemsText = incomplete
            .map(
              (d, i) =>
                `## 5.${i + 1} ${d.description}\n\n` +
                `From milestone \`${milestoneSource.milestoneId}\` in ` +
                `\`${milestoneSource.filePath}\`.\n` +
                `Mark [x] in the milestone file when done.\nLeverage: high.\n`,
            )
            .join('\n');
        } else {
          // All deliverables already checked — create a single "verify" item so
          // the loop doesn't exit immediately as DEVELOPMENT_COMPLETE.
          openItemsText =
            `## 5.1 Verify milestone completion (${milestoneSource.milestoneId})\n\n` +
            `All deliverables in milestone \`${milestoneSource.milestoneId}\` are marked [x]. ` +
            `Verify the implementation is correct and run \`ah milestone complete ${milestoneSource.milestoneId}\`.\n` +
            `Leverage: high.\n`;
        }
      }
    } catch (err) {
      log(
        `[curated-backlog] Could not parse milestone file at ${milestoneSource.filePath}: ` +
          `${err instanceof Error ? err.message : String(err)}; creating a placeholder backlog`,
      );
      missionText = `Implement milestone ${milestoneSource.milestoneId}`;
      openItemsText =
        `## 5.1 Implement all deliverables (${milestoneSource.milestoneId})\n\n` +
        `Milestone file: \`${milestoneSource.filePath}\`\n` +
        `Milestone ID: \`${milestoneSource.milestoneId}\`\n` +
        `Implement all deliverables and mark them [x] in the milestone file.\n` +
        `Leverage: high.\n`;
    }

    const content =
      `# Curated Backlog: milestone ${milestoneSource.milestoneId}\n\n` +
      `> Seeded from milestone \`${milestoneSource.milestoneId}\` in ` +
      `\`${milestoneSource.filePath}\`.\n` +
      `> The milestone file is the authoritative deliverable list; update it as you complete work.\n\n` +
      `# Section 0 — Mission\n\n` +
      `${missionText}\n\n` +
      `Source: milestone \`${milestoneSource.milestoneId}\` from \`${milestoneSource.filePath}\`\n\n` +
      `STATUS: in_progress — work on the deliverables listed in Section 5.\n\n` +
      `# Section 2 — Status Snapshots\n\n` +
      `(Updated by agents as deliverables are completed.)\n\n` +
      `# Section 5 — Open Items\n\n` +
      `${openItemsText}\n` +
      `# Section 6 — Picker Heuristics\n\n` +
      `Work through deliverables in order. After completing one, check it [x] in the ` +
      `milestone file at \`${milestoneSource.filePath}\`, then move to the next.\n\n` +
      `# Iterations\n`;

    await fs.writeFile(backlogPath, content, 'utf8');
  }

  private backlogMatchesMilestoneSource(
    backlogText: string,
    milestoneSource: { filePath: string; milestoneId: string },
  ): boolean {
    const escapedId = this.escapeRegExp(milestoneSource.milestoneId);
    const escapedPath = this.escapeRegExp(milestoneSource.filePath);
    const sourceRegex = new RegExp(
      String.raw`Seeded from milestone \`${escapedId}\` in \`${escapedPath}\``,
    );
    return sourceRegex.test(backlogText);
  }

  private escapeRegExp(value: string): string {
    return value.replace(/[.*+?^${}()|[\]\\]/g, String.raw`\$&`);
  }

  /**
   * Builds the milestone-context prefix prepended to each dispatch prompt when
   * the curated-backlog loop is driven by a milestone file instead of a
   * standalone .ah/backlog.md.
   *
   * The prefix injects `milestone <ID> from <file-path>` so sub-agents know
   * to update the milestone file's deliverables in addition to the backlog.
   *
   * @internal — exposed as `buildMilestoneContextPrefixForTest` for unit tests.
   */
  private buildMilestoneContextPrefix(milestoneSource: {
    filePath: string;
    milestoneId: string;
  }): string {
    return (
      `# Milestone Backlog Source\n\n` +
      `Your backlog source is milestone \`${milestoneSource.milestoneId}\` from ` +
      `\`${milestoneSource.filePath}\`.\n\n` +
      `The milestone file is the authoritative deliverable list. As you complete work:\n` +
      `- Mark deliverables [x] in the milestone file at \`${milestoneSource.filePath}\`\n` +
      `- Also update the backlog file (append a 1.X iteration entry, update Section 5)\n\n` +
      `---\n\n`
    );
  }

  // ---------------------------------------------------------------------------
  // Public test hooks (mirrors of the private methods above; not part of the
  // production API — the suffix makes the intent clear to readers).
  // ---------------------------------------------------------------------------

  /**
   * Public test hook for {@link seedBacklogFromMilestone}.
   * @internal
   */
  async seedBacklogFromMilestoneForTest(
    backlogPath: string,
    milestoneSource: { filePath: string; milestoneId: string },
    log: (msg: string) => void,
  ): Promise<void> {
    return this.seedBacklogFromMilestone(backlogPath, milestoneSource, log);
  }

  /**
   * Public test hook for {@link buildMilestoneContextPrefix}.
   * @internal
   */
  buildMilestoneContextPrefixForTest(milestoneSource: {
    filePath: string;
    milestoneId: string;
  }): string {
    return this.buildMilestoneContextPrefix(milestoneSource);
  }

  /**
   * Build the task-associated context files list for this dispatcher run.
   *
   * Each entry advertises a file the user is encouraged to inspect /
   * edit while the campaign runs. The daemon does not interpret the
   * contents — interpretation is the manager agent's job. The list is
   * pure metadata; nothing on disk is created by this method.
   *
   *   - `backlog`              — curated backlog file (full edits OK)
   *   - `dispatcher-prompt`    — prompt-template override, when configured
   *   - `learned-context`      — cross-milestone memory, when enabled
   *   - `process-observations` — append-only, loop-driver-owned log
   *   - `instructions`         — append-only user-instruction inbox
   *
   * @internal — exported for tests via the public class.
   */
  buildContextFiles(
    config: {
      workspace: string;
      learnedContext?: boolean;
      curatedBacklogPromptOverridePath?: string | undefined;
    },
    backlogPath: string,
  ): ContextFile[] {
    const files: ContextFile[] = [
      {
        name: 'backlog',
        path: backlogPath,
        purpose: 'Curated backlog of campaign work items (sections 0..6 + iteration log)',
        editable: true,
        appendOnly: false,
      },
      {
        name: 'process-observations',
        path: path.join(config.workspace, '.ah/process-observations.md'),
        purpose: 'Per-iteration objective metrics appended by the meta-reviewer',
        editable: false,
        appendOnly: true,
      },
      {
        name: 'instructions',
        path: path.join(config.workspace, '.ah/instructions.md'),
        purpose: 'User-instruction inbox the manager agent reads each iteration',
        editable: true,
        appendOnly: true,
      },
    ];

    if (config.learnedContext !== false) {
      files.push({
        name: 'learned-context',
        path: path.join(config.workspace, '.ah/learned-context.md'),
        purpose: 'Cross-milestone learned context (conventions, worked-example SHAs, pitfalls)',
        editable: true,
        appendOnly: false,
      });
    }

    if (config.curatedBacklogPromptOverridePath) {
      files.push({
        name: 'dispatcher-prompt',
        path: config.curatedBacklogPromptOverridePath,
        purpose: 'Per-iteration dispatch prompt template (with ${var} substitutions)',
        editable: true,
        appendOnly: false,
      });
    }

    return files;
  }

  async requiredContextRelPaths(workspace: string): Promise<string[]> {
    const relPaths = ['.ah/issue-fixing-campaign-context.md'];
    const existing: string[] = [];
    for (const relPath of relPaths) {
      try {
        await fs.access(path.join(workspace, relPath));
        existing.push(relPath);
      } catch {
        // Optional campaign-specific context; absence is normal for generic loops.
      }
    }
    return existing;
  }
}

export async function collectSessionEventsWithStatusFallback(args: {
  eventsUrl: string;
  sessionId: string;
  timeoutMs: number;
  getSession: (id: string) => Promise<{ status: string }>;
  collectEvents?: (eventsUrl: string, timeoutMs?: number) => Promise<unknown[]>;
  log?: (message: string) => void;
}): Promise<{ events: unknown[]; finalStatus: string }> {
  const collectEvents = args.collectEvents ?? collectSessionEvents;

  for (;;) {
    try {
      const events = await collectEvents(args.eventsUrl, args.timeoutMs);
      return {
        events,
        finalStatus: finalStatusFromEvents(events),
      };
    } catch (error) {
      if (!isEventCollectionTimeout(error)) {
        throw error;
      }

      const session = await args.getSession(args.sessionId);
      const status = session.status;
      if (TERMINAL_SESSION_STATUSES.has(status)) {
        args.log?.(
          `event stream timed out after ${args.timeoutMs}ms but REST reports session ` +
            `${args.sessionId} is ${status}; using REST terminal status`,
        );
        return { events: [], finalStatus: status };
      }

      if (ACTIVE_SESSION_STATUSES.has(status)) {
        args.log?.(
          `event stream timed out after ${args.timeoutMs}ms while session ` +
            `${args.sessionId} is ${status}; continuing to wait`,
        );
        continue;
      }

      args.log?.(
        `event stream timed out after ${args.timeoutMs}ms and REST reports session ` +
          `${args.sessionId} status ${status}; treating status as final`,
      );
      return { events: [], finalStatus: status || 'unknown' };
    }
  }
}

function finalStatusFromEvents(events: unknown[]): string {
  const statusEvents = events.filter(
    (event): event is { type: string; status?: string } =>
      typeof event === 'object' &&
      event !== null &&
      (event as { type?: unknown }).type === 'status',
  );
  return statusEvents[statusEvents.length - 1]?.status ?? 'unknown';
}

function isEventCollectionTimeout(error: unknown): boolean {
  return error instanceof Error && error.message.includes('Event collection timed out');
}

export function createCuratedBacklogStrategy(): CuratedBacklogStrategy {
  return new CuratedBacklogStrategy();
}
