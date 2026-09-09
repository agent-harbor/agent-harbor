/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The apply step's guardrails, asserted where they actually stand: ON THE ROUND.
 *
 * `assertNotGutted` and `designVoiceViolations` are unit-tested in
 * `packages/workflow-sdk/tests/guardrails.test.ts`, and a helper that is correct
 * but unwired protects nothing. What is asserted here is the WIRING — that a
 * round runs the floor and the lint over every document its apply touched, that
 * it refuses to check the round's work in when either fires, and that the voice
 * lint's repair budget is spent before it becomes fatal.
 *
 * Three properties, one seam:
 *
 *  - The SNAPSHOT is itself a guardrail. The floor and the lint only run over the
 *    documents the round snapshotted BEFORE the apply, so a finding whose
 *    `LOCATION` does not resolve would be handed to an editing session with no
 *    floor underneath it. The native round reads the same file with
 *    `read_to_string(…)?` and fails, so this pins the routed round to the same
 *    refusal.
 *  - The GUTTING FLOOR runs over EVERY snapshotted document, not the first one.
 *    The dogfood regression it exists for was a chat model returning a two-line
 *    summary that refine wrote over a 2580-line spec and then auto-committed.
 *  - The VOICE LINT drives a BOUNDED repair loop and only then fails the round.
 *    This is a DIFFERENT contract from the one the retired native test asserted:
 *    `test_refine_apply_rejects_history_voice_during_rigid_round` drove its apply
 *    through a query double, so its lint was fatal on the FIRST violation. Both
 *    the shipped Rust apply (`apply_findings_with_agent`) and this engine spend
 *    `MAX_VOICE_REPAIR_PASSES` repair sessions first, so a repaired slip must
 *    PROCEED and only a persistent one may fail the round. Asserting the old
 *    contract here would pin the engine to behaviour neither implementation has.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readCompletedSession } from './session-double.js';

let tmp: string;
/** Sessions the round spawned, by phase — empty when a guard fires first. */
const sessions: string[] = [];
/** Every `ah` invocation the round made, so `spec checkpoint` is observable. */
const ahCalls: string[][] = [];

/** The triaged findings this test's round accepts. */
let acceptedFindings: Array<{ location: string; section: string }> = [];

/** What the apply session does to the working copy, per test. */
let applyEdit: (projectDir: string) => void = () => {};

/** What the voice-repair session does, per test. */
let repairEdit: (projectDir: string) => void = () => {};

const projectDirOf = () => path.join(tmp, 'specs', 'demo');

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    ahCalls.push([...args]);
    // `ah spec checkpoint` answers with the commit it made.
    if (args[1] === 'checkpoint') return 'deadbee\n';
    // `ah spec bundle` writes each resolved bundle and reports the names as JSON.
    const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(
      path.join(outDir, 'full-spec.md'),
      '# File: Architecture.md\n\nThe `retry_budget_policy` bounds `attempt_ceiling`.\n',
    );
    return '["full-spec"]\n';
  },
  askOne: async (prompt: string) => {
    if (prompt.includes('Frame Challenge')) {
      return { provider: 'mock', content: '{ "openChallenges": [] }' };
    }
    return {
      provider: 'mock',
      content: 'The `retry_budget_policy` needs a bound on `attempt_ceiling`.\n',
    };
  },
  // The triage and frame-challenge lenses now declare a shape and read a
  // VALIDATED value rather than parsing prose, so the double answers with the
  // validated document the server would have returned.
  askStructured: async (prompt: string) => {
    if (prompt.includes('Un-primed Triage')) {
      return {
        kind: 'value',
        provider: 'mock',
        value: {
          findings: acceptedFindings.map(finding => ({
            status: 'ACCEPT',
            severity: 'high',
            location: finding.location,
            section: finding.section,
            summary: 'Define retry budgets.',
            instruction: 'Specify bounded retries.',
          })),
        },
      };
    }
    return { kind: 'value', provider: 'mock', value: { openChallenges: [] } };
  },
}));

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    // The durable session read `waitForSession` performs on every exit;
    // `tests/session-double.ts` explains why it must report completion.
    // Called through a wrapper, not passed by reference: `vi.mock` is hoisted
    // above the imports, so touching the binding while the factory object is
    // being built can hit its temporal dead zone.
    readSession: () => readCompletedSession(),
    appendMilestoneEntry: async () => ({}),
    // The editing sessions are where the round's DOCUMENTS change, so the double
    // has to actually write: a guardrail can only be observed over an edit that
    // happened.
    spawnSession: async (request: { metadata?: { phase?: string } }) => {
      const phase = request.metadata?.phase ?? 'unknown';
      sessions.push(phase);
      if (phase === 'apply') applyEdit(projectDirOf());
      if (phase === 'voice-repair') repairEdit(projectDirOf());
      return { id: `session-${sessions.length}` };
    },
    // A spawned session has to be able to COMPLETE here, or "the round edited
    // something" would surface as a missing-mock crash rather than as the
    // assertion it belongs to.
    subscribeEvents: async function* () {
      yield { type: 'turn_complete', final: true };
    },
  },
}));

const { runRefinementRound, MAX_VOICE_REPAIR_PASSES } = await import('../loops/refinement.js');

function context() {
  return {
    projectName: 'demo',
    projectDir: projectDirOf(),
    ledgerPath: path.join(tmp, 'demo.milestones.org'),
    workDir: path.join(tmp, 'work'),
    domain: 'spec' as const,
    guidance: '',
    delivery: 'commit',
    ask: {},
  };
}

const reviewers = [
  { provider: 'alpha', persona: 'security', key: 'alpha:security' },
  { provider: 'beta', persona: 'sre', key: 'beta:sre' },
];

function round() {
  return runRefinementRound(context(), {
    bundleName: 'full-spec',
    roundNumber: 1,
    reviewers,
    consolidate: false,
  });
}

/**
 * Run ONE round and hand back the error it failed with.
 *
 * Deliberately not `expect(round()).rejects` repeated once per assertion: a
 * second round would snapshot the working copy the FIRST one already damaged, so
 * its "before" would be the gutted document and the floor would have nothing
 * left to catch. Every assertion about a failure has to be about the same
 * failure.
 */
async function rejectionOf(): Promise<Error> {
  try {
    await round();
  } catch (error) {
    return error as Error;
  }
  throw new Error('the round resolved, but the guardrail under test should have failed it');
}

/** Whether the round checked its work in. A refused round must not. */
function checkpointed(): boolean {
  return ahCalls.some(call => call[0] === 'spec' && call[1] === 'checkpoint');
}

/** A document long enough that a two-line "summary" trips the gutting floor. */
function largeDocument(title: string): string {
  const body = Array.from(
    { length: 40 },
    (_, index) => `- The \`retry_budget_policy\` bounds \`attempt_ceiling\` at tier ${index}.`,
  ).join('\n');
  return `# ${title}\n\n## Reliability\n\n${body}\n`;
}

function seed(name: string, text: string): string {
  const docPath = path.join(projectDirOf(), name);
  fs.writeFileSync(docPath, text);
  return docPath;
}

beforeEach(() => {
  sessions.length = 0;
  ahCalls.length = 0;
  acceptedFindings = [{ location: 'Nowhere.md', section: 'Reliability' }];
  applyEdit = () => {};
  repairEdit = () => {};
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-apply-'));
  fs.mkdirSync(path.join(tmp, 'specs', 'demo'), { recursive: true });
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('the apply step is never unguarded', () => {
  it('refuses a finding whose LOCATION names no document, before any session starts', async () => {
    await expect(round()).rejects.toThrow(/Nowhere\.md, which does not exist/);

    // The refusal has to come BEFORE the editing session: an unguarded edit that
    // is merely reported afterwards has already destroyed the document.
    expect(sessions).toEqual([]);
  });
});

/**
 * THE dogfood data-loss regression, at round level.
 *
 * In a real run a browser chat model returned a 2-line SUMMARY, which refine
 * wrote over a 2580-line spec (`1 file changed, 2 insertions, 2580 deletions`)
 * and then auto-committed. `assertNotGutted` is the floor; these cases assert
 * that the ROUND stands on it.
 */
describe('the gutting floor holds over the round, not just in the helper', () => {
  it('refuses the round and checks nothing in when an apply guts a document', async () => {
    // TWO documents, and the gutted one is the SECOND. A round that held its
    // snapshot to the floor for only the first document it touched would pass an
    // assertion built on one document while the dogfood regression walked
    // straight through it.
    acceptedFindings = [
      { location: 'Architecture.md', section: 'Reliability' },
      { location: 'Reliability.md', section: 'Retries' },
    ];
    seed('Architecture.md', largeDocument('Architecture'));
    const gutted = seed('Reliability.md', largeDocument('Reliability'));

    applyEdit = projectDir => {
      // A surgical, legitimate edit to the first document…
      const first = path.join(projectDir, 'Architecture.md');
      fs.writeFileSync(
        first,
        fs.readFileSync(first, 'utf8').replace('## Reliability', '## Reliability and retries'),
      );
      // …and the chat model's two-line summary over the second.
      fs.writeFileSync(gutted, '# Reliability\n\nRetries are bounded.\n');
    };

    const error = await rejectionOf();

    expect(error.message).toMatch(/refusing to accept a gutted document/);
    // The floor names the document it refused, so an operator of a multi-document
    // round is not left guessing which one collapsed — and so this case cannot be
    // satisfied by a round that only ever checked the first document.
    expect(error.message).toContain('Reliability.md');

    // The round having ALREADY run the editing session is the point: the floor
    // cannot un-write the file, so the property that matters is that the round
    // refuses to check the collapse in. A gutted spec that was never committed
    // is a working copy an operator can `git checkout`; a committed one is the
    // dogfood bug.
    expect(sessions).toContain('apply');
    expect(checkpointed(), 'a gutted document must never reach the checkpoint').toBe(false);
  });

  it('checks an ordinary in-place edit in — the control', async () => {
    // Without this the case above would also pass against a round that refused
    // every apply, which protects nothing.
    acceptedFindings = [{ location: 'Architecture.md', section: 'Reliability' }];
    const doc = seed('Architecture.md', largeDocument('Architecture'));
    applyEdit = () => {
      fs.writeFileSync(
        doc,
        fs.readFileSync(doc, 'utf8').replace('## Reliability', '## Reliability and retries'),
      );
    };

    const result = await round();

    expect(result.newMustFixCount).toBeGreaterThan(0);
    expect(checkpointed()).toBe(true);
    expect(result.checkpointCommit).toBe('deadbee');
    expect(fs.readFileSync(doc, 'utf8')).toContain('## Reliability and retries');
  });
});

/**
 * The design-as-planned voice lint, at round level — INCLUDING the repair loop.
 *
 * Both halves are asserted, because a round that never repaired and a round that
 * never failed would each satisfy only one of them.
 */
describe('the design-as-planned voice lint fails the round only after its repair budget', () => {
  const SLIP = 'This section was updated to bound retries.';

  function seedAndSlip(): string {
    acceptedFindings = [{ location: 'Architecture.md', section: 'Reliability' }];
    const doc = seed('Architecture.md', largeDocument('Architecture'));
    applyEdit = () => {
      fs.appendFileSync(doc, `\n${SLIP}\n`);
    };
    return doc;
  }

  it('PROCEEDS when a repair pass rephrases the slip', async () => {
    // The half with NO native twin at all: the retired Rust test's apply double
    // made the lint fatal on the first violation, so nothing has ever asserted
    // that a cooperative model's round survives its own changelog slip.
    const doc = seedAndSlip();
    repairEdit = () => {
      fs.writeFileSync(doc, fs.readFileSync(doc, 'utf8').replace(SLIP, 'Retries are bounded.'));
    };

    const result = await round();

    // One repair was enough, so the round survives and its work is checked in.
    expect(sessions.filter(phase => phase === 'voice-repair')).toHaveLength(1);
    expect(result.newMustFixCount).toBeGreaterThan(0);
    expect(checkpointed(), 'a repaired round is a complete round').toBe(true);
    expect(fs.readFileSync(doc, 'utf8')).not.toContain(SLIP);
  });

  it('FAILS the round, and checks nothing in, when the slip survives the budget', async () => {
    seedAndSlip();
    repairEdit = () => {}; // an uncooperative model: the slip stays.

    const error = await rejectionOf();

    expect(error.message).toMatch(
      new RegExp(`persisted after ${MAX_VOICE_REPAIR_PASSES} repair pass\\(es\\)`),
    );
    // The error names the banned marker and the line carrying it, so whoever has
    // to finish the repair by hand has something to act on.
    expect(error.message).toContain('"was updated"');
    expect(error.message).toContain(SLIP);

    // The budget is SPENT, not skipped. A round that failed on the first
    // violation would also throw this shape of error, and would be the retired
    // native contract rather than the one that ships.
    expect(sessions.filter(phase => phase === 'voice-repair')).toHaveLength(
      MAX_VOICE_REPAIR_PASSES,
    );
    expect(checkpointed(), 'a round that failed its lint must not be committed').toBe(false);
  });
});
