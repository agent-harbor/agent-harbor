/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid design loop.
 *
 * A deterministic realisation of the campaign the Manager playbooks describe
 * (`ah-lib/agents/manager/design/<target>.md`) and the skills codify
 * (`ah-lib/skills/Logo-Design.md`, `ah-lib/skills/Website-Prototyping.md`):
 *
 *   1. Concurrent exploration — one implementation session per style direction,
 *      each writing pure HTML/CSS/SVG into its own concept directory.
 *   2. Screenshot-driven visual iteration — a reviewer session screenshots the
 *      rendered page, scores it and writes findings; an implementation session
 *      acts on them; repeat until a rendered review's score hits the bar or the
 *      round cap. A static review (the reviewer could not render) never ends it.
 *   3. Delivery — one `feedback.ask` of type `options`, one option per concept,
 *      each carrying a `url` attachment into the served `contentDir` so the
 *      developer compares live previews in the WebUI.
 *   4. Finalization — production asset extraction (logo) or substrate
 *      migration (website) for the concept the developer picked.
 *
 * Every prompt below comes from `ah-lib/workflows/design/`; this file decides
 * only the sequence. Unlike the agentic loop it makes no judgement calls of its
 * own, which is what makes it repeatable and what the playbooks warn is
 * *weaker* than agentic iteration.
 */

import * as fs from 'fs';
import * as path from 'path';
import { sdk } from '@agent-harbor/sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagList,
  flagNumber,
  flagOptional,
  flagString,
  goalOf,
  parseArgs,
  readAhLibAsset,
  renderWorkflowTemplate,
  runLoop,
  runSession,
  runSessionsConcurrently,
} from '../utils.js';
import { conceptSlug, designFragment, designTarget, type DesignTarget } from '../design-targets.js';

/** The score a concept must reach before it is offered to the developer. */
const DEFAULT_SCORE_THRESHOLD = 10;
/** Visual-iteration rounds per concept before the loop gives up on the bar. */
const DEFAULT_MAX_ROUNDS = 3;
/** Concurrent explorers when `--concepts` and `--styles` are both absent. */
const DEFAULT_CONCEPT_COUNT = 3;

/** What a reviewer session writes so the loop can read its verdict. */
export interface ConceptReview {
  /** `rendered` when the score is of screenshots; `static` for structural checks only. */
  mode: 'rendered' | 'static';
  score: number;
  findings: string[];
}

interface Concept {
  style: string;
  slug: string;
  dir: string;
}

/** Read a concept's `review.json`, tolerating a reviewer that wrote nothing. */
export function readReview(conceptDir: string): ConceptReview | undefined {
  const reviewPath = path.join(conceptDir, 'review.json');
  if (!fs.existsSync(reviewPath)) return undefined;
  try {
    const parsed = JSON.parse(fs.readFileSync(reviewPath, 'utf8')) as Partial<ConceptReview>;
    const score = Number(parsed.score);
    if (!Number.isFinite(score)) return undefined;
    return {
      // Only a review that says it rendered counts as rendered.
      mode: parsed.mode === 'rendered' ? 'rendered' : 'static',
      score,
      findings: Array.isArray(parsed.findings) ? parsed.findings.map(String) : [],
    };
  } catch {
    return undefined;
  }
}

/**
 * Whether a review ends a concept's refinement early: only a rendered review
 * that meets the threshold does. A static review informs the next round.
 */
export function reviewEndsRefinement(review: ConceptReview, threshold: number): boolean {
  return review.mode === 'rendered' && review.score >= threshold;
}

async function executeLoop(): Promise<void> {
  const args = parseArgs();

  const target = flagString(args, 'target', '');
  if (!target) {
    throw new Error('Missing --target argument (e.g. `logo` or `website`)');
  }
  const brief = flagOptional(args, 'prompt') ?? goalOf(args);
  const conventions: DesignTarget = designTarget(target);

  // The playbook is required even in rigid mode: it is the spec for what this
  // campaign is, and a target without one is a target we cannot design for.
  readAhLibAsset('agents', 'manager', 'design', `${target}.md`);
  const guardrails = designFragment(target, 'guardrails');
  const finalization = designFragment(target, 'finalization');

  const contentDir = flagString(args, 'content-dir', 'previews');
  // The agent every phase of this campaign runs.
  //
  // Passed to EVERY `spawnSession` rather than relied on as a default: a
  // session that names no agent falls back to the daemon's own default, so a
  // campaign the operator started with `--agent codex` ran Claude for every
  // phase and said nothing about it. The same defect `ah implement --agent`
  // had, in the same shape, one loop over.
  const agent = flagString(args, 'agent', '') || undefined;
  const threshold = flagNumber(args, 'score-threshold', DEFAULT_SCORE_THRESHOLD);
  const maxRounds = flagNumber(args, 'max-rounds', DEFAULT_MAX_ROUNDS);

  const requestedStyles = flagList(args, 'styles');
  const conceptCount = flagNumber(
    args,
    'concepts',
    requestedStyles.length || DEFAULT_CONCEPT_COUNT,
  );
  const styles =
    requestedStyles.length > 0
      ? requestedStyles
      : Array.from(
          { length: Math.max(1, conceptCount) },
          (_, i) => conventions.defaultStyles[i % conventions.defaultStyles.length],
        );

  const concepts: Concept[] = styles.map((style, index) => {
    const slug = conceptSlug(style, index);
    return { style, slug, dir: path.resolve(contentDir, slug) };
  });

  const briefText = brief || '(none given)';
  const conceptDirOf = (concept: Concept) => path.posix.join(contentDir, concept.slug);

  const explorePrompt = (concept: Concept) =>
    renderWorkflowTemplate('design/explore.md', {
      TARGET: target,
      BRIEF: briefText,
      STYLE: concept.style,
      CONCEPT_DIR: conceptDirOf(concept),
      REQUIRED_ARTIFACTS: conventions.requiredArtifacts.map(a => `- \`${a}\``).join('\n'),
      GUARDRAILS: guardrails,
    });

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(`Design target: ${target}`);
    console.log(`Concepts: ${concepts.map(c => `${c.style} -> ${c.slug}/`).join(', ')}`);
    console.log(`Visual iteration: up to ${maxRounds} rounds, ship at ${threshold}/10`);
    emitDryRunPrompt(explorePrompt(concepts[0]));
    return;
  }

  // Phase 1 — concurrent exploration.
  console.log(`Exploring ${concepts.length} ${target} concepts concurrently...`);
  await runSessionsConcurrently(
    concepts.map(concept => ({
      label: `explore ${concept.style}`,
      request: {
        agent,
        role: 'implementation' as const,
        prompt: explorePrompt(concept),
        metadata: { target, concept: concept.slug, phase: 'explore', loopMode: 'rigid' },
      },
    })),
  );

  // Phase 2 — screenshot-driven visual iteration, per concept.
  const scores = new Map<string, number>();
  for (const concept of concepts) {
    for (let round = 1; round <= maxRounds; round++) {
      console.log(`Reviewing ${concept.style} (round ${round}/${maxRounds})...`);
      await runSession(`review ${concept.style}`, {
        agent,
        role: 'reviewer',
        prompt: renderWorkflowTemplate('design/review.md', {
          TARGET: target,
          BRIEF: briefText,
          STYLE: concept.style,
          ROUND: String(round),
          THRESHOLD: String(threshold),
          PREVIEW_PATH: path.posix.join(conceptDirOf(concept), conventions.previewEntry),
          OUTPUT_PATH: path.posix.join(conceptDirOf(concept), 'review.json'),
          GUARDRAILS: guardrails,
        }),
        metadata: { target, concept: concept.slug, phase: 'review', round, loopMode: 'rigid' },
      });

      const review = readReview(concept.dir);
      if (!review) {
        console.warn(
          `  !! ${concept.slug}: no readable review.json — stopping iteration for this concept`,
        );
        break;
      }
      scores.set(concept.slug, review.score);
      console.log(`  ${concept.slug}: ${review.score}/${threshold}`);

      if (reviewEndsRefinement(review, threshold)) break;
      if (review.mode === 'static') {
        console.log(`  ${concept.slug}: static review — it does not end refinement`);
      }

      await runSession(`refine ${concept.style}`, {
        agent,
        role: 'implementation',
        prompt: renderWorkflowTemplate('design/refine.md', {
          TARGET: target,
          STYLE: concept.style,
          CONCEPT_DIR: conceptDirOf(concept),
          SCORE: String(review.score),
          THRESHOLD: String(threshold),
          FINDINGS: review.findings.map(finding => `- ${finding}`).join('\n'),
          GUARDRAILS: guardrails,
        }),
        metadata: { target, concept: concept.slug, phase: 'refine', round, loopMode: 'rigid' },
      });
    }

    const finalScore = scores.get(concept.slug);
    if (finalScore !== undefined && finalScore < threshold) {
      console.warn(
        `  !! ${concept.slug} plateaued at ${finalScore}/${threshold} after ${maxRounds} rounds`,
      );
    }
  }

  // Phase 3 — deliver the live previews through the feedback subsystem, so the
  // developer compares the real rendered prototypes in sandboxed iframes.
  console.log('Presenting concepts to the developer...');
  const response = (await sdk.feedback.ask({
    type: 'options',
    question: `Which ${target} concept should we take forward?`,
    contentDir: path.resolve(contentDir),
    options: concepts.map(concept => ({
      id: concept.slug,
      label: `${concept.style}${scores.has(concept.slug) ? ` (${scores.get(concept.slug)}/10)` : ''}`,
      attachments: [{ type: 'url', src: path.posix.join(concept.slug, conventions.previewEntry) }],
    })),
  })) as { selectedOptionId?: string; optionId?: string; response?: string } | undefined;

  const chosenId = response?.selectedOptionId ?? response?.optionId ?? response?.response;
  const chosen = concepts.find(concept => concept.slug === chosenId);
  if (!chosen) {
    console.log(
      `No concept selected (got ${JSON.stringify(chosenId ?? null)}); the previews remain in ${contentDir}/.`,
    );
    return;
  }

  // Phase 4 — production asset generation / substrate migration.
  console.log(`Finalizing "${chosen.style}"...`);
  await runSession(`finalize ${chosen.style}`, {
    agent,
    role: 'implementation',
    prompt: renderWorkflowTemplate('design/finalize.md', {
      TARGET: target,
      BRIEF: briefText,
      STYLE: chosen.style,
      CONCEPT_DIR: conceptDirOf(chosen),
      FINALIZATION: finalization,
    }),
    metadata: { target, concept: chosen.slug, phase: 'finalize', loopMode: 'rigid' },
  });

  await sdk.channels.notify({
    category: 'completion',
    urgency: 'low',
    title: `${target} design ready`,
    body: `The "${chosen.style}" concept was selected and finalized.`,
  });

  console.log(`Done. Winning concept: ${chosen.slug}`);
}

// Auto-run only as a script; importing it for a test must not start a campaign.
if (require.main === module) {
  runLoop('rigid design loop', executeLoop);
}
