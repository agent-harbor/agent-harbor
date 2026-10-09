/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah exec speculate` — research every possible answer of a question while the
 * user thinks, and prune on the reply.
 *
 * The question is an `options` feedback request whose options are the candidate
 * answers. Either the loop raises it (`--question` with one `--answer
 * <id>=<label>` per candidate), or it explores one the caller already raised
 * (`--feedback <id>`, optionally narrowed to some of its options with
 * `--answer <id>`). Each candidate answer is researched by a session of its own,
 * in a workspace of its own (`--working-copy`, isolated by default), at most
 * `--max-concurrent` at a time with the excess queued; the answer cancels the
 * excluded sessions, releasing their workspaces, and re-aims the kept ones.
 * The decisions live in `../speculative-research.ts`; this file only reads the
 * invocation and renders the prompts.
 */

import { sdk, type SpawnSessionRequest, type WorkingCopyMode } from '@agent-harbor/sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagNumber,
  flagOptional,
  flagString,
  goalOf,
  parseArgs,
  renderWorkflowTemplate,
  runLoop,
  type ParsedArgs,
} from '../utils.js';
import {
  DEFAULT_ANSWER_POLL_MS,
  DEFAULT_MAX_SPECULATIVE_SESSIONS,
  speculate,
  type AnswerDecision,
  type Direction,
} from '../speculative-research.js';

const WORKING_COPY_MODES: readonly WorkingCopyMode[] = [
  'in-place',
  'isolated',
  'worktree',
  'cow-overlay',
];

/**
 * Speculative branches must not see each other's edits, so the default is an
 * isolated copy rather than the task's shared workspace.
 */
const DEFAULT_WORKING_COPY: WorkingCopyMode = 'isolated';

/** Every `--answer` value, uncut: a label may contain commas. */
function answerFlags(args: ParsedArgs): string[] {
  const value = args.flags['answer'];
  if (value === undefined || value === true) return [];
  return (Array.isArray(value) ? value : [value]).map(entry => entry.trim()).filter(Boolean);
}

/** `id=label` → a direction; a bare `id` keeps the id as its label. */
function parseDirection(raw: string): Direction {
  const split = raw.indexOf('=');
  const answer = (split < 0 ? raw : raw.slice(0, split)).trim();
  const label = (split < 0 ? raw : raw.slice(split + 1)).trim();
  if (!answer) throw new Error(`--answer '${raw}' names no answer id`);
  return { answer, label: label || answer };
}

function workingCopyFrom(args: ParsedArgs): WorkingCopyMode {
  const mode = flagString(args, 'working-copy', DEFAULT_WORKING_COPY) as WorkingCopyMode;
  if (!WORKING_COPY_MODES.includes(mode)) {
    throw new Error(
      `--working-copy must be one of ${WORKING_COPY_MODES.join(', ')}; got '${mode}'. ` +
        'Speculative branches explore answers that exclude one another, so each needs a ' +
        'workspace the others cannot see.',
    );
  }
  return mode;
}

/** The request being explored, as much of it as this loop reads. */
interface ExploredRequest {
  id: string;
  question: string;
  type?: string;
  status?: string;
  options?: Array<{ id: string; label: string }>;
}

/** Resolve or raise the request, and the directions to explore on it. */
async function resolveRequest(
  args: ParsedArgs,
  requested: Direction[],
): Promise<{ request: ExploredRequest; directions: Direction[] }> {
  const existing = flagOptional(args, 'feedback');
  if (existing) {
    const request = (await sdk.feedback.get(existing)) as ExploredRequest;
    if (request.type !== 'options' || !request.options?.length) {
      throw new Error(
        `feedback request ${existing} is not an options request; speculation explores the ` +
          'candidate answers an options request offers',
      );
    }
    if (request.status !== 'pending') {
      throw new Error(`feedback request ${existing} is ${request.status}, not pending`);
    }
    const offered = request.options.map(option => ({ answer: option.id, label: option.label }));
    if (requested.length === 0) return { request, directions: offered };
    const directions = requested.map(direction => {
      const option = offered.find(candidate => candidate.answer === direction.answer);
      if (!option) {
        throw new Error(`--answer '${direction.answer}' is not an option of request ${existing}`);
      }
      return option;
    });
    return { request, directions };
  }

  const question = flagOptional(args, 'question');
  if (!question) {
    throw new Error(
      'Name the question to speculate on.\n\n' +
        'Either raise it here:\n' +
        '  ah exec speculate --question "Who is this for?" --answer solo=Individuals ' +
        '--answer team=Teams "<brief>"\n' +
        'or explore a pending options request you already raised:\n' +
        '  ah exec speculate --feedback <id> "<brief>"',
    );
  }
  if (requested.length < 2) {
    throw new Error('a question needs at least two --answer candidates to speculate across');
  }
  const created = (await sdk.feedback.queue({
    type: 'options',
    question,
    options: requested.map(direction => ({ id: direction.answer, label: direction.label })),
  })) as { id: string };
  console.log(`Asked: ${question} (feedback ${created.id})`);
  return {
    request: {
      id: String(created.id),
      question,
      type: 'options',
      status: 'pending',
      options: requested.map(direction => ({ id: direction.answer, label: direction.label })),
    },
    directions: requested,
  };
}

/** Where a branch keeps its findings, inside its own workspace. */
function notesPath(direction: Direction): string {
  return `speculation/${direction.answer}.md`;
}

function labels(directions: readonly Direction[]): string {
  return directions.length === 0 ? '(none)' : directions.map(d => d.label).join('; ');
}

export async function executeLoop(argv?: string[]): Promise<void> {
  const args = parseArgs(argv);
  const brief = flagOptional(args, 'brief') ?? goalOf(args);
  const requested = answerFlags(args).map(parseDirection);
  const maxConcurrent = flagNumber(args, 'max-concurrent', DEFAULT_MAX_SPECULATIVE_SESSIONS);
  const workingCopy = workingCopyFrom(args);
  const agent = flagString(args, 'agent', '').trim() || undefined;
  const pollMs = flagNumber(args, 'poll-ms', DEFAULT_ANSWER_POLL_MS);

  const explorePromptFor =
    (question: string, directions: readonly Direction[]) => (direction: Direction) =>
      renderWorkflowTemplate('speculation/explore.md', {
        QUESTION: question,
        BRIEF: brief || '(none given)',
        DIRECTION: direction.answer,
        DIRECTION_LABEL: direction.label,
        OTHER_DIRECTIONS: directions
          .filter(other => other.answer !== direction.answer)
          .map(other => `- ${other.label}`)
          .join('\n'),
        NOTES_PATH: notesPath(direction),
      });

  if (flagBool(args, 'dry-run')) {
    const question = flagOptional(args, 'question') ?? '(the question of the named request)';
    console.log('Outer loop mode: rigid');
    console.log(`Speculation: ${requested.length} answer(s), at most ${maxConcurrent} at once`);
    console.log(`Working copy: ${workingCopy}`);
    if (requested.length > 0) {
      emitDryRunPrompt(explorePromptFor(question, requested)(requested[0]), 'SPECULATIVE BRANCH');
    }
    return;
  }

  const { request, directions } = await resolveRequest(args, requested);
  const spawn: Omit<SpawnSessionRequest, 'prompt'> = {
    role: 'research',
    ...(agent ? { agent } : {}),
    workingCopy,
    metadata: { loopMode: 'rigid' },
  };

  const outcome = await speculate({
    feedbackId: request.id,
    directions,
    maxConcurrent,
    spawn,
    pollMs,
    explorePrompt: explorePromptFor(request.question, directions),
    reaimPrompt: (direction: Direction, decision: AnswerDecision) =>
      renderWorkflowTemplate('speculation/narrowed.md', {
        QUESTION: request.question,
        CHOSEN: labels(decision.kept),
        EXCLUDED: labels(decision.excluded),
        COMMENT: decision.comment ? `Their comment: ${decision.comment}` : '',
        DIRECTION_LABEL: direction.label,
        NOTES_PATH: notesPath(direction),
      }),
  });

  console.log(
    `\nSpeculation settled (${outcome.status}): ${outcome.kept.length} kept, ` +
      `${outcome.pruned.length} pruned.`,
  );
  for (const branch of outcome.kept) {
    console.log(`  continuing: ${branch.direction.label} in session ${branch.sessionId}`);
  }
}

// Auto-run only as a script; importing it for a test must not start a run.
if (require.main === module) {
  runLoop('speculate', () => executeLoop());
}
