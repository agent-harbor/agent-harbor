/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Helpers for invoking the browser-backed `ah ask` command from the loop
 * driver. This is used as best-effort augmentation for research, planning,
 * and review phases when an authenticated browser profile is available.
 */

import { execFile, type ExecFileOptions } from 'node:child_process';
import { promisify } from 'node:util';
import type { AhAskConfig, Milestone, PlanningHints } from './types.js';

const execFileAsync = promisify(execFile);

const DEFAULT_MAX_BUFFER_BYTES = 10 * 1024 * 1024;
const DEFAULT_AGENT_CONTEXT_CHARS = 12000;
const DEFAULT_DIFF_CONTEXT_CHARS = 16000;

export interface AhAskWorkspaceReviewContext {
  gitStatus?: string | undefined;
  diffStat?: string | undefined;
  diffPatch?: string | undefined;
}

export interface AhAskInvocation {
  command: string;
  args: string[];
  env: NodeJS.ProcessEnv;
}

export interface AhAskResult {
  prompt: string;
  output: string;
  stderr: string;
  invocation: AhAskInvocation;
}

export interface ResearchPromptInput {
  taskPrompt: string;
  workspace: string;
  planningHints?: PlanningHints | undefined;
  researchQuestions?: string[] | undefined;
}

export interface PlanningBriefPromptInput {
  taskPrompt: string;
  workspace: string;
  planningHints?: PlanningHints | undefined;
  researchBrief?: string | undefined;
}

export interface ReviewPromptInput {
  taskPrompt: string;
  milestone: Milestone;
  reviewers: string[];
  reviewContext?: AhAskWorkspaceReviewContext | undefined;
}

type ExecFileRunner = (
  file: string,
  args: readonly string[],
  options: ExecFileOptions,
) => Promise<{ stdout: string; stderr: string }>;

/**
 * Builds the exact command invocation used to call `ah ask`.
 */
export function buildAhAskInvocation(config: AhAskConfig, prompt: string): AhAskInvocation {
  const args = [
    'ask',
    '--service',
    config.service,
    '--browser-profile',
    config.browserProfile,
    '--timeout',
    String(config.timeoutSeconds),
    prompt,
  ];

  const env: NodeJS.ProcessEnv = { ...process.env };
  if (config.chromiumPath) {
    env['AH_CHROMIUM_PATH'] = config.chromiumPath;
  }

  return {
    command: config.ahBinary,
    args,
    env,
  };
}

/**
 * Executes `ah ask` and returns the normalized output.
 */
export async function runAhAsk(
  config: AhAskConfig,
  prompt: string,
  options: {
    cwd?: string | undefined;
    runner?: ExecFileRunner | undefined;
  } = {},
): Promise<AhAskResult> {
  const invocation = buildAhAskInvocation(config, prompt);
  const runner = options.runner ?? execFileAsync;
  const execOptions: ExecFileOptions = {
    cwd: options.cwd,
    env: invocation.env,
    maxBuffer: DEFAULT_MAX_BUFFER_BYTES,
    timeout: (config.timeoutSeconds + 60) * 1000,
  };

  try {
    const { stdout, stderr } = await runner(invocation.command, invocation.args, execOptions);
    const output = normalizeOutput(stdout);
    if (!output) {
      throw new Error('ah ask returned no output');
    }

    return {
      prompt,
      output,
      stderr: stderr.trim(),
      invocation,
    };
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    const stderr = extractExecErrorStream(error, 'stderr');
    const stdout = extractExecErrorStream(error, 'stdout');
    const detail = [message, stdout, stderr].filter(Boolean).join('\n').trim();
    throw new Error(`ah ask failed: ${detail}`);
  }
}

/**
 * Collects lightweight git context for the review brief.
 *
 * Failures are tolerated so review augmentation can degrade gracefully when
 * the workspace is not a git repository.
 */
export async function collectGitReviewContext(
  workspace: string,
  options: {
    runner?: ExecFileRunner | undefined;
  } = {},
): Promise<AhAskWorkspaceReviewContext> {
  const runner = options.runner ?? execFileAsync;
  const reviewContext: AhAskWorkspaceReviewContext = {};

  reviewContext.gitStatus = await runGitSnippet(
    workspace,
    ['status', '--short'],
    runner,
    DEFAULT_DIFF_CONTEXT_CHARS / 4,
  );
  reviewContext.diffStat = await runGitSnippet(
    workspace,
    ['diff', '--stat'],
    runner,
    DEFAULT_DIFF_CONTEXT_CHARS / 4,
  );
  reviewContext.diffPatch = await runGitSnippet(
    workspace,
    ['diff', '--no-color', '--unified=0'],
    runner,
    DEFAULT_DIFF_CONTEXT_CHARS,
  );

  return reviewContext;
}

/**
 * Builds the research prompt sent to ChatGPT.
 */
export function buildResearchPrompt(input: ResearchPromptInput): string {
  const sections: string[] = [];

  sections.push(`# External Research Brief

You are assisting an automated coding benchmark harness.
Produce a concise, high-signal research brief that improves the subsequent
planning and implementation work.

## User Task
${input.taskPrompt}

## Workspace
${input.workspace}
`);

  if (input.planningHints) {
    const challenges = input.planningHints.keyTechnicalChallenges ?? [];
    sections.push(`## Startup Planning Hints
- Estimated complexity: ${input.planningHints.estimatedComplexity}
- Suggested milestones:
${formatBullets(input.planningHints.suggestedMilestones)}
- Key technical challenges:
${formatBullets(challenges.length > 0 ? challenges : ['None supplied'])}
`);
  }

  if (input.researchQuestions && input.researchQuestions.length > 0) {
    sections.push(`## Research Questions
${formatBullets(input.researchQuestions)}
`);
  }

  sections.push(`## Output Requirements
Return Markdown with these sections:
1. Technical Approach
2. Dependencies And Constraints
3. Risks And Failure Modes
4. Tests And Verification
5. Planning Notes

Constraints:
- Be specific and actionable.
- Prefer compact bullets over long prose.
- Focus on correctness, edge cases, and likely benchmark pitfalls.
`);

  return sections.join('\n');
}

/**
 * Builds the planning prompt sent to ChatGPT before status-file creation.
 */
export function buildPlanningBriefPrompt(input: PlanningBriefPromptInput): string {
  const sections: string[] = [];

  sections.push(`# External Planning Brief

You are assisting the planning phase of an automated coding benchmark harness.
Produce a milestone-oriented brief that helps another agent create a high-quality
status file and execution plan.

## User Task
${input.taskPrompt}

## Workspace
${input.workspace}
`);

  if (input.planningHints) {
    const challenges = input.planningHints.keyTechnicalChallenges ?? [];
    sections.push(`## Startup Planning Hints
- Estimated complexity: ${input.planningHints.estimatedComplexity}
- Suggested milestones:
${formatBullets(input.planningHints.suggestedMilestones)}
- Key technical challenges:
${formatBullets(challenges.length > 0 ? challenges : ['None supplied'])}
`);
  }

  if (input.researchBrief) {
    sections.push(`## External Research Brief
\`\`\`
${input.researchBrief}
\`\`\`
`);
  }

  sections.push(`## Output Requirements
Return Markdown with these sections:
1. Recommended Milestones
2. Deliverables Per Milestone
3. Verification Matrix
4. Dependency Order
5. Review Traps

Constraints:
- Keep milestones concrete and realistically completable.
- Prefer testable deliverables and explicit verification.
- Call out likely regressions and hidden edge cases.
`);

  return sections.join('\n');
}

/**
 * Builds the review prompt sent to ChatGPT.
 */
export function buildReviewPrompt(input: ReviewPromptInput): string {
  const sections: string[] = [];

  sections.push(`# External Review Brief

You are assisting the review phase of an automated coding benchmark harness.
Provide a concise review brief that helps reviewers catch correctness bugs,
risky assumptions, regressions, and missing tests.

## Original Task
${input.taskPrompt}

## Current Milestone
- ID: ${input.milestone.id}
- Name: ${input.milestone.name}
- Status: ${input.milestone.status}

## Active Reviewers
${formatBullets(input.reviewers)}
`);

  if (input.milestone.deliverables.length > 0) {
    sections.push(`## Milestone Deliverables
${formatBullets(
  input.milestone.deliverables.map(
    deliverable => `[${deliverable.completed ? 'x' : ' '}] ${deliverable.description}`,
  ),
)}
`);
  }

  if (input.milestone.verification.length > 0) {
    sections.push(`## Verification Expectations
${formatBullets(
  input.milestone.verification.map(
    verification =>
      `${verification.testName}: ${verification.description} (${verification.status})`,
  ),
)}
`);
  }

  if (input.reviewContext?.gitStatus) {
    sections.push(`## Git Status
\`\`\`
${input.reviewContext.gitStatus}
\`\`\`
`);
  }

  if (input.reviewContext?.diffStat) {
    sections.push(`## Diff Stat
\`\`\`
${input.reviewContext.diffStat}
\`\`\`
`);
  }

  if (input.reviewContext?.diffPatch) {
    sections.push(`## Diff Patch
\`\`\`diff
${input.reviewContext.diffPatch}
\`\`\`
`);
  }

  sections.push(`## Output Requirements
Return Markdown with these sections:
1. Highest-Risk Bugs
2. Missing Tests
3. Review Priorities By Reviewer
4. Suggested Fixes

Constraints:
- Prioritize correctness and behavioral regressions over style.
- Call out missing verification coverage explicitly.
- Keep the brief concise and easy to scan.
`);

  return sections.join('\n');
}

/**
 * Truncates auxiliary output to a size suitable for feeding back into agent
 * prompts while keeping the leading, highest-signal content.
 */
export function truncateForAgentContext(
  text: string,
  maxChars = DEFAULT_AGENT_CONTEXT_CHARS,
): string {
  const normalized = normalizeOutput(text);
  if (normalized.length <= maxChars) {
    return normalized;
  }

  return `${normalized.slice(0, maxChars).trimEnd()}\n...[truncated]`;
}

function normalizeOutput(text: string): string {
  return text.trim();
}

function formatBullets(items: string[]): string {
  return items.map(item => `- ${item}`).join('\n');
}

async function runGitSnippet(
  workspace: string,
  args: string[],
  runner: ExecFileRunner,
  maxChars: number,
): Promise<string | undefined> {
  try {
    const { stdout } = await runner('git', args, {
      cwd: workspace,
      maxBuffer: DEFAULT_MAX_BUFFER_BYTES,
      timeout: 30000,
    });
    const output = normalizeOutput(stdout);
    if (!output) {
      return undefined;
    }
    return output.length <= maxChars ? output : `${output.slice(0, maxChars).trimEnd()}\n...[truncated]`;
  } catch {
    return undefined;
  }
}

function extractExecErrorStream(
  error: unknown,
  stream: 'stdout' | 'stderr',
): string | undefined {
  if (!error || typeof error !== 'object' || !(stream in error)) {
    return undefined;
  }

  const value = (error as Record<'stdout' | 'stderr', unknown>)[stream];
  return typeof value === 'string' ? value.trim() : undefined;
}
