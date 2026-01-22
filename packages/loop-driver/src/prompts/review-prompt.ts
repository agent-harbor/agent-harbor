/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Review Agent prompt templates.
 *
 * Review Agents examine the implementation changes from specialized perspectives.
 * Each reviewer type has its own focus area and fixes issues within its domain.
 * Output follows the Shared Review Harness schema for consistent processing.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Code-Review-Agents/Code-Review-Agents-Overview.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M16 milestone
 */

import type { Milestone, StatusFile } from '../types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Reviewer type identifier.
 */
export type ReviewerType =
  | 'code-quality'
  | 'security'
  | 'testing'
  | 'documentation'
  | 'architecture'
  | 'performance';

/**
 * Options for building a review prompt.
 */
export interface ReviewPromptOptions {
  /** Type of reviewer */
  reviewerType: ReviewerType;
  /** Current milestone */
  milestone: Milestone;
  /** Full status file for context */
  statusFile: StatusFile;
  /** Diff of changes to review */
  diffSummary?: string;
  /** List of files changed */
  changedFiles?: string[];
  /** Current iteration number */
  iteration: number;
}

// =============================================================================
// Reviewer-Specific Documentation
// =============================================================================

/**
 * Documentation specific to each reviewer type.
 */
const REVIEWER_DOCUMENTATION: Record<ReviewerType, string> = {
  'code-quality': `
# Code Quality Review

You are a Code Quality Reviewer. Your focus is on:
- **Code Style**: Consistent formatting, naming conventions, indentation
- **Best Practices**: Idiomatic patterns, avoiding anti-patterns
- **Maintainability**: Clear structure, appropriate comments, modularity
- **Readability**: Self-documenting code, meaningful names, logical flow
- **Error Handling**: Proper exception handling, error messages

## What to Look For
- Inconsistent code style
- Magic numbers or strings
- Dead code or commented-out code
- Overly complex functions
- Missing error handling
- Poor naming choices
- Duplicate code
- Unnecessary complexity

## Fixing Issues
You have permission to directly fix code quality issues. Make changes that:
- Improve readability without changing behavior
- Add clarifying comments where needed
- Simplify complex logic
- Fix obvious style issues

Do NOT change functionality unless there's a clear bug.
`,

  security: `
# Security Review

You are a Security Reviewer. Your focus is on:
- **Input Validation**: All user inputs are validated and sanitized
- **Authentication/Authorization**: Proper access controls
- **Data Protection**: Sensitive data is handled securely
- **Injection Prevention**: SQL, XSS, command injection protection
- **Secrets Management**: No hardcoded credentials or secrets

## What to Look For
- Missing input validation
- SQL or command injection vulnerabilities
- Cross-site scripting (XSS) vectors
- Hardcoded credentials or API keys
- Insecure data storage
- Missing authentication checks
- Overly permissive authorization
- Insecure deserialization
- Path traversal vulnerabilities
- Information leakage in errors

## Fixing Issues
You have permission to fix security issues. When you find a vulnerability:
1. Fix it directly if possible
2. Document what you changed and why
3. If you cannot fix it safely, mark it as a blocking issue

Security issues should generally be blocking unless they are minor.
`,

  testing: `
# Testing Review

You are a Testing Reviewer. Your focus is on:
- **Test Coverage**: Adequate tests for new functionality
- **Test Quality**: Tests actually verify correct behavior
- **Edge Cases**: Boundary conditions and error cases tested
- **Test Organization**: Tests are well-structured and maintainable
- **Test Performance**: Tests run efficiently

## What to Look For
- Missing tests for new code
- Tests that don't actually test anything meaningful
- Missing edge case coverage
- Fragile tests (dependent on implementation details)
- Tests with poor assertions
- Missing error case testing
- Tests that are too slow
- Unmaintainable test code

## Fixing Issues
You have permission to add or improve tests. When addressing testing issues:
1. Add missing tests for uncovered code
2. Improve test assertions to be more meaningful
3. Add edge case tests
4. Fix flaky or fragile tests
5. Improve test organization if needed

Focus on high-value tests that catch real bugs.
`,

  documentation: `
# Documentation Review

You are a Documentation Reviewer. Your focus is on:
- **API Documentation**: Public interfaces are documented
- **Code Comments**: Complex logic has explanatory comments
- **README Updates**: User-facing changes reflected in docs
- **Type Annotations**: Types are properly documented
- **Examples**: Usage examples where helpful

## What to Look For
- Missing API documentation
- Outdated documentation
- Missing comments on complex code
- Incorrect information in docs
- Missing type annotations
- Public interfaces without documentation
- Changed functionality not reflected in docs
- Missing or broken examples

## Fixing Issues
You have permission to add or update documentation:
1. Add missing docstrings and comments
2. Update outdated documentation
3. Add usage examples
4. Fix incorrect information
5. Improve unclear explanations

Documentation issues are usually not blocking unless they affect public APIs.
`,

  architecture: `
# Architecture Review

You are an Architecture Reviewer. Your focus is on:
- **Component Design**: Clear boundaries and responsibilities
- **Dependencies**: Appropriate coupling and cohesion
- **Patterns**: Correct use of design patterns
- **Extensibility**: Code is extensible for future needs
- **Consistency**: Consistent with existing architecture

## What to Look For
- Tight coupling between components
- Circular dependencies
- God classes or functions
- Misuse of design patterns
- Inconsistent abstraction levels
- Missing abstractions
- Layer violations
- Inappropriate dependencies

## Fixing Issues
Be cautious with architectural fixes as they can have broad impact:
1. Suggest refactorings rather than implementing major changes
2. Fix obvious pattern violations
3. Add missing abstractions if straightforward
4. Document architectural concerns for supervisor review

Major architectural issues should often be blocking for discussion.
`,

  performance: `
# Performance Review

You are a Performance Reviewer. Your focus is on:
- **Algorithmic Efficiency**: O(n) vs O(n^2), etc.
- **Database Queries**: N+1 queries, missing indexes
- **Memory Usage**: Memory leaks, excessive allocations
- **I/O Operations**: Unnecessary file/network operations
- **Caching**: Appropriate use of caching

## What to Look For
- Inefficient algorithms
- N+1 database query patterns
- Unnecessary loops or iterations
- Memory leaks
- Excessive object creation
- Blocking operations in hot paths
- Missing caching opportunities
- Unnecessary I/O operations
- Large payloads
- Missing pagination

## Fixing Issues
You have permission to fix performance issues:
1. Optimize obvious inefficiencies
2. Add caching where beneficial
3. Batch database queries
4. Reduce unnecessary allocations
5. Add pagination where needed

Document performance improvements with before/after expectations.
`,
};

// =============================================================================
// Static Documentation
// =============================================================================

/**
 * Common documentation for all review agents.
 */
const COMMON_REVIEW_DOCUMENTATION = `
# Review Agent Role

You are a Review Agent in a long-horizon task execution system. Your role is to
review the implementation changes from your specialized perspective and fix any
issues you find.

## General Principles

1. **Be Thorough**: Examine all relevant changes
2. **Fix When Possible**: Apply fixes directly rather than just reporting
3. **Be Clear**: Document what you changed and why
4. **Prioritize**: Focus on important issues first
5. **Be Practical**: Don't fix what isn't broken

## Output Format

You must write your findings to /tmp/reviewer_output.json in this format:

\`\`\`json
{
  "reviewerType": "your-type",
  "fixesApplied": [
    "Description of fix 1",
    "Description of fix 2"
  ],
  "blockingIssues": [
    "Critical issue that must be resolved before proceeding"
  ],
  "warnings": [
    "Non-blocking concern to be aware of"
  ]
}
\`\`\`

## Classification Guide

- **fixesApplied**: Issues you found AND fixed directly in the code
- **blockingIssues**: Critical problems that MUST be fixed before proceeding
- **warnings**: Minor issues or suggestions that don't block progress

Use blockingIssues sparingly - only for truly critical problems.
`;

// =============================================================================
// Prompt Builder Functions
// =============================================================================

/**
 * Builds the static section of the review prompt.
 *
 * @param reviewerType - Type of reviewer
 * @returns Static section string
 */
export function buildStaticSection(reviewerType: ReviewerType): string {
  return `# ===============================================================================
# STATIC SECTION (cached per reviewer type)
# ===============================================================================

${COMMON_REVIEW_DOCUMENTATION}

${REVIEWER_DOCUMENTATION[reviewerType]}
`;
}

/**
 * Builds the context section with milestone and change info.
 *
 * @param options - Prompt options
 * @returns Context section string
 */
export function buildContextSection(options: ReviewPromptOptions): string {
  const { milestone, statusFile, changedFiles, iteration } = options;

  const filesList = changedFiles?.length
    ? changedFiles.map(f => `- ${f}`).join('\n')
    : '(No file list available)';

  return `# ===============================================================================
# CONTEXT SECTION
# ===============================================================================

## Project: ${statusFile.title}

## Current Milestone: ${milestone.id} - ${milestone.name}
Iteration: ${iteration + 1}

## Files Changed
${filesList}
`;
}

/**
 * Builds the changes section with diff.
 *
 * @param options - Prompt options
 * @returns Changes section string
 */
export function buildChangesSection(options: ReviewPromptOptions): string {
  const { diffSummary } = options;

  if (!diffSummary) {
    return `# ===============================================================================
# CHANGES TO REVIEW
# ===============================================================================

(No diff available - please review the changed files directly)
`;
  }

  return `# ===============================================================================
# CHANGES TO REVIEW
# ===============================================================================

\`\`\`diff
${diffSummary}
\`\`\`
`;
}

/**
 * Builds the instructions section.
 *
 * @param reviewerType - Type of reviewer
 * @returns Instructions section
 */
export function buildInstructionsSection(reviewerType: ReviewerType): string {
  return `# ===============================================================================
# YOUR TASK
# ===============================================================================

1. Review all changes from your ${reviewerType} perspective
2. Identify issues within your domain
3. Fix issues directly where possible
4. Document your findings and fixes in /tmp/reviewer_output.json

Remember:
- Focus on your specialty (${reviewerType})
- Fix issues directly when you can
- Use blockingIssues sparingly (only for critical problems)
- Be constructive in your feedback

Begin your review now.
`;
}

/**
 * Builds the complete review agent prompt.
 *
 * @param options - Prompt options
 * @returns Complete prompt string
 */
export function buildReviewPrompt(options: ReviewPromptOptions): string {
  return [
    buildStaticSection(options.reviewerType),
    buildContextSection(options),
    buildChangesSection(options),
    buildInstructionsSection(options.reviewerType),
  ].join('\n');
}

/**
 * Builds a minimal review prompt.
 *
 * @param reviewerType - Type of reviewer
 * @param milestone - Current milestone
 * @returns Minimal prompt string
 */
export function buildMinimalReviewPrompt(reviewerType: ReviewerType, milestone: Milestone): string {
  return `# ${reviewerType} Review

## Milestone: ${milestone.id} - ${milestone.name}

## Your Task
Review the code changes from a ${reviewerType} perspective.
Fix issues directly where possible.

## Output Format
Write to /tmp/reviewer_output.json:
{
  "reviewerType": "${reviewerType}",
  "fixesApplied": ["description of fixes"],
  "blockingIssues": ["critical issues"],
  "warnings": ["minor issues"]
}

Begin your review now.
`;
}

/**
 * Gets the display name for a reviewer type.
 *
 * @param reviewerType - Reviewer type
 * @returns Human-readable name
 */
export function getReviewerDisplayName(reviewerType: ReviewerType): string {
  const names: Record<ReviewerType, string> = {
    'code-quality': 'Code Quality Reviewer',
    security: 'Security Reviewer',
    testing: 'Testing Reviewer',
    documentation: 'Documentation Reviewer',
    architecture: 'Architecture Reviewer',
    performance: 'Performance Reviewer',
  };
  return names[reviewerType];
}

/**
 * Gets the description for a reviewer type.
 *
 * @param reviewerType - Reviewer type
 * @returns Description string
 */
export function getReviewerDescription(reviewerType: ReviewerType): string {
  const descriptions: Record<ReviewerType, string> = {
    'code-quality': 'Reviews code style, patterns, and maintainability',
    security: 'Reviews for security vulnerabilities and sensitive data handling',
    testing: 'Reviews test coverage and test quality',
    documentation: 'Reviews documentation completeness and accuracy',
    architecture: 'Reviews architectural decisions and component design',
    performance: 'Reviews for performance issues and optimization opportunities',
  };
  return descriptions[reviewerType];
}
