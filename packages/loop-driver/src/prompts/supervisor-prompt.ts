/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supervisor Agent prompt template.
 *
 * The Supervisor Agent evaluates overall progress after reviews and decides
 * the next action for the loop. It can continue development, request more
 * reviews, advance milestones, complete the task, or signal blocking issues.
 *
 * @see specs/Long-Horizon-Task-Execution.md
 * @see specs/Long-Horizon-Loop-Driver.status.org - M16 milestone
 */

import type { Milestone, StatusFile, SupervisorDecision } from '../types.js';
import { ADDRESSED_LINE_RULE } from './deliverables.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Reviewer output following Shared Review Harness schema.
 */
export interface ReviewerOutput {
  reviewerType: string;
  fixesApplied: string[];
  blockingIssues: string[];
  warnings: string[];
}

/**
 * Options for building the supervisor prompt.
 */
export interface SupervisorPromptOptions {
  /** Current milestone */
  milestone: Milestone;
  /** Full status file */
  statusFile: StatusFile;
  /** Outputs from all reviewers */
  reviewerOutputs: ReviewerOutput[];
  /** Current iteration number */
  iteration: number;
  /** Maximum iterations allowed */
  maxIterations: number;
  /** Implementation session status */
  implementationStatus?: string;
  /** Test results (if available) */
  testResults?: string;
  /** Pending feedback requests */
  pendingFeedback?: number;
}

// =============================================================================
// Static Documentation
// =============================================================================

/**
 * Static documentation about the supervisor role.
 */
const SUPERVISOR_DOCUMENTATION = `
# Supervisor Agent Role

You are the Supervisor Agent in a long-horizon task execution system. Your role is to
evaluate the overall progress after each iteration and decide the next action for the loop.

## Your Responsibilities

1. **Evaluate Progress**: Review implementation and reviewer feedback
2. **Assess Milestone Status**: Determine if deliverables are complete
3. **Make Decisions**: Choose the appropriate next action
4. **Update Status File**: Mark completed deliverables and update status

## Available Decisions

### CONTINUE_DEVELOPMENT
Continue implementation work on the current milestone.
**Use when**: There are still uncompleted deliverables or blocking issues to resolve.

### NEW_REVIEW_ROUND
Request another round of reviews with different or additional reviewers.
**Use when**: Previous reviews were incomplete or you need different perspectives.

### MILESTONE_COMPLETE
The current milestone is complete, advance to the next one.
**Use when**: All deliverables are done and verified, no blocking issues remain.

### DEVELOPMENT_COMPLETE
All milestones are complete, the entire task is finished.
**Use when**: The final milestone is complete and all goals achieved.

### BLOCKED
Cannot proceed without human intervention.
**Use when**: There's an external blocker or decision needed from the user.

### ABANDONED
The task cannot be completed and should be abandoned.
**Use when**: Fundamental issues make the task impossible (last resort).

## Decision Framework

1. Check if all deliverables are marked complete
2. Check if verification tests are passing
3. Check if there are blocking issues from reviewers
4. Consider iteration count vs max iterations
5. Make the appropriate decision

## Status File Updates

Before making your decision, you should:
- Mark completed deliverables as [x]
- ${ADDRESSED_LINE_RULE}
- Update milestone status if needed
- Add any important notes to implementation details
`;

/**
 * Output format specification.
 */
const OUTPUT_FORMAT_SPECIFICATION = `
# Output Format

Write your decision to /tmp/supervisor_decision.json in this format:

\`\`\`json
{
  "decision": "CONTINUE_DEVELOPMENT | NEW_REVIEW_ROUND | MILESTONE_COMPLETE | DEVELOPMENT_COMPLETE | BLOCKED | ABANDONED",
  "reasoning": "Detailed explanation of your decision",
  "statusUpdates": {
    "deliverablesCompleted": [0, 2],
    "verificationStatus": {
      "test_name": "passing"
    },
    "notes": "Optional notes to add to implementation details"
  }
}
\`\`\`

## Field Descriptions

- **decision**: One of the valid decision values (required)
- **reasoning**: Detailed explanation of why you made this decision (required)
- **statusUpdates**: Optional updates to apply to the status file
  - **deliverablesCompleted**: Array of deliverable indices now complete
  - **verificationStatus**: Map of test names to their new status
  - **notes**: Notes to append to implementation details
`;

// =============================================================================
// Prompt Builder Functions
// =============================================================================

/**
 * Builds the static section of the supervisor prompt.
 *
 * @returns Static section string
 */
export function buildStaticSection(): string {
  return `# ===============================================================================
# STATIC SECTION (cached across all supervisor sessions)
# ===============================================================================

${SUPERVISOR_DOCUMENTATION}

${OUTPUT_FORMAT_SPECIFICATION}
`;
}

/**
 * Builds the milestone context section.
 *
 * @param options - Prompt options
 * @returns Context section string
 */
export function buildMilestoneSection(options: SupervisorPromptOptions): string {
  const { milestone, statusFile, iteration, maxIterations } = options;

  // Count progress
  const completedCount = milestone.deliverables.filter(d => d.completed).length;
  const totalCount = milestone.deliverables.length;
  const progressPercent = totalCount > 0 ? Math.round((completedCount / totalCount) * 100) : 0;

  // Format deliverables
  const deliverables = milestone.deliverables
    .map((d, i) => `${i}. [${d.completed ? 'x' : ' '}] ${d.description}`)
    .join('\n');

  // Format verification
  const verification = milestone.verification
    .map(v => `- ${v.testName}: ${v.description} [${v.status}]`)
    .join('\n');

  // Check remaining milestones
  const currentIndex = statusFile.milestones.findIndex(m => m.id === milestone.id);
  const remainingMilestones = statusFile.milestones.length - currentIndex - 1;

  return `# ===============================================================================
# MILESTONE CONTEXT
# ===============================================================================

## Project: ${statusFile.title}

## Current Milestone: ${milestone.id} - ${milestone.name}
Status: ${milestone.status}
Progress: ${completedCount}/${totalCount} deliverables (${progressPercent}%)
Iteration: ${iteration + 1} of ${maxIterations} max
Remaining Milestones: ${remainingMilestones}

## Deliverables (index, status, description)
${deliverables}

## Verification Criteria
${verification}
`;
}

/**
 * Builds the review summary section.
 *
 * @param options - Prompt options
 * @returns Review summary section
 */
export function buildReviewSummarySection(options: SupervisorPromptOptions): string {
  const { reviewerOutputs, implementationStatus, testResults } = options;

  const sections: string[] = [];

  sections.push(`# ===============================================================================
# REVIEW SUMMARY
# ===============================================================================

## Implementation Status: ${implementationStatus ?? 'completed'}
`);

  if (testResults) {
    sections.push(`## Test Results
${testResults}
`);
  }

  if (reviewerOutputs.length === 0) {
    sections.push(`## Reviewer Feedback
No reviews were conducted this iteration.
`);
  } else {
    sections.push(`## Reviewer Feedback\n`);

    for (const output of reviewerOutputs) {
      sections.push(`### ${output.reviewerType}
- Fixes Applied: ${output.fixesApplied.length}
- Blocking Issues: ${output.blockingIssues.length}
- Warnings: ${output.warnings.length}
`);

      if (output.fixesApplied.length > 0) {
        sections.push(`**Fixes:**
${output.fixesApplied.map(f => `- ${f}`).join('\n')}
`);
      }

      if (output.blockingIssues.length > 0) {
        sections.push(`**Blocking Issues:**
${output.blockingIssues.map(i => `- ${i}`).join('\n')}
`);
      }

      if (output.warnings.length > 0) {
        sections.push(`**Warnings:**
${output.warnings.map(w => `- ${w}`).join('\n')}
`);
      }
    }

    // Aggregate blocking issues
    const allBlockingIssues = reviewerOutputs.flatMap(r => r.blockingIssues);
    if (allBlockingIssues.length > 0) {
      sections.push(`## All Blocking Issues (${allBlockingIssues.length})
${allBlockingIssues.map((issue, i) => `${i + 1}. ${issue}`).join('\n')}
`);
    }
  }

  return sections.join('\n');
}

/**
 * Builds the decision guidance section.
 *
 * @param options - Prompt options
 * @returns Decision guidance section
 */
export function buildDecisionGuidanceSection(options: SupervisorPromptOptions): string {
  const { milestone, reviewerOutputs, iteration, maxIterations, pendingFeedback } = options;

  const completedCount = milestone.deliverables.filter(d => d.completed).length;
  const totalCount = milestone.deliverables.length;
  const allBlockingIssues = reviewerOutputs.flatMap(r => r.blockingIssues);

  const guidance: string[] = [];

  guidance.push(`# ===============================================================================
# DECISION GUIDANCE
# ===============================================================================

## Current Situation Analysis
`);

  // Deliverable status
  if (completedCount === totalCount) {
    guidance.push(`- All ${totalCount} deliverables are marked complete`);
  } else {
    guidance.push(`- ${totalCount - completedCount} deliverables remain incomplete`);
  }

  // Blocking issues
  if (allBlockingIssues.length > 0) {
    guidance.push(`- There are ${allBlockingIssues.length} blocking issues to resolve`);
  } else {
    guidance.push(`- No blocking issues from reviewers`);
  }

  // Iteration status
  if (iteration >= maxIterations - 1) {
    guidance.push(`- This is the last allowed iteration (${iteration + 1}/${maxIterations})`);
  } else {
    guidance.push(`- ${maxIterations - iteration - 1} iterations remaining`);
  }

  // Pending feedback
  if (pendingFeedback && pendingFeedback > 0) {
    guidance.push(`- ${pendingFeedback} pending feedback requests awaiting response`);
  }

  guidance.push(`
## Decision Recommendation

Based on the above:`);

  if (allBlockingIssues.length > 0) {
    guidance.push(`
- **Recommended: CONTINUE_DEVELOPMENT** to resolve blocking issues
- Consider BLOCKED if issues require human input
`);
  } else if (completedCount < totalCount) {
    guidance.push(`
- **Recommended: CONTINUE_DEVELOPMENT** to complete remaining deliverables
`);
  } else {
    guidance.push(`
- All deliverables appear complete with no blocking issues
- **Recommended: MILESTONE_COMPLETE** to advance to next milestone
- Or DEVELOPMENT_COMPLETE if this was the final milestone
`);
  }

  return guidance.join('\n');
}

/**
 * Builds the instructions section.
 *
 * @returns Instructions section
 */
export function buildInstructionsSection(): string {
  return `# ===============================================================================
# YOUR TASK
# ===============================================================================

1. Review the milestone status and reviewer feedback
2. Assess whether the milestone is complete
3. Consider any blocking issues that need resolution
4. Make your decision based on the guidance above
5. Write your decision to /tmp/supervisor_decision.json

Decision checklist:
- [ ] All deliverables complete? -> Consider MILESTONE_COMPLETE
- [ ] Blocking issues exist? -> CONTINUE_DEVELOPMENT to fix them
- [ ] Need human input? -> BLOCKED
- [ ] Final milestone done? -> DEVELOPMENT_COMPLETE
- [ ] Impossible to proceed? -> ABANDONED (last resort)

Begin your evaluation and write your decision now.
`;
}

/**
 * Builds the complete supervisor agent prompt.
 *
 * @param options - Prompt options
 * @returns Complete prompt string
 */
export function buildSupervisorPrompt(options: SupervisorPromptOptions): string {
  return [
    buildStaticSection(),
    buildMilestoneSection(options),
    buildReviewSummarySection(options),
    buildDecisionGuidanceSection(options),
    buildInstructionsSection(),
  ].join('\n');
}

/**
 * Builds a minimal supervisor prompt.
 *
 * @param milestone - Current milestone
 * @param reviewerOutputs - Reviewer outputs
 * @returns Minimal prompt string
 */
export function buildMinimalSupervisorPrompt(
  milestone: Milestone,
  reviewerOutputs: ReviewerOutput[],
): string {
  const blockingIssues = reviewerOutputs.flatMap(r => r.blockingIssues);
  const completedCount = milestone.deliverables.filter(d => d.completed).length;
  const totalCount = milestone.deliverables.length;

  return `# Supervisor Decision

## Milestone: ${milestone.id} - ${milestone.name}
Deliverables: ${completedCount}/${totalCount} complete
Blocking Issues: ${blockingIssues.length}

## Decisions Available
- CONTINUE_DEVELOPMENT: More work needed
- NEW_REVIEW_ROUND: Need more reviews
- MILESTONE_COMPLETE: This milestone is done
- DEVELOPMENT_COMPLETE: All work is done
- BLOCKED: Need human help
- ABANDONED: Cannot complete

## Output
Write to /tmp/supervisor_decision.json:
{
  "decision": "DECISION_VALUE",
  "reasoning": "explanation"
}

Make your decision now.
`;
}

/**
 * Gets a human-readable description of a supervisor decision.
 *
 * @param decision - Supervisor decision
 * @returns Description string
 */
export function getDecisionDescription(decision: SupervisorDecision): string {
  const descriptions: Record<SupervisorDecision, string> = {
    CONTINUE_DEVELOPMENT: 'Continue working on the current milestone',
    NEW_REVIEW_ROUND: 'Request another round of reviews',
    MILESTONE_COMPLETE: 'Advance to the next milestone',
    DEVELOPMENT_COMPLETE: 'Mark the entire task as complete',
    BLOCKED: 'Task is blocked and needs human intervention',
    ABANDONED: 'Task has been abandoned',
  };
  return descriptions[decision];
}

/**
 * Gets the next phase for a supervisor decision.
 *
 * @param decision - Supervisor decision
 * @returns Next phase to transition to
 */
export function getNextPhaseForDecision(
  decision: SupervisorDecision,
): 'implementation' | 'review' | 'paused' | 'completed' | 'failed' {
  switch (decision) {
    case 'CONTINUE_DEVELOPMENT':
    case 'MILESTONE_COMPLETE':
      return 'implementation';
    case 'NEW_REVIEW_ROUND':
      return 'review';
    case 'BLOCKED':
      return 'paused';
    case 'DEVELOPMENT_COMPLETE':
      return 'completed';
    case 'ABANDONED':
      return 'failed';
  }
}
