/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Iterative-planning execution-mode module. Public surface for the new
 * `taskExecutor.mode = "iterative-planning"` handler the Loop Driver adds
 * in IP-M6.
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M6
 */

export {
  CRITICAL_PHASES,
  CRITICAL_PHASE_FAILURE_EXIT_CODE,
  IterationModeSchema,
  IterativePlanningBundleSchema,
  IterativePlanningPhase,
  IterativePlanningSubAgentPromptsSchema,
  IterativePlanningSubAgentRoleSchema,
  SUB_AGENT_ROLE_TO_BUNDLE_KEY,
  type IterationMode,
  type IterativePlanningBundle,
  type IterativePlanningEvent,
  type IterativePlanningPhaseEvent,
  type IterativePlanningResult,
  type IterativePlanningSubAgentPrompts,
  type IterativePlanningSubAgentRole,
  type IterativePlanningSubSessionFailureEvent,
  type IterativePlanningTaskStatus,
} from './types.js';

export {
  hasPlaceholders,
  loadAllSubAgentPrompts,
  loadOuterAgentPrompt,
  loadSubAgentPrompt,
  looksLikePromptBody,
  placeholdersFromBundle,
  resolveTemplatePath,
  substitutePlaceholders,
  type LoadTemplateOptions,
  type PlaceholderValues,
} from './templates.js';

export {
  IterativePlanningDispatcher,
  createIterativePlanningDispatcher,
  type IterativePlanningDispatcherOptions,
  type IterativePlanningEventSink,
  type IterativePlanningSubSessionSpawner,
  type IterativePlanningTaskSpawner,
  type RouteSubSessionRequest,
  type SpawnOrchestratorRequest,
  type SpawnOrchestratorResult,
  type SpawnSubSessionRequest,
  type SpawnSubSessionResult,
} from './dispatcher.js';

export {
  awaitIterationFindings,
  deriveVerdict,
  type AwaitIterationFindingsArgs,
  type Finding,
  type FindingKind,
  type IterationFindings,
  type IterationVerdict,
  type IterativePlanningReviewIterationEvent,
  type ReviewFindingsReceivedEvent,
  type ReviewIterationCompletedEvent,
  type ReviewIterationStartedEvent,
  type ReviewerReport,
  type ReviewerStatus,
} from './findings.js';

export {
  EXIT_CLEAN,
  EXIT_CRITICAL_FAILURE,
  EXIT_UNRESOLVED,
  IterationMode as OrchestratorIterationMode,
  findingIdentity,
  runOrchestratorLoop,
  type IterationMode as OrchestratorIterationModeValue,
  type OrchestratorResult,
  type RepeatedFinding,
  type RunIterationFn,
  type RunOrchestratorLoopOptions,
  type StopReason,
} from './orchestrator.js';

export {
  EditConflictError,
  applyEdit,
  createClaimVerifier,
  createEditApplier,
  verifyClaim,
  type ClaimVerification,
  type EditResult,
  type FileAccessOptions,
  type FileCitation,
  type RejectedFinding,
  type UnifiedDiff,
} from './verify.js';

export {
  appendIterationLogEntry,
  buildKnownIssueEntries,
  detectExistingIterationLog,
  iterationLogPathFor,
  renderIterationLogEntry,
  writeKnownIssues,
  type IterationLogEntry,
  type IterationLogPhase,
  type KnownIssueEntry,
  type ResumeDetection,
} from './iteration-log.js';
