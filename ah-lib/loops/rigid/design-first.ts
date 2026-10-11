/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah exec design-first` — the research-first workflow with the phase order
 * `specs/Long-Horizon-Task-Execution.md` § "Research & Feature Discovery"
 * prescribes since it was amended by `specs/Design-First-Product-Development.md`:
 *
 *   1. **Phase 1 research and the first mockup, concurrently.** One research
 *      session per discovery facet, and — at the same time, not after — one
 *      session that renders the product's primary screen as throwaway HTML.
 *      The mockup is put to the user as soon as it exists ("is this what you
 *      had in mind?"), while the research is still running.
 *   2. **Phase 4, after the mockup.** The features the research found are put
 *      to the user for prioritization only once the mockup question has been
 *      asked. The cheapest test of the premise comes first; the most thorough
 *      elaboration of it comes second.
 *   3. **Phase 5, keeping the later mockups.** The plan is generated once the
 *      user has answered both, and it must carry the durable design workspace —
 *      Storybook, the IsoNim editor or an equivalent — whose first stories are
 *      the agreed mockup. A plan without one is refused: amending the order
 *      must not drop the mockups later milestones produce.
 *
 * Phases 2 and 3 (elaboration, coherence refinement) are the `ah research
 * refine` campaign and run on the catalog this writes; this loop is about the
 * ORDER the premise is tested in, which is the part the amendment changed.
 *
 * Every prompt is under `ah-lib/workflows/design-first/`. The ordering is
 * pinned at the daemon by `tests/unified-e2e/tests/plan_implement_e2e.rs`
 * (`test_the_first_mockup_runs_before_the_phase_it_used_to_follow`).
 */

import * as fs from 'fs';
import * as path from 'path';
import { sdk, type SpawnSessionRequest } from '@agent-harbor/sdk';
import { deriveProjectName } from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagList,
  flagNumber,
  flagString,
  goalOf,
  parseArgs,
  renderWorkflowTemplate,
  runLoop,
  runSession,
  runSessionsConcurrently,
} from '../utils.js';
import { DEFAULT_ANSWER_POLL_MS, waitForFeedbackSettled } from '../speculative-research.js';

/** The Phase 1 discovery facets (`Long-Horizon-Task-Execution.md` § "Phase 1"). */
const FACET_QUESTIONS: Record<string, string> = {
  market: 'What are the standard features of a product like this?',
  technical: 'What technical components does a product like this need?',
  competitive: 'What features do the leading products of this kind offer?',
  'user-expectations': 'What do users expect from a modern product of this kind?',
};
const DEFAULT_FACETS = Object.keys(FACET_QUESTIONS);

/** The frame the first mockup is laid out at, and annotated in. */
const MOCKUP_WIDTH = 1280;
const MOCKUP_HEIGHT = 800;

/** The mockup question's answers. */
export const MOCKUP_AS_SHOWN = 'as-shown';
export const MOCKUP_RETHINK = 'rethink';

/** One feature a research facet reported. */
export interface FacetFeature {
  readonly name: string;
  readonly description: string;
  /** Every facet that reported it. */
  readonly facets: readonly string[];
}

/**
 * Read the features every facet wrote, merged by name (case-insensitively).
 *
 * A facet whose file is missing or unreadable contributes nothing and is named
 * in the returned `absent` list rather than failing the campaign: one facet
 * that answered in prose must not discard the three that did not.
 */
export function readFacetFeatures(files: ReadonlyArray<{ facet: string; file: string }>): {
  features: FacetFeature[];
  absent: string[];
} {
  const merged = new Map<string, { name: string; description: string; facets: string[] }>();
  const absent: string[] = [];
  for (const { facet, file } of files) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
    } catch (error) {
      absent.push(`${facet}: ${(error as Error).message}`);
      continue;
    }
    const list = (parsed as { features?: unknown } | null)?.features;
    if (!Array.isArray(list)) {
      absent.push(`${facet}: no "features" array in ${file}`);
      continue;
    }
    for (const entry of list) {
      const name = String((entry as { name?: unknown })?.name ?? '').trim();
      if (!name) continue;
      const description = String((entry as { description?: unknown })?.description ?? '').trim();
      const key = name.toLowerCase();
      const existing = merged.get(key);
      if (existing) {
        if (!existing.facets.includes(facet)) existing.facets.push(facet);
      } else {
        merged.set(key, { name, description, facets: [facet] });
      }
    }
  }
  return { features: [...merged.values()], absent };
}

/** A feature's option id on the prioritization request. */
export function featureOptionId(feature: FacetFeature, index: number): string {
  const slug = feature.name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return `f${index + 1}-${slug || 'feature'}`.slice(0, 64);
}

/**
 * The milestone of a plan that stands up the durable design workspace, or
 * `undefined` when the plan has none.
 *
 * A milestone is a `** M<N>: …` heading and everything up to the next one; it
 * qualifies when it names a component-isolation environment. This is the check
 * that keeps the Storybook mockups of later milestones in the plan after the
 * first mockup moved ahead of Phase 4.
 */
export function designWorkspaceMilestone(plan: string): string | undefined {
  const sections = plan.split(/^(?=\*\* M\d+:)/m).filter(section => /^\*\* M\d+:/.test(section));
  const workspace = /storybook|isonim|component[- ]isolation/i;
  const found = sections.find(section => workspace.test(section));
  return found
    ?.split('\n')[0]
    .replace(/^\*\* /, '')
    .trim();
}

function featureLines(features: readonly FacetFeature[]): string {
  return features.length === 0
    ? '(none)'
    : features.map(feature => `- ${feature.name}: ${feature.description}`).join('\n');
}

export async function executeLoop(argv?: string[]): Promise<void> {
  const args = parseArgs(argv);
  const description = goalOf(args);
  if (!description) {
    throw new Error(
      'No product description given.\n\nUsage:\n  ah exec design-first "A habit tracker for families"',
    );
  }
  const projectName = flagString(args, 'project-name', deriveProjectName(description));
  const specsDir = flagString(args, 'output-dir', path.join('specs', projectName));
  const facets = flagList(args, 'facets');
  const chosenFacets = facets.length > 0 ? facets : DEFAULT_FACETS;
  for (const facet of chosenFacets) {
    if (!FACET_QUESTIONS[facet]) {
      throw new Error(`Unknown discovery facet '${facet}' (expected ${DEFAULT_FACETS.join(', ')})`);
    }
  }
  const mockupDir = flagString(args, 'mockup-dir', path.join('mockups', projectName));
  const mockupPath = path.posix.join(mockupDir.split(path.sep).join('/'), 'index.html');
  const agent = flagString(args, 'agent', '').trim() || undefined;
  const pollMs = flagNumber(args, 'poll-ms', DEFAULT_ANSWER_POLL_MS);
  const planPath = path.posix.join(
    specsDir.split(path.sep).join('/'),
    `${projectName}.milestones.org`,
  );
  const facetFile = (facet: string) =>
    path.posix.join(specsDir.split(path.sep).join('/'), 'research', `${facet}.json`);

  const base: Omit<SpawnSessionRequest, 'prompt' | 'role'> = {
    ...(agent ? { agent } : {}),
  };
  const researchPrompt = (facet: string) =>
    renderWorkflowTemplate('design-first/research-facet.md', {
      PROJECT_DESCRIPTION: description,
      FACET: facet,
      FACET_QUESTION: FACET_QUESTIONS[facet],
      OUTPUT_PATH: facetFile(facet),
    });
  const mockupPrompt = renderWorkflowTemplate('design-first/mockup.md', {
    PROJECT_DESCRIPTION: description,
    MOCKUP_PATH: mockupPath,
    WIDTH: String(MOCKUP_WIDTH),
    HEIGHT: String(MOCKUP_HEIGHT),
  });

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(
      `Phase 1 (${chosenFacets.join(', ')}) and the first mockup run concurrently; Phase 4 ` +
        'follows the mockup question; Phase 5 keeps the design workspace.',
    );
    emitDryRunPrompt(mockupPrompt, 'FIRST MOCKUP');
    return;
  }

  // --- Phase 1 and the first mockup, concurrently. --------------------------
  console.log(
    `Phase 1 research (${chosenFacets.join(', ')}) and the first mockup, concurrently...`,
  );
  const research = runSessionsConcurrently(
    chosenFacets.map(facet => ({
      label: `research ${facet}`,
      request: {
        ...base,
        role: 'research' as const,
        prompt: researchPrompt(facet),
        metadata: { phase: 'research', facet, loopMode: 'rigid' },
      },
    })),
  );
  const mockupQuestion = (async (): Promise<string> => {
    await runSession('first mockup', {
      ...base,
      role: 'implementation',
      prompt: mockupPrompt,
      metadata: { phase: 'mockup', loopMode: 'rigid' },
    });
    if (!fs.existsSync(path.resolve(mockupPath))) {
      throw new Error(`the first mockup session wrote nothing at ${mockupPath}`);
    }
    // Asked the moment the mockup exists — research is still running.
    const asked = (await sdk.feedback.queue({
      type: 'options',
      question: 'Is this what you had in mind?',
      contentDir: path.resolve(mockupDir),
      attachments: [
        {
          id: 'first-mockup',
          type: 'url',
          src: 'index.html',
          width: MOCKUP_WIDTH,
          height: MOCKUP_HEIGHT,
          caption: 'First mockup of the primary screen',
        },
      ],
      options: [
        { id: MOCKUP_AS_SHOWN, label: 'Yes — this is the product' },
        { id: MOCKUP_RETHINK, label: 'No — this is not what I meant' },
      ],
      context: { phase: 'mockup' },
    })) as { id: string };
    console.log(`Asked about the first mockup (feedback ${asked.id})`);
    return String(asked.id);
  })();

  const [, mockupFeedbackId] = await Promise.all([research, mockupQuestion]);

  // --- Phase 4: prioritization, after the mockup question. -----------------
  const { features, absent } = readFacetFeatures(
    chosenFacets.map(facet => ({ facet, file: path.resolve(facetFile(facet)) })),
  );
  for (const reason of absent) console.warn(`  No findings from facet ${reason}`);
  if (features.length === 0) {
    throw new Error('Phase 1 research found no features; there is nothing to prioritize');
  }
  const options = features.map((feature, index) => ({
    id: featureOptionId(feature, index),
    label: feature.name,
    description: feature.description,
  }));
  const priorities = (await sdk.feedback.queue({
    type: 'options',
    question: 'Which of these must the first release have?',
    options,
    context: { phase: 'prioritization' },
  })) as { id: string };
  console.log(
    `Phase 4: asked to prioritize ${features.length} feature(s) (feedback ${priorities.id})`,
  );

  // --- Both answers, then Phase 5. ----------------------------------------
  const [verdict, chosen] = await Promise.all([
    waitForFeedbackSettled(mockupFeedbackId, pollMs),
    waitForFeedbackSettled(String(priorities.id), pollMs),
  ]);
  const selected = (answer: { status?: string; response?: unknown }): string[] =>
    answer.status === 'answered'
      ? (((answer.response as { selectedOptions?: unknown })?.selectedOptions as string[]) ?? [])
      : [];
  if (!selected(verdict).includes(MOCKUP_AS_SHOWN)) {
    console.log(
      'The mockup did not match what the user had in mind; no plan is written until the premise ' +
        'is re-established with a new mockup.',
    );
    return;
  }
  const must = new Set(selected(chosen));
  const prioritized = features.filter((feature, index) => must.has(options[index].id));
  const rest = features.filter((feature, index) => !must.has(options[index].id));

  console.log('Phase 5: milestone planning...');
  await runSession('plan milestones', {
    ...base,
    role: 'planning',
    prompt: renderWorkflowTemplate('design-first/plan.md', {
      PROJECT_DESCRIPTION: description,
      MOCKUP_PATH: mockupPath,
      MOCKUP_VERDICT: 'yes, this is the product',
      PRIORITIZED_FEATURES: featureLines(prioritized),
      OTHER_FEATURES: featureLines(rest),
      OUTPUT_PATH: planPath,
    }),
    metadata: { phase: 'plan', loopMode: 'rigid' },
  });
  if (!fs.existsSync(path.resolve(planPath))) {
    throw new Error(`the planning session wrote no plan at ${planPath}`);
  }
  const milestone = designWorkspaceMilestone(fs.readFileSync(path.resolve(planPath), 'utf8'));
  if (!milestone) {
    throw new Error(
      `the plan at ${planPath} has no milestone that stands up a durable design workspace ` +
        '(Storybook, the IsoNim editor, or an equivalent component-isolation environment). ' +
        'The first mockup moved ahead of Phase 4; the mockups later milestones produce did not ' +
        'move out of the plan.',
    );
  }
  console.log(`Plan written to ${planPath}; the design workspace lands in ${milestone}.`);
}

// Auto-run only as a script; importing it for a test must not start a campaign.
if (require.main === module) {
  runLoop('design-first', () => executeLoop());
}
