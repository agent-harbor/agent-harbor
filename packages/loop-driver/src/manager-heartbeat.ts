/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager heartbeat decision runner for the `smart` outer loop (M4 of
 * Adaptive-Execution-Loops.milestones.org).
 *
 * The heartbeat runner:
 *   1. Fetches the active implementer session state from the campaign REST server.
 *   2. Loads the `Heartbeat-Decision.md` / `Answer-Implementer-Question.md`
 *      templates from ah-lib and renders them with the assembled context.
 *   3. Runs a Manager LLM turn.
 *   4. Parses the chosen action.
 *   5. Carries it out via `ah session prompt` / `ah feedback respond`.
 *
 * All dependencies (REST client, CLI executor, LLM client, template loader) are
 * injected so that tests can supply mocks without spawning real agents or servers.
 *
 * @see specs/Manager-Agent-Invocations.md §Heartbeat decision
 * @see ah-lib/agents/manager/Heartbeat-Decision.md
 * @see ah-lib/agents/manager/Answer-Implementer-Question.md
 */

// =============================================================================
// Dependency interfaces (injectable for testing)
// =============================================================================

/** Summary of a session as returned by the campaign REST API. */
export interface SessionSummary {
  id: string;
  /** Coarse state — 'active' (running / ended-turn), 'parked' (awaiting input),
   *  'completed', or 'failed'. */
  state: 'active' | 'parked' | 'completed' | 'failed';
  /** The implementer's recent messages / transcript excerpt (a few hundred words). */
  recentMessages?: string;
}

/** A feedback request (SessionAwaitingInput) parked by an implementer session. */
export interface FeedbackRequest {
  id: string;
  sessionId: string;
  question: string;
  options?: string[];
  createdAt: Date;
}

/** REST API surface consumed by the heartbeat runner. */
export interface HeartbeatRestClient {
  getActiveSessions(remoteServer?: string): Promise<SessionSummary[]>;
  getFeedbackRequests(remoteServer?: string): Promise<FeedbackRequest[]>;
}

/** CLI delivery surface — wraps `ah session prompt` and `ah feedback respond`. */
export interface HeartbeatCliExecutor {
  sessionPrompt(sessionId: string, message: string, remoteServer?: string): Promise<void>;
  feedbackRespond(requestId: string, answer: string, remoteServer?: string): Promise<void>;
}

/** LLM surface — a single-turn completion call. */
export interface HeartbeatLlmClient {
  complete(prompt: string): Promise<string>;
}

/** Template loader — reads the ah-lib Manager prompt templates. */
export interface HeartbeatTemplateLoader {
  loadHeartbeatDecisionTemplate(): Promise<string>;
  loadAnswerQuestionTemplate(): Promise<string>;
}

// =============================================================================
// Options and results
// =============================================================================

export interface HeartbeatOptions {
  /** Effective autonomy bias (0.0–1.0, computed from curve + elapsed time). */
  autonomyBias: number;
  /** Absolute path to the project's spec root (for the Manager to read from). */
  specRoot?: string;
  /** Current plan / milestone description (injected into the prompt). */
  currentPlan?: string;
  /** Remote server URL (passed through to CLI delivery calls). */
  remoteServer?: string;
  /** Workspace path (for context). */
  workspacePath?: string;
  /**
   * Manager consent boundary — the `--auto-answer` categories the Manager may
   * answer automatically instead of escalating to a human. Empty/undefined means
   * "unspecified" (legacy permissive behaviour); a non-empty set (incl.
   * `['none']`) is enforced against the chosen action. See
   * {@link consentBoundaryFromCategories}.
   */
  autoAnswerCategories?: string[];
}

/**
 * The Manager consent boundary derived from the `--auto-answer` categories.
 *
 * Mirrors the canonical Rust logic in
 * `crates/ah-manager-agent/src/decision/boundary.rs`
 * (`consent_boundary_from_categories`): each `false` flag means the Manager must
 * DEFER that kind of action to the human even when it chose it. Keep the two in
 * lock-step — the Rust boundary governs the REST / `ah task` path, this one the
 * loop-driver / `ah implement` path.
 */
export interface ManagerConsentBoundary {
  /** May the Manager tell the implementer to continue / steer it? Always true. */
  allowContinue: boolean;
  /** May the Manager open an async feedback request while steering work? */
  allowAsyncFeedback: boolean;
  /** May the Manager answer a blocking question on the user's behalf? */
  allowAnswerBlocking: boolean;
  /**
   * May the Manager answer a permission gate (approve or deny a gated
   * operation)? Only `permissions` (or `all`) sets it; `questions` alone never
   * does (`specs/Agent-Question-Automation.md` § "Answering a permission
   * gate"). The loop driver answers only feedback requests, which are
   * questions, so it never reads this flag; it is kept for lock-step with
   * the Rust boundary.
   */
  allowAnswerPermission: boolean;
  /** May the Manager make a product decision itself? */
  allowProductDecision: boolean;
}

/**
 * Compute the {@link ManagerConsentBoundary} from the `--auto-answer` category
 * set. An EMPTY set is treated as "unspecified" → fully permissive, preserving
 * the legacy autonomy-bias-only behaviour for loop-driver callers that pass no
 * `--auto-answer`. A non-empty set (including `['none']`) is honoured verbatim:
 * `none` contributes nothing, leaving only `allowContinue`. `safety-prompts` is
 * likewise absent from the boundary: it permits answering a third-party agent's
 * own destructive-command confirmation, which is not one of the Manager's four
 * actions (`specs/Agent-Safety-Prompts.md`), so neither it nor `all` touches a
 * flag here.
 */
export function consentBoundaryFromCategories(
  categories: string[] | undefined,
): ManagerConsentBoundary {
  if (!categories || categories.length === 0) {
    return {
      allowContinue: true,
      allowAsyncFeedback: true,
      allowAnswerBlocking: true,
      allowAnswerPermission: true,
      allowProductDecision: true,
    };
  }
  const boundary: ManagerConsentBoundary = {
    allowContinue: true,
    allowAsyncFeedback: false,
    allowAnswerBlocking: false,
    allowAnswerPermission: false,
    allowProductDecision: false,
  };
  for (const category of categories) {
    switch (category) {
      case 'questions':
        boundary.allowAnswerBlocking = true;
        break;
      case 'permissions':
        boundary.allowAnswerPermission = true;
        break;
      case 'feedback':
        boundary.allowAsyncFeedback = true;
        break;
      case 'product-decisions':
        boundary.allowProductDecision = true;
        break;
      case 'all':
        boundary.allowAsyncFeedback = true;
        boundary.allowAnswerBlocking = true;
        boundary.allowAnswerPermission = true;
        boundary.allowProductDecision = true;
        break;
      // Named rather than left to `default` so the reader sees it was
      // considered; see the boundary note above.
      case 'safety-prompts':
      case 'none':
      default:
        break;
    }
  }
  return boundary;
}

/** The action the Manager chose and how it was delivered. */
export interface HeartbeatDecisionResult {
  sessionId: string;
  action: 'continue' | 'steer' | 'answer' | 'defer' | 'async-feedback';
  message?: string;
  /** How the action was delivered — `session-prompt`, `feedback-respond`, or
   *  `none` (defer / no active sessions). */
  deliveredVia: 'session-prompt' | 'feedback-respond' | 'none';
}

// =============================================================================
// Core runner
// =============================================================================

/**
 * Runs a single Manager heartbeat-decision cycle over a campaign's active
 * sessions and delivers the chosen action.
 *
 * Dependency-injected so tests can supply mocks without real I/O.
 */
export class ManagerHeartbeatRunner {
  constructor(
    private readonly restClient: HeartbeatRestClient,
    private readonly cliExecutor: HeartbeatCliExecutor,
    private readonly llmClient: HeartbeatLlmClient,
    private readonly templateLoader: HeartbeatTemplateLoader,
  ) {}

  /** Run the heartbeat over all active sessions. */
  async run(options: HeartbeatOptions): Promise<HeartbeatDecisionResult[]> {
    const sessions = await this.restClient.getActiveSessions(options.remoteServer);
    const feedbackRequests = await this.restClient.getFeedbackRequests(options.remoteServer);

    const results: HeartbeatDecisionResult[] = [];

    for (const session of sessions) {
      if (session.state === 'completed' || session.state === 'failed') continue;

      const sessionFeedback = feedbackRequests.filter(r => r.sessionId === session.id);

      let result: HeartbeatDecisionResult;
      if (session.state === 'parked' && sessionFeedback.length > 0) {
        // Answer-Implementer-Question path
        result = await this.handleParkedSession(session, sessionFeedback[0]!, options);
      } else {
        // Heartbeat-decision path for active / ended-turn sessions
        result = await this.handleActiveSession(session, feedbackRequests, options);
      }
      results.push(result);
    }

    return results;
  }

  // ---------------------------------------------------------------------------
  // Heartbeat-decision path (active / ended-turn sessions)
  // ---------------------------------------------------------------------------

  private async handleActiveSession(
    session: SessionSummary,
    outstandingRequests: FeedbackRequest[],
    options: HeartbeatOptions,
  ): Promise<HeartbeatDecisionResult> {
    const template = await this.templateLoader.loadHeartbeatDecisionTemplate();
    const prompt = renderHeartbeatDecisionPrompt(template, {
      implementerRecentMessages: session.recentMessages ?? '(no recent messages)',
      implementerState: 'ended-turn',
      currentPlan: options.currentPlan ?? '(no plan loaded)',
      outstandingRequests: formatFeedbackRequests(outstandingRequests, options.autonomyBias),
      autonomyBias: String(options.autonomyBias),
      specRoot: options.specRoot ?? '.',
      userPreferences: '',
      instructionsInbox: '',
      availableCliTools: 'ah session prompt <id> "<message>"\nah feedback respond <id> "<answer>"',
    });

    const response = await this.llmClient.complete(prompt);
    const decision = parseManagerDecision(response);

    // Consent boundary: `async-feedback` opens an out-of-band request to the
    // user. If `--auto-answer` excludes feedback, downgrade it to a plain
    // `continue` — the Manager keeps the implementer moving without escalating.
    const boundary = consentBoundaryFromCategories(options.autoAnswerCategories);
    if (decision.action === 'async-feedback' && !boundary.allowAsyncFeedback) {
      const message = decision.message ?? 'Please continue with the current task.';
      await this.cliExecutor.sessionPrompt(session.id, message, options.remoteServer);
      return {
        sessionId: session.id,
        action: 'continue',
        message,
        deliveredVia: 'session-prompt',
      };
    }

    if (decision.action === 'continue' || decision.action === 'steer') {
      const message = decision.message ?? 'Please continue with the current task.';
      await this.cliExecutor.sessionPrompt(session.id, message, options.remoteServer);
      return {
        sessionId: session.id,
        action: decision.action,
        message,
        deliveredVia: 'session-prompt',
      };
    }

    if (decision.action === 'async-feedback') {
      const message =
        decision.message ?? 'Please continue independently while I gather feedback from the user.';
      await this.cliExecutor.sessionPrompt(session.id, message, options.remoteServer);
      return {
        sessionId: session.id,
        action: 'async-feedback',
        message,
        deliveredVia: 'session-prompt',
      };
    }

    const result: HeartbeatDecisionResult = {
      sessionId: session.id,
      action: decision.action ?? 'continue',
      deliveredVia: 'none',
    };
    // `message` is optional; under `exactOptionalPropertyTypes` omit it rather
    // than assign `undefined`.
    if (typeof decision.message === 'string') {
      result.message = decision.message;
    }
    return result;
  }

  // ---------------------------------------------------------------------------
  // Answer-Implementer-Question path (parked sessions)
  // ---------------------------------------------------------------------------

  private async handleParkedSession(
    session: SessionSummary,
    request: FeedbackRequest,
    options: HeartbeatOptions,
  ): Promise<HeartbeatDecisionResult> {
    // Consent boundary: if `--auto-answer` excludes questions/permissions, the
    // Manager may not answer a blocking question on the user's behalf at all —
    // defer straight to the human without spending an LLM turn.
    const boundary = consentBoundaryFromCategories(options.autoAnswerCategories);
    if (!boundary.allowAnswerBlocking) {
      return { sessionId: session.id, action: 'defer', deliveredVia: 'none' };
    }

    const template = await this.templateLoader.loadAnswerQuestionTemplate();
    const elapsedMs = Date.now() - request.createdAt.getTime();
    const perRequestBias = computePerRequestBias(request.createdAt, options.autonomyBias);

    const prompt = renderAnswerQuestionPrompt(template, {
      question: request.question,
      // `options` is optional; under `exactOptionalPropertyTypes` include the
      // key only when the request actually carries structured options.
      ...(request.options ? { options: request.options } : {}),
      askingAgentMessages: session.recentMessages ?? '',
      currentPlan: options.currentPlan ?? '',
      autonomyBias: perRequestBias,
      elapsedSinceRequest: formatElapsed(elapsedMs),
      recommendation: '',
      specRoot: options.specRoot ?? '.',
      consentBoundary: autonomyBiasToConsentBoundary(perRequestBias),
      userPreferences: '',
      instructionsInbox: '',
    });

    const response = await this.llmClient.complete(prompt);
    const decision = parseManagerDecision(response);

    if (decision.action === 'answer' && perRequestBias >= 0.5) {
      const answer = decision.message ?? '';
      await this.cliExecutor.feedbackRespond(request.id, answer, options.remoteServer);
      return {
        sessionId: session.id,
        action: 'answer',
        message: answer,
        deliveredVia: 'feedback-respond',
      };
    }

    return { sessionId: session.id, action: 'defer', deliveredVia: 'none' };
  }
}

// =============================================================================
// Prompt rendering
// =============================================================================

interface HeartbeatPromptVars {
  implementerRecentMessages: string;
  implementerState: string;
  currentPlan: string;
  outstandingRequests: string;
  autonomyBias: string;
  specRoot: string;
  managerJournalDir?: string;
  userPreferences: string;
  instructionsInbox: string;
  availableCliTools: string;
}

/** Substitute the template variables declared in `Heartbeat-Decision.md`. */
export function renderHeartbeatDecisionPrompt(template: string, vars: HeartbeatPromptVars): string {
  return template
    .replace('{{IMPLEMENTER_RECENT_MESSAGES}}', vars.implementerRecentMessages)
    .replace('{{IMPLEMENTER_STATE}}', vars.implementerState)
    .replace('{{CURRENT_PLAN}}', vars.currentPlan)
    .replace('{{OUTSTANDING_REQUESTS}}', vars.outstandingRequests)
    .replace('{{AUTONOMY_BIAS}}', vars.autonomyBias)
    .replace('{{SPEC_ROOT}}', vars.specRoot)
    .replace('{{MANAGER_JOURNAL_DIR}}', vars.managerJournalDir ?? '.ah/manager-journal')
    .replace('{{USER_PREFERENCES}}', vars.userPreferences)
    .replace('{{INSTRUCTIONS_INBOX}}', vars.instructionsInbox)
    .replace('{{AVAILABLE_CLI_TOOLS}}', vars.availableCliTools);
}

interface AnswerPromptVars {
  question: string;
  options?: string[];
  askingAgentMessages: string;
  currentPlan: string;
  autonomyBias: number;
  operatorResponseLatency?: string;
  concurrentUserSessions?: number;
  elapsedSinceRequest: string;
  /**
   * The prompt-cache deadline that scheduled this evaluation
   * (`--auto-answer-timing`), rendered as the Rust Manager renders it
   * (`DeadlineEvaluation::render`). Omitted on the elapsed-time schedule, which
   * is the only one this loop runs today.
   */
  cacheDeadline?: string;
  recommendation: string;
  specRoot: string;
  managerJournalDir?: string;
  consentBoundary: string;
  userPreferences: string;
  instructionsInbox: string;
}

/** Substitute the template variables declared in `Answer-Implementer-Question.md`. */
export function renderAnswerQuestionPrompt(template: string, vars: AnswerPromptVars): string {
  const optionsList = vars.options?.join(', ') ?? '(open ended)';
  return template
    .replace('{{QUESTION}}', `${vars.question}\nOptions: ${optionsList}`)
    .replace('{{ASKING_AGENT_MESSAGES}}', vars.askingAgentMessages)
    .replace('{{CURRENT_PLAN}}', vars.currentPlan)
    .replace('{{AUTONOMY_BIAS}}', String(vars.autonomyBias))
    .replace('{{OPERATOR_RESPONSE_LATENCY}}', vars.operatorResponseLatency ?? '(not measured)')
    .replace('{{CONCURRENT_USER_SESSIONS}}', String(vars.concurrentUserSessions ?? 1))
    .replace('{{ELAPSED_SINCE_REQUEST}}', vars.elapsedSinceRequest)
    .replace(
      '{{CACHE_DEADLINE}}',
      vars.cacheDeadline ?? '(none: this evaluation is on the elapsed-time schedule)',
    )
    .replace('{{RECOMMENDATION}}', vars.recommendation || '(none)')
    .replace('{{SPEC_ROOT}}', vars.specRoot)
    .replace('{{MANAGER_JOURNAL_DIR}}', vars.managerJournalDir ?? '.ah/manager-journal')
    .replace('{{CONSENT_BOUNDARY}}', vars.consentBoundary)
    .replace('{{USER_PREFERENCES}}', vars.userPreferences)
    .replace('{{INSTRUCTIONS_INBOX}}', vars.instructionsInbox);
}

// =============================================================================
// Decision parsing
// =============================================================================

interface ManagerDecision {
  action: 'continue' | 'steer' | 'answer' | 'defer' | 'async-feedback';
  message?: string;
}

/**
 * Parse the Manager LLM response into a typed action.
 *
 * The Manager's response is free-form text. We look for explicit action
 * keywords to classify the decision; when none match we default to `continue`
 * (always safe — if everything is on track, the implementer should keep going).
 */
export function parseManagerDecision(response: string): ManagerDecision {
  const lower = response.toLowerCase();

  // "Defer" / "leave for the human" signals
  if (
    lower.includes('defer') ||
    lower.includes('leave it for the human') ||
    lower.includes('leave for the user') ||
    lower.includes('leave this for the user') ||
    lower.includes('not answer')
  ) {
    return { action: 'defer' };
  }

  // "Answer" signal (must come before generic 'continue' check)
  if (
    (lower.includes('answer') || lower.includes('responding') || lower.includes('i will tell')) &&
    !lower.includes('defer')
  ) {
    // Extract the answer body if the response contains an explicit "answer:" line
    const answerMatch = response.match(/(?:answer|response)[:\s]+(.+)/is);
    const message = answerMatch?.[1]?.trim() ?? response.trim();
    return { action: 'answer', message };
  }

  // "Async feedback" / "open a feedback request" signals
  if (
    lower.includes('async') ||
    lower.includes('feedback request') ||
    lower.includes('open a request')
  ) {
    return {
      action: 'async-feedback',
      message:
        'Please continue with work that does not depend on the awaited answer while I get feedback from the user.',
    };
  }

  // "Steer" signals — something needs to change direction
  if (
    lower.includes('steer') ||
    lower.includes('redirect') ||
    lower.includes('adjust the plan') ||
    lower.includes('change direction')
  ) {
    const steerMatch = response.match(/(?:steer|tell|message)[:\s]+(.+)/is);
    const message = steerMatch?.[1]?.trim() ?? response.trim();
    return { action: 'steer', message };
  }

  // Default: continue (implementation is on track)
  return {
    action: 'continue',
    message: response.trim() || 'Please continue with the current task.',
  };
}

// =============================================================================
// Helpers
// =============================================================================

/** Compute the per-request autonomy bias (grows with elapsed time up to base).
 *
 * Uses a half-life of ~20 minutes so that requests older than 1 hour have
 * ramped to roughly 86% of the base bias — sufficient for autonomous answering
 * when the base bias is ≥ 0.6. Very recent requests (< 5 min) stay near 0.
 */
function computePerRequestBias(createdAt: Date, baseBias: number): number {
  const elapsedHours = (Date.now() - createdAt.getTime()) / (1000 * 3600);
  return Math.min(baseBias, baseBias * (1 - Math.exp(-elapsedHours * 2)));
}

/** Format a duration in ms as a human-readable string. */
function formatElapsed(ms: number): string {
  const minutes = Math.floor(ms / 60_000);
  const hours = Math.floor(minutes / 60);
  if (hours > 0) return `${hours}h ${minutes % 60}m`;
  return `${minutes}m`;
}

/** Convert a numeric autonomy bias to a prose consent-boundary description. */
function autonomyBiasToConsentBoundary(bias: number): string {
  if (bias >= 0.8)
    return 'high autonomy: may make product decisions aligned with authoritative requirements';
  if (bias >= 0.5)
    return 'medium autonomy: may answer with research backing; avoid novel product decisions';
  return 'low autonomy: prefer deferring to human; steer toward independent work';
}

/** Render outstanding feedback requests for injection into the heartbeat prompt. */
function formatFeedbackRequests(requests: FeedbackRequest[], autonomyBias: number): string {
  if (requests.length === 0) return '(none)';
  return requests
    .map(r => {
      const elapsed = formatElapsed(Date.now() - r.createdAt.getTime());
      const bias = computePerRequestBias(r.createdAt, autonomyBias);
      return `- Request ${r.id}: "${r.question}" (elapsed: ${elapsed}, bias: ${bias.toFixed(2)}, recommendation: none)`;
    })
    .join('\n');
}
