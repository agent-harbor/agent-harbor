/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Agent prompt exports.
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M16 milestone
 */

// Startup prompt
export type { StartupPromptOptions, RepositoryContext } from './startup-prompt.js';
export {
  buildStartupPrompt,
  buildStaticSection as buildStartupStaticSection,
  buildRepositorySection,
  buildTaskSection as buildStartupTaskSection,
  buildMinimalRepositoryContext,
  suggestStrategy,
} from './startup-prompt.js';

// Planning prompt
export type { PlanningPromptOptions } from './planning-prompt.js';
export {
  buildPlanningPrompt,
  buildMinimalPlanningPrompt,
  extractMilestoneSuggestions,
  isValidStatusFilePath,
} from './planning-prompt.js';

// Implementation prompt
export type { ImplementationPromptOptions } from './implementation-prompt.js';
export {
  buildImplementationPrompt,
  buildMinimalImplementationPrompt,
  buildStaticSection as buildImplementationStaticSection,
  buildMilestoneSection as buildImplementationMilestoneSection,
  buildTaskSection as buildImplementationTaskSection,
} from './implementation-prompt.js';

// Coordinator prompt
export type { CoordinatorPromptOptions } from './coordinator-prompt.js';
export {
  buildCoordinatorPrompt,
  buildMinimalCoordinatorPrompt,
  buildStaticSection as buildCoordinatorStaticSection,
  buildContextSection as buildCoordinatorContextSection,
  AVAILABLE_REVIEWERS,
} from './coordinator-prompt.js';

// Review prompt
export type { ReviewPromptOptions, ReviewerType } from './review-prompt.js';
export {
  buildReviewPrompt,
  buildMinimalReviewPrompt,
  buildStaticSection as buildReviewStaticSection,
  getReviewerDisplayName,
  getReviewerDescription,
} from './review-prompt.js';

// Supervisor prompt
export type { SupervisorPromptOptions, ReviewerOutput } from './supervisor-prompt.js';
export {
  buildSupervisorPrompt,
  buildMinimalSupervisorPrompt,
  buildStaticSection as buildSupervisorStaticSection,
  getDecisionDescription,
  getNextPhaseForDecision,
} from './supervisor-prompt.js';

// Curated-backlog dispatch prompt (CUSTOM strategy)
export type { CuratedBacklogPromptArgs } from './curated-backlog-prompt.js';
export { renderCuratedBacklogPrompt } from './curated-backlog-prompt.js';
