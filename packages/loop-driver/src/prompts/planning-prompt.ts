/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Planning Agent prompt template for status file generation.
 *
 * The Planning Agent is responsible for creating a status.org file when none
 * exists. It analyzes the task prompt and any planning hints from the Start-Up
 * Agent to generate a well-structured status file with milestones.
 *
 * The generated status file follows the specification in specs/Public/Status-Files.md.
 *
 * @see specs/Public/Status-Files.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M15 milestone
 */

import type { PlanningHints } from '../types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Options for building the planning prompt.
 */
export interface PlanningPromptOptions {
  /** User's task prompt */
  taskPrompt: string;

  /** Planning hints from Start-Up Agent (if available) */
  planningHints?: PlanningHints | undefined;

  /** Optional external research brief gathered before planning */
  researchBrief?: string | undefined;

  /** Optional external planning brief focused on milestone design */
  planningBrief?: string | undefined;

  /** Workspace path */
  workspace: string;

  /** Path where the status file should be created */
  statusFilePath: string;
}

// =============================================================================
// Status File Template Documentation
// =============================================================================

/**
 * Documentation about the status file format for the Planning Agent.
 */
const STATUS_FILE_DOCUMENTATION = `
# Status File Format Specification

You must create a status file in org-mode format (.status.org).
The file follows this structure:

## Required Sections

### 1. Title
The file must start with a title:
\`\`\`org
#+TITLE: Project Name
\`\`\`

### 2. Document Section
Contains metadata about the document:
\`\`\`org
* Document
  :PROPERTIES:
  :next_steps: Brief description of immediate next actions
  :last_updated: YYYY-MM-DD
  :current_milestone: M1
  :END:
\`\`\`

### 3. Introduction Section
Contains goals and related specifications:
\`\`\`org
* Introduction
  :PROPERTIES:
  :initiative_goals: High-level goals for this initiative
  :related_specs: [[file:path/to/spec.md][Spec Name]]
  :END:

  Brief description of the project and its purpose.
\`\`\`

### 4. Milestones Section
Contains all milestones with their deliverables and verification:
\`\`\`org
* Milestones

** M1: Milestone Name
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] First deliverable description
    - [ ] Second deliverable description

*** Verification
    - test_name: test_example_function
      description: Tests that example function works correctly
      status: pending

*** Implementation Details
    (To be filled during implementation)

*** Key Source Files
    - path/to/file.ts - Description of what this file does

*** Outstanding Tasks
    - [ ] Task that needs to be done
\`\`\`

## Milestone Status Values
- planned: Not yet started
- in_progress: Currently being worked on
- completed: Finished and verified
- blocked: Cannot proceed without external input

## Verification Entry Format
Each verification entry must have:
- test_name: A unique, greppable test name (snake_case)
- description: Human-readable description of what the test verifies
- status: pending | passing | failing
- file: (optional) Path to the test file

## Best Practices

1. **Milestone Granularity**: Each milestone should be completable in 1-4 hours
2. **Deliverable Specificity**: Deliverables should be concrete and verifiable
3. **Test Coverage**: Every deliverable should have at least one verification test
4. **Clear Dependencies**: Milestones should be ordered by dependency
5. **Reasonable Scope**: 3-7 milestones for most projects
`;

/**
 * Example status file for reference.
 */
const STATUS_FILE_EXAMPLE = `
# Example Status File

Here is a complete example of a well-structured status file:

\`\`\`org
#+TITLE: Task Tracker CLI

* Document
  :PROPERTIES:
  :next_steps: Implement core data model and storage
  :last_updated: 2026-01-22
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build a command-line task tracking application
  :related_specs: [[file:README.md][README]]
  :END:

  This project implements a simple but functional command-line task
  tracker with persistent storage, supporting basic CRUD operations
  on tasks.

* Milestones

** M1: Core Data Model
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Task class with id, title, status, created_at fields
    - [ ] TaskStore class for in-memory task management
    - [ ] JSON file persistence (save/load)

*** Verification
    - test_name: test_task_creation
      description: Verify Task can be created with required fields
      status: pending

    - test_name: test_task_store_add
      description: Verify TaskStore.add() creates and returns task
      status: pending

    - test_name: test_persistence_roundtrip
      description: Verify tasks survive save/load cycle
      status: pending

*** Implementation Details
    (To be filled during implementation)

*** Outstanding Tasks
    - [ ] Design Task class interface
    - [ ] Choose JSON storage format

** M2: CLI Interface
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] \`task add "title"\` command
    - [ ] \`task list\` command with status filters
    - [ ] \`task complete <id>\` command
    - [ ] \`task delete <id>\` command

*** Verification
    - test_name: test_cli_add_task
      description: Verify 'task add' creates a new task
      status: pending

    - test_name: test_cli_list_tasks
      description: Verify 'task list' shows all tasks
      status: pending

    - test_name: test_cli_complete_task
      description: Verify 'task complete' marks task as done
      status: pending

*** Implementation Details
    (To be filled during implementation)

** M3: Polish and Edge Cases
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Graceful handling of empty task list
    - [ ] Informative error messages for invalid IDs
    - [ ] --help documentation for all commands
    - [ ] README with usage examples

*** Verification
    - test_name: test_empty_list_message
      description: Verify empty list shows helpful message
      status: pending

    - test_name: test_invalid_id_error
      description: Verify invalid ID gives clear error
      status: pending

*** Implementation Details
    (To be filled during implementation)

* References
  - [[file:README.md][README.md]]
\`\`\`
`;

// =============================================================================
// Prompt Builder Functions
// =============================================================================

/**
 * Builds the planning agent prompt.
 *
 * The prompt instructs the agent to:
 * 1. Analyze the task
 * 2. Break it into milestones
 * 3. Create a valid status.org file
 *
 * @param options - Planning prompt options
 * @returns Complete prompt string
 */
export function buildPlanningPrompt(options: PlanningPromptOptions): string {
  const { taskPrompt, planningHints, researchBrief, planningBrief, workspace, statusFilePath } =
    options;

  const sections: string[] = [];

  // Header
  sections.push(`# Planning Agent Task

Your task is to create a status.org file that breaks down the user's request
into manageable milestones with clear deliverables and verification criteria.
`);

  // Status file documentation
  sections.push(STATUS_FILE_DOCUMENTATION);
  sections.push(STATUS_FILE_EXAMPLE);

  // Planning hints if available
  if (planningHints) {
    sections.push(buildPlanningHintsSection(planningHints));
  }

  if (researchBrief) {
    sections.push(buildExternalBriefSection('External Research Brief', researchBrief));
  }

  if (planningBrief) {
    sections.push(buildExternalBriefSection('External Planning Brief', planningBrief));
  }

  // Task-specific section
  sections.push(buildTaskSection(taskPrompt, workspace, statusFilePath));

  return sections.join('\n');
}

/**
 * Builds the planning hints section.
 *
 * @param hints - Planning hints from Start-Up Agent
 * @returns Planning hints section string
 */
function buildPlanningHintsSection(hints: PlanningHints): string {
  const lines: string[] = [];

  lines.push(`# Planning Hints from Start-Up Agent

The Start-Up Agent has analyzed the task and provided these hints:

## Estimated Complexity: ${hints.estimatedComplexity}
`);

  if (hints.suggestedMilestones.length > 0) {
    lines.push('## Suggested Milestones');
    lines.push('The Start-Up Agent suggests these milestones:');
    for (const milestone of hints.suggestedMilestones) {
      lines.push(`- ${milestone}`);
    }
    lines.push('');
    lines.push('You may use these as-is, refine them, or create different milestones if you');
    lines.push('determine a better structure based on your analysis.');
    lines.push('');
  }

  if (hints.keyTechnicalChallenges && hints.keyTechnicalChallenges.length > 0) {
    lines.push('## Key Technical Challenges');
    lines.push('Be aware of these potential challenges:');
    for (const challenge of hints.keyTechnicalChallenges) {
      lines.push(`- ${challenge}`);
    }
    lines.push('');
  }

  return lines.join('\n');
}

/**
 * Builds the task-specific section.
 *
 * @param taskPrompt - User's task prompt
 * @param workspace - Workspace path
 * @param statusFilePath - Path for the status file
 * @returns Task section string
 */
function buildTaskSection(taskPrompt: string, workspace: string, statusFilePath: string): string {
  return `
# Your Task

## User's Request
${taskPrompt}

## Workspace
${workspace}

## Status File Path
Create the status file at: ${statusFilePath}

## Instructions

1. **Analyze the Task**
   - Understand what the user wants to accomplish
   - Identify the major components or phases of work
   - Consider dependencies between components

2. **Design Milestones**
   - Break the task into 3-7 milestones
   - Each milestone should be completable in 1-4 hours
   - Order milestones by dependencies (foundational work first)
   - Make deliverables specific and verifiable

3. **Define Verification**
   - Create test names that are unique and greppable
   - Write clear descriptions of what each test verifies
   - Every major deliverable should have at least one test

4. **Create the Status File**
   - Write a valid org-mode status file to ${statusFilePath}
   - Follow the format specification exactly
   - Set current_milestone to M1
   - Set all milestone statuses to "planned"

5. **Quality Checklist**
   Before finishing, verify:
   - [ ] Title is descriptive and matches the project
   - [ ] Document section has all required properties
   - [ ] Introduction clearly explains the project
   - [ ] All milestones have deliverables and verification
   - [ ] Test names are unique and greppable
   - [ ] Milestones are ordered by dependency
   - [ ] Total scope is reasonable (not too ambitious)

Begin your analysis and create the status file now.
`;
}

/**
 * Builds an external-brief section for the planning prompt.
 *
 * This lets the planning agent benefit from browser-backed context without
 * requiring web access in the planning session itself.
 *
 * @param title - Section title
 * @param content - External brief content
 * @returns External brief section string
 */
function buildExternalBriefSection(title: string, content: string): string {
  return `# ${title}

Use this as additional context. Verify and refine it while producing the status
file instead of copying it mechanically.

\`\`\`
${content}
\`\`\`
`;
}

/**
 * Builds a minimal planning prompt without hints.
 *
 * Useful for testing or when no planning hints are available.
 *
 * @param taskPrompt - User's task prompt
 * @param statusFilePath - Path for the status file
 * @returns Minimal prompt string
 */
export function buildMinimalPlanningPrompt(taskPrompt: string, statusFilePath: string): string {
  return buildPlanningPrompt({
    taskPrompt,
    workspace: '.',
    statusFilePath,
  });
}

/**
 * Extracts milestone suggestions from a planning hints object.
 *
 * @param hints - Planning hints
 * @returns Array of milestone descriptions
 */
export function extractMilestoneSuggestions(hints: PlanningHints | undefined): string[] {
  if (!hints) {
    return [];
  }
  return hints.suggestedMilestones;
}

/**
 * Validates that a status file path ends with .status.org.
 *
 * @param path - Status file path to validate
 * @returns true if valid, false otherwise
 */
export function isValidStatusFilePath(path: string): boolean {
  return path.endsWith('.status.org');
}
