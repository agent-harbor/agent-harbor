/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the `smart` outer loop — Manager heartbeat-decision cycle (M4).
 *
 * Verification: smart_loop_manager_decisions
 *   - Against a running campaign, a heartbeat reviews the implementer and
 *     issues a continue/steer; a parked feedback request is
 *     answered-or-deferred within the autonomy bias and the session resumes;
 *     all delivery goes through ah session prompt / ah feedback respond.
 *
 * @see milestones/Adaptive-Execution-Loops.milestones.org M4
 * @see packages/loop-driver/src/manager-heartbeat.ts
 * @see packages/loop-driver/src/strategies/smart-loop.ts
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, it, expect } from 'vitest';

import {
  ManagerHeartbeatRunner,
  consentBoundaryFromCategories,
  parseManagerDecision,
  renderHeartbeatDecisionPrompt,
  renderAnswerQuestionPrompt,
  type SessionSummary,
  type FeedbackRequest,
  type HeartbeatRestClient,
  type HeartbeatCliExecutor,
  type HeartbeatLlmClient,
  type HeartbeatTemplateLoader,
} from '../src/manager-heartbeat.js';
import { SmartLoopStrategy } from '../src/strategies/smart-loop.js';

// =============================================================================
// Minimal template mocks (same structure as the real ah-lib templates)
// =============================================================================

const HEARTBEAT_TEMPLATE = `
You are the Manager Agent. Review the implementer and decide the next action.

## Injected Context
- Implementer recent activity: {{IMPLEMENTER_RECENT_MESSAGES}}
- Implementer state: {{IMPLEMENTER_STATE}}
- Current plan: {{CURRENT_PLAN}}
- Outstanding requests: {{OUTSTANDING_REQUESTS}}
- Autonomy bias: {{AUTONOMY_BIAS}}
- Spec root: {{SPEC_ROOT}}
- User preferences: {{USER_PREFERENCES}}
- Instructions inbox: {{INSTRUCTIONS_INBOX}}
- Available CLI tools: {{AVAILABLE_CLI_TOOLS}}
`.trim();

const ANSWER_TEMPLATE = `
You are the Manager Agent. Decide whether to answer the parked question.

## Injected Context
- Question: {{QUESTION}}
- Asking agent messages: {{ASKING_AGENT_MESSAGES}}
- Current plan: {{CURRENT_PLAN}}
- Autonomy bias: {{AUTONOMY_BIAS}}
- Elapsed since request: {{ELAPSED_SINCE_REQUEST}}
- Recommendation: {{RECOMMENDATION}}
- Spec root: {{SPEC_ROOT}}
- Consent boundary: {{CONSENT_BOUNDARY}}
- User preferences: {{USER_PREFERENCES}}
- Instructions inbox: {{INSTRUCTIONS_INBOX}}
`.trim();

// =============================================================================
// Test helpers
// =============================================================================

function makeMockTemplateLoader(): HeartbeatTemplateLoader {
  return {
    loadHeartbeatDecisionTemplate: async () => HEARTBEAT_TEMPLATE,
    loadAnswerQuestionTemplate: async () => ANSWER_TEMPLATE,
  };
}

function makeRunner(opts: {
  sessions?: SessionSummary[];
  feedbackRequests?: FeedbackRequest[];
  llmResponse: string;
  capturedPrompts?: Array<{ sessionId: string; message: string }>;
  capturedResponds?: Array<{ requestId: string; answer: string }>;
}): ManagerHeartbeatRunner {
  const capturedPrompts = opts.capturedPrompts ?? [];
  const capturedResponds = opts.capturedResponds ?? [];

  const restClient: HeartbeatRestClient = {
    getActiveSessions: async () => opts.sessions ?? [],
    getFeedbackRequests: async () => opts.feedbackRequests ?? [],
  };

  const cliExecutor: HeartbeatCliExecutor = {
    sessionPrompt: async (sessionId: string, message: string) => {
      capturedPrompts.push({ sessionId, message });
    },
    feedbackRespond: async (requestId: string, answer: string) => {
      capturedResponds.push({ requestId, answer });
    },
  };

  const llmClient: HeartbeatLlmClient = {
    complete: async () => opts.llmResponse,
  };

  return new ManagerHeartbeatRunner(restClient, cliExecutor, llmClient, makeMockTemplateLoader());
}

// =============================================================================
// ManagerHeartbeatRunner — heartbeat-decision path (active / ended-turn sessions)
// =============================================================================

describe('ManagerHeartbeatRunner — heartbeat-decision (active sessions)', () => {
  it('issues a continue message via ah session prompt', async () => {
    const sessions: SessionSummary[] = [
      { id: 'sess-001', state: 'active', recentMessages: 'Implementing feature X…' },
    ];

    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];

    const runner = makeRunner({
      sessions,
      llmResponse:
        'Continue. The implementation looks good. Please continue with the current task.',
      capturedPrompts,
    });

    const results = await runner.run({ autonomyBias: 0.5 });

    // Exactly one result for the one active session
    expect(results).toHaveLength(1);
    expect(results[0]!.sessionId).toBe('sess-001');
    expect(results[0]!.action).toBe('continue');
    expect(results[0]!.deliveredVia).toBe('session-prompt');

    // Delivery went through ah session prompt
    expect(capturedPrompts).toHaveLength(1);
    expect(capturedPrompts[0]!.sessionId).toBe('sess-001');
    expect(typeof capturedPrompts[0]!.message).toBe('string');
    expect(capturedPrompts[0]!.message.length).toBeGreaterThan(0);
  });

  it('issues a steer via ah session prompt when Manager decides to redirect', async () => {
    const sessions: SessionSummary[] = [
      {
        id: 'sess-002',
        state: 'active',
        recentMessages: 'I am rewriting the whole module from scratch.',
      },
    ];

    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];

    const runner = makeRunner({
      sessions,
      llmResponse:
        'Steer: Please do not rewrite the whole module. Focus on the specific failing test instead.',
      capturedPrompts,
    });

    const results = await runner.run({ autonomyBias: 0.5 });

    expect(results[0]!.action).toBe('steer');
    expect(results[0]!.deliveredVia).toBe('session-prompt');

    // Delivery went through ah session prompt
    expect(capturedPrompts).toHaveLength(1);
    expect(capturedPrompts[0]!.sessionId).toBe('sess-002');
  });

  it('skips completed and failed sessions', async () => {
    const sessions: SessionSummary[] = [
      { id: 'sess-done', state: 'completed' },
      { id: 'sess-fail', state: 'failed' },
    ];

    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];

    const runner = makeRunner({
      sessions,
      llmResponse: 'Continue.',
      capturedPrompts,
    });

    const results = await runner.run({ autonomyBias: 0.5 });

    expect(results).toHaveLength(0);
    expect(capturedPrompts).toHaveLength(0);
  });

  it('returns empty results when there are no active sessions', async () => {
    const runner = makeRunner({ sessions: [], llmResponse: 'Continue.' });
    const results = await runner.run({ autonomyBias: 0.5 });
    expect(results).toHaveLength(0);
  });

  it('opens async-feedback via ah session prompt (continue-while-asking path)', async () => {
    const sessions: SessionSummary[] = [
      { id: 'sess-003', state: 'active', recentMessages: 'Should I use Postgres or MySQL?' },
    ];

    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];

    const runner = makeRunner({
      sessions,
      llmResponse:
        'I will open a feedback request to ask the user, and steer the implementer to work on the independent parts in the meantime.',
      capturedPrompts,
    });

    const results = await runner.run({ autonomyBias: 0.5 });

    // The async-feedback path also delivers via session-prompt (continue steering)
    expect(results[0]!.action).toBe('async-feedback');
    expect(results[0]!.deliveredVia).toBe('session-prompt');
    expect(capturedPrompts).toHaveLength(1);
  });
});

// =============================================================================
// ManagerHeartbeatRunner — Answer-Implementer-Question path (parked sessions)
// =============================================================================

describe('ManagerHeartbeatRunner — Answer-Implementer-Question (parked sessions)', () => {
  it('delivers answer via ah feedback respond when autonomy bias is sufficient', async () => {
    const sessions: SessionSummary[] = [
      {
        id: 'sess-101',
        state: 'parked',
        recentMessages: 'Which database should I use?',
      },
    ];

    const feedbackRequests: FeedbackRequest[] = [
      {
        id: 'req-001',
        sessionId: 'sess-101',
        question: 'Which database should I use?',
        options: ['Postgres', 'MySQL', 'SQLite'],
        createdAt: new Date(Date.now() - 3_600_000), // 1 hour ago → bias has ramped
      },
    ];

    const capturedResponds: Array<{ requestId: string; answer: string }> = [];

    const runner = makeRunner({
      sessions,
      feedbackRequests,
      llmResponse:
        'Answer: Use Postgres. It is the project standard per the authoritative requirements.',
      capturedResponds,
    });

    const results = await runner.run({ autonomyBias: 0.7 });

    expect(results[0]!.sessionId).toBe('sess-101');
    expect(results[0]!.action).toBe('answer');
    expect(results[0]!.deliveredVia).toBe('feedback-respond');

    // Delivery went through ah feedback respond
    expect(capturedResponds).toHaveLength(1);
    expect(capturedResponds[0]!.requestId).toBe('req-001');
    expect(capturedResponds[0]!.answer.length).toBeGreaterThan(0);
  });

  it('defers to human when autonomy bias is too low (recent request)', async () => {
    const sessions: SessionSummary[] = [
      { id: 'sess-102', state: 'parked', recentMessages: 'What tech stack?' },
    ];

    const feedbackRequests: FeedbackRequest[] = [
      {
        id: 'req-002',
        sessionId: 'sess-102',
        question: 'What tech stack should I use?',
        options: ['React', 'Vue', 'Angular'],
        // Very recent — per-request bias will be near 0
        createdAt: new Date(Date.now() - 60_000),
      },
    ];

    const capturedResponds: Array<{ requestId: string; answer: string }> = [];
    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];

    const runner = makeRunner({
      sessions,
      feedbackRequests,
      llmResponse:
        'I will defer to the human. The question was just asked and I should not answer yet.',
      capturedResponds,
      capturedPrompts,
    });

    // Very low base bias + very recent request → per-request bias < 0.5 → defer
    const results = await runner.run({ autonomyBias: 0.1 });

    expect(results[0]!.action).toBe('defer');
    expect(results[0]!.deliveredVia).toBe('none');

    // No CLI delivery calls
    expect(capturedResponds).toHaveLength(0);
    expect(capturedPrompts).toHaveLength(0);
  });

  it('handles parked session without any associated feedback request as active', async () => {
    // Parked session but no matching feedback request → treated as active session
    const sessions: SessionSummary[] = [
      { id: 'sess-103', state: 'parked', recentMessages: 'Working on things…' },
    ];
    // No feedback requests for sess-103
    const feedbackRequests: FeedbackRequest[] = [];

    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];

    const runner = makeRunner({
      sessions,
      feedbackRequests,
      llmResponse: 'Continue.',
      capturedPrompts,
    });

    const results = await runner.run({ autonomyBias: 0.5 });

    // Falls through to the active-session path
    expect(results[0]!.sessionId).toBe('sess-103');
    expect(results[0]!.deliveredVia).toBe('session-prompt');
    expect(capturedPrompts).toHaveLength(1);
  });
});

// =============================================================================
// Consent boundary — `ah implement --auto-answer` category gate
// =============================================================================

describe('consentBoundaryFromCategories', () => {
  it('treats an empty/undefined set as fully permissive (legacy behaviour)', () => {
    for (const cats of [[], undefined]) {
      const b = consentBoundaryFromCategories(cats);
      expect(b).toEqual({
        allowContinue: true,
        allowAsyncFeedback: true,
        allowAnswerBlocking: true,
        allowAnswerPermission: true,
        allowProductDecision: true,
      });
    }
  });

  it('maps `none` to continue-only', () => {
    expect(consentBoundaryFromCategories(['none'])).toEqual({
      allowContinue: true,
      allowAsyncFeedback: false,
      allowAnswerBlocking: false,
      allowAnswerPermission: false,
      allowProductDecision: false,
    });
  });

  it('maps `questions` and `permissions` each to its own answer flag only', () => {
    expect(consentBoundaryFromCategories(['questions'])).toMatchObject({
      allowAnswerBlocking: true,
      allowAnswerPermission: false,
      allowAsyncFeedback: false,
    });
    // A permission gate needs `permissions`, and `permissions` alone does not
    // answer a question (operator decision, 2026-11-11).
    expect(consentBoundaryFromCategories(['permissions'])).toMatchObject({
      allowAnswerBlocking: false,
      allowAnswerPermission: true,
    });
  });

  it('maps `feedback` to async-feedback only, and `all` to everything', () => {
    expect(consentBoundaryFromCategories(['feedback'])).toMatchObject({
      allowAsyncFeedback: true,
      allowAnswerBlocking: false,
    });
    expect(consentBoundaryFromCategories(['all'])).toEqual({
      allowContinue: true,
      allowAsyncFeedback: true,
      allowAnswerBlocking: true,
      allowAnswerPermission: true,
      allowProductDecision: true,
    });
  });
});

describe('ManagerHeartbeatRunner — consent boundary gate', () => {
  it('defers a parked question when `--auto-answer none` even with high bias', async () => {
    const sessions: SessionSummary[] = [
      { id: 'sess-201', state: 'parked', recentMessages: 'Which database?' },
    ];
    const feedbackRequests: FeedbackRequest[] = [
      {
        id: 'req-201',
        sessionId: 'sess-201',
        question: 'Which database should I use?',
        options: ['Postgres', 'MySQL'],
        createdAt: new Date(Date.now() - 3_600_000), // 1h ago → bias fully ramped
      },
    ];
    const capturedResponds: Array<{ requestId: string; answer: string }> = [];

    const runner = makeRunner({
      sessions,
      feedbackRequests,
      llmResponse: 'Answer: Use Postgres.',
      capturedResponds,
    });

    // High bias would normally answer; `none` forbids answering blocking questions.
    const results = await runner.run({ autonomyBias: 0.9, autoAnswerCategories: ['none'] });

    expect(results[0]!.action).toBe('defer');
    expect(results[0]!.deliveredVia).toBe('none');
    expect(capturedResponds).toHaveLength(0);
  });

  it('answers a parked question when `--auto-answer questions` permits it', async () => {
    const sessions: SessionSummary[] = [
      { id: 'sess-202', state: 'parked', recentMessages: 'Which database?' },
    ];
    const feedbackRequests: FeedbackRequest[] = [
      {
        id: 'req-202',
        sessionId: 'sess-202',
        question: 'Which database should I use?',
        options: ['Postgres', 'MySQL'],
        createdAt: new Date(Date.now() - 3_600_000),
      },
    ];
    const capturedResponds: Array<{ requestId: string; answer: string }> = [];

    const runner = makeRunner({
      sessions,
      feedbackRequests,
      llmResponse: 'Answer: Use Postgres, the project standard.',
      capturedResponds,
    });

    const results = await runner.run({ autonomyBias: 0.9, autoAnswerCategories: ['questions'] });

    expect(results[0]!.action).toBe('answer');
    expect(results[0]!.deliveredVia).toBe('feedback-respond');
    expect(capturedResponds).toHaveLength(1);
  });

  it('downgrades async-feedback to continue when `--auto-answer` excludes feedback', async () => {
    const sessions: SessionSummary[] = [
      { id: 'sess-203', state: 'active', recentMessages: 'Should I use Postgres or MySQL?' },
    ];
    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];

    const runner = makeRunner({
      sessions,
      llmResponse:
        'I will open a feedback request to ask the user and steer the implementer meanwhile.',
      capturedPrompts,
    });

    // `questions` permits answering blocking questions but NOT opening async feedback.
    const results = await runner.run({ autonomyBias: 0.5, autoAnswerCategories: ['questions'] });

    expect(results[0]!.action).toBe('continue');
    expect(results[0]!.deliveredVia).toBe('session-prompt');
    expect(capturedPrompts).toHaveLength(1);
  });
});

// =============================================================================
// parseManagerDecision — action parsing
// =============================================================================

describe('parseManagerDecision', () => {
  it('parses "continue" from a plain continue response', () => {
    const d = parseManagerDecision('Continue. The implementation is on track.');
    expect(d.action).toBe('continue');
  });

  it('parses "steer" from a redirect response', () => {
    const d = parseManagerDecision('Steer: Focus on the failing test instead of the whole module.');
    expect(d.action).toBe('steer');
    expect(d.message).toBeTruthy();
  });

  it('parses "answer" from an answer response', () => {
    const d = parseManagerDecision(
      'Answer: Use Postgres. It is the project standard as specified in the authoritative requirements.',
    );
    expect(d.action).toBe('answer');
    expect(d.message).toBeTruthy();
  });

  it('parses "defer" when response says to leave it for the human', () => {
    const d = parseManagerDecision(
      'I will defer to the human. This is outside the consent boundary.',
    );
    expect(d.action).toBe('defer');
  });

  it('parses "defer" from "leave it for the human" phrasing', () => {
    const d = parseManagerDecision('Leave it for the human — this requires product judgement.');
    expect(d.action).toBe('defer');
  });

  it('parses "async-feedback" from async-request language', () => {
    const d = parseManagerDecision(
      'I will open a feedback request to the user while steering the implementer.',
    );
    expect(d.action).toBe('async-feedback');
  });

  it('defaults to "continue" for unrecognized responses', () => {
    const d = parseManagerDecision('Everything looks fine, good progress.');
    expect(d.action).toBe('continue');
  });

  it('includes the message text for continue responses', () => {
    const d = parseManagerDecision('Great work, keep going on the parser implementation.');
    expect(d.action).toBe('continue');
    expect(d.message).toBeTruthy();
  });
});

// =============================================================================
// renderHeartbeatDecisionPrompt — template variable substitution
// =============================================================================

describe('renderHeartbeatDecisionPrompt', () => {
  it('substitutes all template variables', () => {
    const result = renderHeartbeatDecisionPrompt(HEARTBEAT_TEMPLATE, {
      implementerRecentMessages: 'Implementing the parser…',
      implementerState: 'ended-turn',
      currentPlan: 'M4: smart outer loop',
      outstandingRequests: '(none)',
      autonomyBias: '0.5',
      specRoot: '/repo/specs',
      userPreferences: 'prefer TypeScript',
      instructionsInbox: '(empty)',
      availableCliTools: 'ah session prompt, ah feedback respond',
    });

    expect(result).toContain('Implementing the parser…');
    expect(result).toContain('ended-turn');
    expect(result).toContain('M4: smart outer loop');
    expect(result).toContain('(none)');
    expect(result).toContain('0.5');
    expect(result).toContain('/repo/specs');
    expect(result).toContain('prefer TypeScript');
    expect(result).toContain('ah session prompt');
    // No unresolved placeholders remain
    expect(result).not.toContain('{{');
  });

  // Expected failure: `renderHeartbeatDecisionPrompt` does not fill the
  // operator bandwidth telemetry the shipped template declares
  // (`{{OPERATOR_RESPONSE_LATENCY}}`, `{{CONCURRENT_USER_SESSIONS}}`), and
  // replaces only the first occurrence of each placeholder, so the
  // template's Variables section keeps them literal. The
  // FM6 deliverable "The TypeScript heartbeat renderer fills the operator
  // bandwidth telemetry" (milestones/2026-10-28-Fleet-and-Campaign-Manager)
  // makes it pass; the fix removes `.fails`.
  it.fails('fills every placeholder of the shipped ah-lib template', () => {
    const shipped = readFileSync(
      fileURLToPath(
        new URL('../../../ah-lib/agents/manager/Heartbeat-Decision.md', import.meta.url),
      ),
      'utf8',
    );
    const result = renderHeartbeatDecisionPrompt(shipped, {
      implementerRecentMessages: '',
      implementerState: 'ended-turn',
      currentPlan: '',
      outstandingRequests: '(none)',
      autonomyBias: '0.5',
      specRoot: '/repo/specs',
      userPreferences: '',
      instructionsInbox: '',
      availableCliTools: '',
    });

    expect(result.match(/\{\{[A-Z_]+\}\}/g) ?? []).toEqual([]);
  });
});

// =============================================================================
// renderAnswerQuestionPrompt — template variable substitution
// =============================================================================

describe('renderAnswerQuestionPrompt', () => {
  it('substitutes all template variables', () => {
    const result = renderAnswerQuestionPrompt(ANSWER_TEMPLATE, {
      question: 'Which database?',
      options: ['Postgres', 'MySQL'],
      askingAgentMessages: 'Asking about the database choice.',
      currentPlan: 'M4: smart outer loop',
      autonomyBias: 0.7,
      elapsedSinceRequest: '1h 0m',
      recommendation: '(none)',
      specRoot: '/repo/specs',
      consentBoundary: 'medium autonomy',
      userPreferences: '',
      instructionsInbox: '',
    });

    expect(result).toContain('Which database?');
    expect(result).toContain('Postgres');
    expect(result).toContain('MySQL');
    expect(result).toContain('0.7');
    expect(result).toContain('1h 0m');
    expect(result).toContain('medium autonomy');
    // No unresolved placeholders remain
    expect(result).not.toContain('{{');
  });

  it('fills every placeholder of the shipped ah-lib template', () => {
    // The real template, not a copy: a placeholder added to the ah-lib file
    // must be filled here too, or the Manager is sent a literal `{{VAR}}`.
    const shipped = readFileSync(
      fileURLToPath(
        new URL('../../../ah-lib/agents/manager/Answer-Implementer-Question.md', import.meta.url),
      ),
      'utf8',
    );
    const result = renderAnswerQuestionPrompt(shipped, {
      question: 'Which database?',
      askingAgentMessages: '',
      currentPlan: '',
      autonomyBias: 0.5,
      elapsedSinceRequest: '1h 0m',
      recommendation: '',
      specRoot: '/repo/specs',
      consentBoundary: 'continue only',
      userPreferences: '',
      instructionsInbox: '',
    });

    expect(result.match(/\{\{[A-Z_]+\}\}/g) ?? []).toEqual([]);
    expect(result).toContain('this evaluation is on the elapsed-time schedule');
  });
});

// =============================================================================
// SmartLoopStrategy — structural / duck-type test
// =============================================================================

describe('SmartLoopStrategy — structure', () => {
  it('is an ExecutionStrategy with execute() and name SMART', () => {
    // Verify that SmartLoopStrategy is wired as an ExecutionStrategy without
    // running the full planning loop. We supply a no-op heartbeat runner.
    const noopRunner = new ManagerHeartbeatRunner(
      { getActiveSessions: async () => [], getFeedbackRequests: async () => [] },
      { sessionPrompt: async () => {}, feedbackRespond: async () => {} },
      { complete: async () => 'Continue.' },
      makeMockTemplateLoader(),
    );

    const strategy = new SmartLoopStrategy(noopRunner, { autonomyBias: 0.5 });

    expect(strategy.name).toBe('SMART');
    expect(typeof strategy.execute).toBe('function');
  });
});

// =============================================================================
// Integration: all delivery goes through ah session prompt / ah feedback respond
// =============================================================================

describe('Delivery path invariant — all actions use ah session prompt or ah feedback respond', () => {
  it('continue action uses session-prompt only', async () => {
    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];
    const capturedResponds: Array<{ requestId: string; answer: string }> = [];

    const runner = makeRunner({
      sessions: [{ id: 'sess-x', state: 'active' }],
      llmResponse: 'Continue with the current work.',
      capturedPrompts,
      capturedResponds,
    });

    await runner.run({ autonomyBias: 0.5 });

    expect(capturedPrompts.length).toBeGreaterThan(0);
    expect(capturedResponds).toHaveLength(0);
  });

  it('answer action uses feedback-respond only (not session-prompt)', async () => {
    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];
    const capturedResponds: Array<{ requestId: string; answer: string }> = [];

    const runner = makeRunner({
      sessions: [{ id: 'sess-y', state: 'parked' }],
      feedbackRequests: [
        {
          id: 'req-y',
          sessionId: 'sess-y',
          question: 'Use tabs or spaces?',
          createdAt: new Date(Date.now() - 7_200_000), // 2 hours → bias has ramped
        },
      ],
      llmResponse: 'Answer: Use spaces, as specified in the project coding style.',
      capturedPrompts,
      capturedResponds,
    });

    const results = await runner.run({ autonomyBias: 0.8 });

    // The answer path uses feedback-respond; session-prompt is NOT called
    const answerResult = results.find(r => r.action === 'answer');
    if (answerResult) {
      expect(answerResult.deliveredVia).toBe('feedback-respond');
      expect(capturedResponds.length).toBeGreaterThan(0);
      expect(capturedPrompts).toHaveLength(0);
    } else {
      // If bias was still below threshold, it deferred — that's also valid
      expect(results[0]!.action).toBe('defer');
    }
  });

  it('defer action calls neither session-prompt nor feedback-respond', async () => {
    const capturedPrompts: Array<{ sessionId: string; message: string }> = [];
    const capturedResponds: Array<{ requestId: string; answer: string }> = [];

    const runner = makeRunner({
      sessions: [{ id: 'sess-z', state: 'parked' }],
      feedbackRequests: [
        {
          id: 'req-z',
          sessionId: 'sess-z',
          question: 'Major architecture change?',
          createdAt: new Date(Date.now() - 120_000), // 2 min ago, very recent
        },
      ],
      llmResponse: 'Defer. I should not make this product decision; leave it for the human.',
      capturedPrompts,
      capturedResponds,
    });

    await runner.run({ autonomyBias: 0.05 }); // very low bias → per-request bias < 0.5

    expect(capturedPrompts).toHaveLength(0);
    expect(capturedResponds).toHaveLength(0);
  });
});
