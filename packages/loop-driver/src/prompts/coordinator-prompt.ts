/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Coordinator Agent prompt template.
 *
 * The Coordinator Agent reviews the implementation session results and decides
 * which reviewers should examine the changes. It can also signal abandonment
 * if the implementation appears to have failed catastrophically.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M16 milestone
 */

import type { Milestone, StatusFile } from '../types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Options for building the coordinator prompt.
 */
export interface CoordinatorPromptOptions {
  /** Current milestone */
  milestone: Milestone;
  /** Full status file for context */
  statusFile: StatusFile;
  /** Implementation session status */
  implementationStatus: string;
  /** Implementation session summary (if available) */
  implementationSummary?: string;
  /** Git diff of changes made */
  diffSummary?: string;
  /** Current iteration number */
  iteration: number;
}

/**
 * Available reviewer types.
 */
export const AVAILABLE_REVIEWERS = [
  {
    id: 'code-quality',
    name: 'Code Quality Reviewer',
    description: 'Reviews code style, patterns, best practices, and maintainability',
    when: 'Always recommended for significant code changes',
  },
  {
    id: 'security',
    name: 'Security Reviewer',
    description:
      'Reviews for security vulnerabilities, input validation, and sensitive data handling',
    when: 'Recommended for auth, data handling, or API changes',
  },
  {
    id: 'testing',
    name: 'Testing Reviewer',
    description: 'Reviews test coverage, test quality, and edge case handling',
    when: 'Recommended when new features lack tests or tests are failing',
  },
  {
    id: 'documentation',
    name: 'Documentation Reviewer',
    description: 'Reviews documentation completeness, API docs, and README updates',
    when: 'Recommended for new APIs, public interfaces, or user-facing features',
  },
  {
    id: 'architecture',
    name: 'Architecture Reviewer',
    description: 'Reviews architectural decisions, component boundaries, and design patterns',
    when: 'Recommended for structural changes or new components',
  },
  {
    id: 'performance',
    name: 'Performance Reviewer',
    description:
      'Reviews for performance issues, N+1 queries, memory leaks, and optimization opportunities',
    when: 'Recommended for data-heavy operations or performance-critical paths',
  },
];

// =============================================================================
// Static Documentation
// =============================================================================

/**
 * Static documentation about the coordinator role.
 */
const COORDINATOR_DOCUMENTATION = `
# Coordinator Agent Role

You are a Coordinator Agent in a long-horizon task execution system. Your role is to
review the implementation session results and decide which specialized reviewers should
examine the changes.

## Your Responsibilities

1. **Review Implementation Results**: Understand what the implementation agent accomplished
2. **Assess Quality**: Determine if the implementation succeeded or needs more work
3. **Select Reviewers**: Choose which reviewers should examine the changes
4. **Signal Abandonment**: If the task cannot proceed, signal abandonment with a reason

## Decision Framework

### Implementation Assessment
- Did the implementation session complete successfully?
- Were the targeted deliverables addressed?
- Are there any obvious issues or failures?

### Reviewer Selection Criteria
Consider selecting reviewers based on:
- **code-quality**: For any significant code changes
- **security**: For auth, data handling, or API changes
- **testing**: When tests are missing or failing
- **documentation**: For new APIs or user-facing features
- **architecture**: For structural changes
- **performance**: For data-heavy or performance-critical changes

### When to Abandon
Signal abandonment if:
- The implementation agent clearly failed to understand the task
- There's a fundamental blocker that cannot be resolved by implementation
- The task requires capabilities the system doesn't have
- Repeated iterations show no progress

## Output Requirements

You must write a JSON file to /tmp/coordinator_output.json with your decision.
`;

/**
 * Output format specification.
 */
const OUTPUT_FORMAT_SPECIFICATION = `
# Output Format

Write your decision to /tmp/coordinator_output.json in this format:

\`\`\`json
{
  "selectedReviewers": ["code-quality", "testing"],
  "reasoning": "Selected code-quality for general review and testing because new features were added without tests.",
  "abandoned": false
}
\`\`\`

Or if abandoning:

\`\`\`json
{
  "selectedReviewers": [],
  "reasoning": "",
  "abandoned": true,
  "abandonmentReason": "The implementation agent misunderstood the task fundamentally..."
}
\`\`\`

## Field Descriptions

- **selectedReviewers**: Array of reviewer IDs to invoke (can be empty if no review needed)
- **reasoning**: Explanation of why you selected these reviewers
- **abandoned**: Set to true only if the task cannot proceed
- **abandonmentReason**: Required if abandoned is true, explains the blocker
`;

// =============================================================================
// Prompt Builder Functions
// =============================================================================

/**
 * Builds the static section of the coordinator prompt.
 *
 * @returns Static section string
 */
export function buildStaticSection(): string {
  return `# ===============================================================================
# STATIC SECTION (cached across all coordinator sessions)
# ===============================================================================

${COORDINATOR_DOCUMENTATION}

## Available Reviewers

${AVAILABLE_REVIEWERS.map(
  r => `### ${r.name} (\`${r.id}\`)
${r.description}
**When to use**: ${r.when}
`,
).join('\n')}

${OUTPUT_FORMAT_SPECIFICATION}
`;
}

/**
 * Builds the context section with milestone and implementation info.
 *
 * @param options - Prompt options
 * @returns Context section string
 */
export function buildContextSection(options: CoordinatorPromptOptions): string {
  const { milestone, statusFile, iteration } = options;

  // Count deliverable progress
  const completedCount = milestone.deliverables.filter(d => d.completed).length;
  const totalCount = milestone.deliverables.length;
  const progressPercent = totalCount > 0 ? Math.round((completedCount / totalCount) * 100) : 0;

  // Format deliverables status
  const deliverables = milestone.deliverables
    .map((d, i) => `${i + 1}. [${d.completed ? 'x' : ' '}] ${d.description}`)
    .join('\n');

  return `# ===============================================================================
# CONTEXT SECTION
# ===============================================================================

## Project: ${statusFile.title}

## Current Milestone: ${milestone.id} - ${milestone.name}
Status: ${milestone.status}
Progress: ${completedCount}/${totalCount} deliverables (${progressPercent}%)
Iteration: ${iteration + 1}

## Deliverables
${deliverables}
`;
}

/**
 * Builds the implementation results section.
 *
 * @param options - Prompt options
 * @returns Implementation results section
 */
export function buildImplementationResultsSection(options: CoordinatorPromptOptions): string {
  const { implementationStatus, implementationSummary, diffSummary } = options;

  const sections: string[] = [];

  sections.push(`# ===============================================================================
# IMPLEMENTATION RESULTS
# ===============================================================================

## Implementation Session Status: ${implementationStatus}
`);

  if (implementationSummary) {
    sections.push(`## Implementation Summary
${implementationSummary}
`);
  }

  if (diffSummary) {
    sections.push(`## Changes Made (Diff Summary)
\`\`\`
${diffSummary}
\`\`\`
`);
  }

  return sections.join('\n');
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

1. Review the implementation results above
2. Assess whether the implementation succeeded
3. Determine which reviewers should examine the changes
4. Write your decision to /tmp/coordinator_output.json

Consider:
- What types of changes were made?
- Are there any obvious quality issues?
- Do the changes need security review?
- Is test coverage adequate?
- Is documentation up to date?

If the implementation completely failed and cannot be salvaged, set \`abandoned: true\`.
Otherwise, select appropriate reviewers for the changes made.

Begin your analysis and write your decision now.
`;
}

/**
 * Builds the complete coordinator agent prompt.
 *
 * @param options - Prompt options
 * @returns Complete prompt string
 */
export function buildCoordinatorPrompt(options: CoordinatorPromptOptions): string {
  return [
    buildStaticSection(),
    buildContextSection(options),
    buildImplementationResultsSection(options),
    buildInstructionsSection(),
  ].join('\n');
}

/**
 * Builds a minimal coordinator prompt.
 *
 * @param milestone - Current milestone
 * @param implementationStatus - Status from implementation session
 * @returns Minimal prompt string
 */
export function buildMinimalCoordinatorPrompt(
  milestone: Milestone,
  implementationStatus: string,
): string {
  const reviewerList = AVAILABLE_REVIEWERS.map(r => `- ${r.id}: ${r.description}`).join('\n');

  return `# Coordinator Review Task

## Context
Reviewing implementation for milestone ${milestone.id}: ${milestone.name}
Implementation status: ${implementationStatus}

## Available Reviewers
${reviewerList}

## Your Task
1. Assess the implementation results
2. Select appropriate reviewers
3. Write decision to /tmp/coordinator_output.json

Output format:
{
  "selectedReviewers": ["reviewer-id"],
  "reasoning": "explanation",
  "abandoned": false
}

Begin your analysis now.
`;
}
