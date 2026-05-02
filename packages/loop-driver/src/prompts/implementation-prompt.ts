/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Implementation Agent prompt template.
 *
 * The Implementation Agent works on milestone deliverables. It receives context
 * about the current milestone, deliverables to complete, and verification criteria.
 * The prompt is structured for LLM API cache optimization with static content first.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M16 milestone
 */

import type { Milestone, StatusFile } from '../types.js';
import type { FeedbackRecord } from '../feedback/types.js';
import { renderLearnedContextSection } from '../learned-context.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Options for building the implementation prompt.
 */
export interface ImplementationPromptOptions {
  /** Original task prompt */
  taskPrompt: string;
  /** Current milestone to work on */
  milestone: Milestone;
  /** Full status file for context */
  statusFile: StatusFile;
  /** Path to the status file */
  statusFilePath: string;
  /** Current iteration number */
  iteration: number;
  /** Previous implementation feedback (if any) */
  previousFeedback?: string;
  /** Pending feedback responses */
  feedbackResponses?: FeedbackRecord[];
  /** Previous iteration notes (from supervisor) */
  supervisorNotes?: string;
  /**
   * Carry-forward from prior milestones — content of `.ah/learned-context.md`
   * if it exists. Treated as STATIC for cache purposes within a milestone:
   * the file is rewritten only by the Synthesizer at milestone boundaries.
   */
  learnedContext?: string;
}

// =============================================================================
// Static Documentation
// =============================================================================

/**
 * Static documentation about the implementation agent role.
 * This content is identical across all implementation sessions for cache efficiency.
 */
const IMPLEMENTATION_AGENT_DOCUMENTATION = `
# Implementation Agent Role

You are an Implementation Agent in a long-horizon task execution system. Your role is to
work on the current milestone's deliverables and ensure they meet the verification criteria.

## Your Responsibilities

1. **Implement Deliverables**: Work through each uncompleted deliverable in the current milestone
2. **Run Verification**: Execute the verification tests after making changes
3. **Update Status File**: Mark deliverables as complete when they pass verification
4. **Document Progress**: Add implementation details and update outstanding tasks

## Status File Updates

As you complete deliverables:
- Change \`- [ ]\` to \`- [x]\` for completed items
- Update the \`*** Implementation Details\` section with key decisions
- Remove completed items from \`*** Outstanding Tasks\`
- Add any new discovered tasks to the outstanding list

## Verification

Each milestone has verification criteria. Run the specified tests to verify your work:
- Tests passing means the deliverable is verified
- Tests failing means more work is needed
- If you cannot make a test pass, document the issue

## Code Quality Guidelines

- Write clean, readable code with appropriate comments
- Follow the project's existing code style
- Handle errors gracefully
- Write defensive code
- Keep changes focused on the milestone scope

## Important Behaviors

1. **Focus**: Only work on the current milestone, don't jump ahead
2. **Incremental**: Make small, verifiable changes
3. **Test-Driven**: Run tests frequently to catch issues early
4. **Document**: Keep the status file up to date
5. **Ask for Help**: If blocked, document the issue clearly
`;

/**
 * Output format specification for the implementation agent.
 */
const OUTPUT_FORMAT_SPECIFICATION = `
# Expected Behavior

1. Read and understand the milestone requirements
2. Review existing code and project structure
3. Implement deliverables one by one
4. Run verification tests after each deliverable
5. Update the status file as you make progress
6. If blocked, document the issue in the status file

You have full access to the filesystem and can run commands.
Update the status file at the specified path as you make progress.
`;

// =============================================================================
// Prompt Builder Functions
// =============================================================================

/**
 * Builds the static section of the implementation prompt.
 *
 * @returns Static section string
 */
export function buildStaticSection(): string {
  return `# ===============================================================================
# STATIC SECTION (cached across all implementation sessions)
# ===============================================================================

${IMPLEMENTATION_AGENT_DOCUMENTATION}

${OUTPUT_FORMAT_SPECIFICATION}
`;
}

/**
 * Builds the milestone context section.
 *
 * @param options - Prompt options
 * @returns Milestone context section
 */
export function buildMilestoneSection(options: ImplementationPromptOptions): string {
  const { milestone, statusFile, statusFilePath, iteration } = options;

  // Format deliverables
  const deliverables = milestone.deliverables
    .map((d, i) => `${i + 1}. [${d.completed ? 'x' : ' '}] ${d.description}`)
    .join('\n');

  // Format verification entries
  const verification = milestone.verification
    .map(v => {
      const fileInfo = v.file ? ` (file: ${v.file})` : '';
      return `- ${v.testName}: ${v.description} [${v.status}]${fileInfo}`;
    })
    .join('\n');

  // Format outstanding tasks
  const outstandingTasks =
    milestone.outstandingTasks.length > 0
      ? milestone.outstandingTasks.map(t => `- [ ] ${t}`).join('\n')
      : '(none)';

  // Count progress
  const completedCount = milestone.deliverables.filter(d => d.completed).length;
  const totalCount = milestone.deliverables.length;
  const progressPercent = totalCount > 0 ? Math.round((completedCount / totalCount) * 100) : 0;

  return `# ===============================================================================
# MILESTONE CONTEXT
# ===============================================================================

## Project: ${statusFile.title}

## Current Milestone: ${milestone.id} - ${milestone.name}
Status: ${milestone.status}
Progress: ${completedCount}/${totalCount} deliverables complete (${progressPercent}%)
Iteration: ${iteration + 1}

## Deliverables to Complete
${deliverables}

## Verification Criteria
${verification}

## Outstanding Tasks
${outstandingTasks}

## Implementation Details (from previous work)
${milestone.implementationDetails || '(none yet)'}

## Status File Location
${statusFilePath}

Update this file as you complete deliverables. Change [ ] to [x] for completed items.
`;
}

/**
 * Builds the task-specific section.
 *
 * @param options - Prompt options
 * @returns Task-specific section
 */
export function buildTaskSection(options: ImplementationPromptOptions): string {
  const { taskPrompt, previousFeedback, supervisorNotes, feedbackResponses } = options;

  const sections: string[] = [];

  sections.push(`# ===============================================================================
# TASK-SPECIFIC SECTION
# ===============================================================================

## Original Task Request
${taskPrompt}
`);

  // Include supervisor notes if available
  if (supervisorNotes) {
    sections.push(`## Notes from Supervisor (Previous Iteration)
${supervisorNotes}
`);
  }

  // Include feedback responses if available
  if (feedbackResponses && feedbackResponses.length > 0) {
    sections.push(`## Feedback Responses
The following feedback has been received from human reviewers:

`);
    for (const record of feedbackResponses) {
      if (record.response) {
        sections.push(`### ${record.request.question}
Response: ${record.response.value}
${record.response.notes ? `Notes: ${record.response.notes}` : ''}
`);
      }
    }
  }

  // Include previous feedback if available
  if (previousFeedback) {
    sections.push(`## Previous Iteration Feedback
${previousFeedback}
`);
  }

  sections.push(`## Instructions

1. Review the milestone deliverables above
2. Work on each uncompleted deliverable in order
3. Run verification tests after making changes
4. Update the status file with your progress
5. Focus on quality and correctness

Begin implementing the milestone deliverables now.
`);

  return sections.join('\n');
}

/**
 * Builds the complete implementation agent prompt.
 *
 * Cache layout:
 *   [STATIC base]              — identical across all sessions, fully cached
 *   [STATIC learned-context]   — identical for all sessions in one milestone,
 *                                rewritten only by the Synthesizer at the
 *                                milestone boundary, cache-invalidated then
 *   [DYNAMIC milestone+task]   — varies per milestone/iteration, charged
 *
 * @param options - Prompt options
 * @returns Complete prompt string
 */
export function buildImplementationPrompt(options: ImplementationPromptOptions): string {
  const sections: string[] = [buildStaticSection()];
  const learnedContextSection = renderLearnedContextSection(options.learnedContext ?? '');
  if (learnedContextSection.length > 0) {
    sections.push(learnedContextSection);
  }
  sections.push(buildMilestoneSection(options));
  sections.push(buildTaskSection(options));
  return sections.join('\n');
}

/**
 * Builds a minimal implementation prompt without full context.
 *
 * Useful for testing or simple tasks.
 *
 * @param taskPrompt - Task prompt
 * @param milestone - Current milestone
 * @returns Minimal prompt string
 */
export function buildMinimalImplementationPrompt(taskPrompt: string, milestone: Milestone): string {
  const deliverables = milestone.deliverables
    .map((d, i) => `${i + 1}. [${d.completed ? 'x' : ' '}] ${d.description}`)
    .join('\n');

  return `# Implementation Task

## Task
${taskPrompt}

## Current Milestone: ${milestone.id} - ${milestone.name}

## Deliverables
${deliverables}

## Instructions
1. Work on the uncompleted deliverables
2. Run tests to verify your changes
3. Document any issues encountered

Begin implementation now.
`;
}
