/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `ah plan` generation pipeline, driven end to end against a scripted
 * provider. These carry over the coverage of the Rust mocked-provider tests
 * (`run_plan_with_mock_response`, `test_plan_parallel_tracks_with_mock_provider`,
 * `test_plan_fix_format_*`, `test_plan_gate_*`) now that the pipeline lives here.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { executeLoop } from '../loops/rigid/plan.js';
import type { LoopDeps, ProviderResult } from '../loops/ask.js';

const AH_LIB = path.resolve(__dirname, '..');

/** A well-formed milestone file a provider might return. */
function milestoneFile(title: string, milestones: string[]): string {
  return [
    `#+TITLE: ${title}`,
    '',
    '* Document',
    '  :PROPERTIES:',
    '  :current_milestone: M0',
    '  :END:',
    '',
    '* Milestones',
    '',
    ...milestones.flatMap(id => [
      `** ${id}: ${id} work`,
      '   :PROPERTIES:',
      '   :status: planned',
      '   :END:',
      '',
      '*** Deliverables',
      '    - [ ] something',
      '',
      '*** Verification',
      '    - test_name: t',
      '      status: pending',
      '',
    ]),
  ].join('\n');
}

/** A provider that answers every prompt with the same content. */
function scripted(content: string | ((prompt: string) => string)): {
  deps: LoopDeps;
  prompts: string[];
} {
  const prompts: string[] = [];
  const deps: LoopDeps = {
    ask: async (prompt: string): Promise<ProviderResult[]> => {
      prompts.push(prompt);
      return [
        {
          provider: 'mock',
          content: typeof content === 'function' ? content(prompt) : content,
          model: 'mock-1',
          duration_ms: 1,
          error: null,
        },
      ];
    },
    runAh: async () => '',
  };
  return { deps, prompts };
}

let tmp: string;
let cwd: string;

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-plan-test-'));
  cwd = process.cwd();
  process.chdir(tmp);
  process.env.AH_LIB_DIR = AH_LIB;
  delete process.env.AH_LIB_OVERLAY_DIR;
});

afterEach(() => {
  process.chdir(cwd);
  fs.rmSync(tmp, { recursive: true, force: true });
  vi.restoreAllMocks();
});

describe('single-file generation', () => {
  it('writes the plan the provider returned to the inferred path', async () => {
    const { deps, prompts } = scripted(milestoneFile('Sharding', ['M0', 'M1']));

    await executeLoop(deps, ['--directory=specs/Public', 'Add per-tenant sharding']);

    const target = path.join(tmp, 'specs/Public/per-tenant-sharding.milestones.org');
    expect(fs.existsSync(target)).toBe(true);
    expect(fs.readFileSync(target, 'utf8')).toContain('** M0: M0 work');

    // The prompt is the ah-lib template with the goal and count substituted.
    expect(prompts).toHaveLength(1);
    expect(prompts[0]).toContain('Add per-tenant sharding');
    expect(prompts[0]).not.toContain('{{');
  });

  // M4 asked for "integration test with sample feature catalog", and the
  // M24 audit found `--from-features` appearing only in the phase-GATE tests —
  // never in a generation test proving the catalog reaches the prompt. A
  // planner that silently ignored its catalog would pass every case there was.
  it('carries a sample feature catalog into the planning prompt', async () => {
    const features = path.join(tmp, 'catalog');
    fs.mkdirSync(features, { recursive: true });
    fs.writeFileSync(
      path.join(features, 'user-auth.org'),
      [
        '#+TITLE: User authentication',
        '',
        '* Feature',
        '  :PROPERTIES:',
        '  :status: proposed',
        '  :origin: developer',
        '  :priority: P0',
        '  :complexity: medium',
        '  :depends_on: local-storage',
        '  :END:',
        '',
        'Sign-in with email and password.',
        '',
        '* Acceptance Criteria',
        '',
        '- [ ] A wrong password is refused without saying which half was wrong',
      ].join('\n'),
      'utf8',
    );

    const { deps, prompts } = scripted(milestoneFile('Auth', ['M0']));
    await executeLoop(deps, [
      '--output=plan.milestones.org',
      `--from-features=${features}`,
      'Build a note app',
    ]);

    expect(prompts).toHaveLength(1);
    const prompt = prompts[0]!;
    // The catalog's own text — not merely its directory name.
    expect(prompt).toContain('User authentication');
    // The two properties the ordering rules are stated over. If these did not
    // reach the prompt, "respects priorities" and "respects dependencies"
    // would be instructions about data the planner cannot see.
    expect(prompt).toContain(':priority: P0');
    expect(prompt).toContain(':depends_on: local-storage');
    // The acceptance criterion, which deliverables are required to carry.
    expect(prompt).toContain('A wrong password is refused');
    // And the rule that tells the planner what to do with it.
    expect(prompt).toContain('Deliverables must trace back to the catalog');
    expect(prompt).not.toContain('{{');
  });

  it('strips a code fence the model wrapped the org file in', async () => {
    const { deps } = scripted('```org\n' + milestoneFile('Fenced', ['M0']) + '\n```');
    await executeLoop(deps, ['--output=plan.milestones.org', 'goal']);
    const written = fs.readFileSync(path.join(tmp, 'plan.milestones.org'), 'utf8');
    expect(written.startsWith('#+TITLE:')).toBe(true);
    expect(written).not.toContain('```');
  });

  it('writes a structurally incomplete plan but warns about it', async () => {
    // Discarding a long generation run over a missing heading costs more than
    // writing something a human can repair.
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const { deps } = scripted('#+TITLE: Thin\n\nnothing else');

    await executeLoop(deps, ['--output=plan.milestones.org', 'goal']);

    expect(fs.existsSync(path.join(tmp, 'plan.milestones.org'))).toBe(true);
    expect(warn.mock.calls.flat().join('\n')).toContain('Missing * Milestones section');
  });

  it('fails loudly when every provider failed', async () => {
    const deps: LoopDeps = {
      ask: async () => [{ provider: 'mock', content: '', error: 'quota exceeded' }],
      runAh: async () => '',
    };
    await expect(executeLoop(deps, ['--output=p.org', 'goal'])).rejects.toThrow(/quota exceeded/);
  });

  it('runs the feasibility review only when asked', async () => {
    const { deps, prompts } = scripted(milestoneFile('Reviewed', ['M0']));
    await executeLoop(deps, ['--output=plan.milestones.org', '--review', 'goal']);

    expect(prompts).toHaveLength(2);
    // The review sits beside the plan, replacing only the `.org` extension.
    expect(fs.existsSync(path.join(tmp, 'plan.milestones.review.md'))).toBe(true);

    const { deps: quiet, prompts: quietPrompts } = scripted(milestoneFile('Quiet', ['M0']));
    await executeLoop(quiet, ['--output=q.milestones.org', 'goal']);
    expect(quietPrompts).toHaveLength(1);
  });
});

describe('output path resolution', () => {
  it('side-steps an existing plan rather than overwriting it', async () => {
    fs.mkdirSync(path.join(tmp, 'specs/Public'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'specs/Public/sharding.milestones.org'), 'ORIGINAL');

    const { deps } = scripted(milestoneFile('Second', ['M0']));
    await executeLoop(deps, ['--directory=specs/Public', 'Add sharding']);

    expect(fs.readFileSync(path.join(tmp, 'specs/Public/sharding.milestones.org'), 'utf8')).toBe(
      'ORIGINAL',
    );
    expect(fs.existsSync(path.join(tmp, 'specs/Public/sharding-2.milestones.org'))).toBe(true);
  });

  it('backs the old plan up under --force', async () => {
    fs.mkdirSync(path.join(tmp, 'specs/Public'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'specs/Public/sharding.milestones.org'), 'ORIGINAL');

    const { deps } = scripted(milestoneFile('Replacement', ['M0']));
    await executeLoop(deps, ['--directory=specs/Public', '--force', 'Add sharding']);

    expect(
      fs.readFileSync(path.join(tmp, 'specs/Public/sharding.milestones.org.bak'), 'utf8'),
    ).toBe('ORIGINAL');
    expect(
      fs.readFileSync(path.join(tmp, 'specs/Public/sharding.milestones.org'), 'utf8'),
    ).toContain('#+TITLE: Replacement');
  });
});

describe('--parallel-tracks', () => {
  it('writes one plan per track plus a coordination master', async () => {
    const { deps, prompts } = scripted(prompt => {
      const track = /Focus on the (\w+) track/.exec(prompt)?.[1] ?? 'unknown';
      return milestoneFile(`${track} plan`, ['M0']);
    });

    await executeLoop(deps, [
      '--output=specs/plan.milestones.org',
      '--parallel-tracks',
      '--tracks=backend',
      '--tracks=frontend',
      'goal',
    ]);

    expect(prompts).toHaveLength(2);
    for (const track of ['backend', 'frontend']) {
      const file = path.join(tmp, 'specs', `${track}.milestones.org`);
      expect(fs.existsSync(file), `${track} plan`).toBe(true);
      expect(fs.readFileSync(file, 'utf8')).toContain(`#+TITLE: ${track} plan`);
    }

    const master = fs.readFileSync(path.join(tmp, 'specs/master.milestones.org'), 'utf8');
    expect(master).toContain('** Backend Track');
    expect(master).toContain('** Frontend Track');
    expect(master).toContain('2 tracks');
  });

  it('keeps the tracks that succeeded when one fails', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    let call = 0;
    const deps: LoopDeps = {
      ask: async () => {
        call++;
        return call === 1
          ? [{ provider: 'mock', content: '', error: 'timed out' }]
          : [{ provider: 'mock', content: milestoneFile('ok', ['M0']), error: null }];
      },
      runAh: async () => '',
    };

    await executeLoop(deps, [
      '--output=specs/plan.milestones.org',
      '--parallel-tracks',
      '--tracks=backend',
      '--tracks=frontend',
      'goal',
    ]);

    expect(fs.existsSync(path.join(tmp, 'specs/backend.milestones.org'))).toBe(false);
    expect(fs.existsSync(path.join(tmp, 'specs/frontend.milestones.org'))).toBe(true);
    // A master naming only the tracks that exist is still useful; one naming a
    // file that was never written is not.
    const master = fs.readFileSync(path.join(tmp, 'specs/master.milestones.org'), 'utf8');
    expect(master).toContain('** Frontend Track');
    expect(master).not.toContain('** Backend Track');
  });

  it('fails when every track failed', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const deps: LoopDeps = {
      ask: async () => [{ provider: 'mock', content: '', error: 'down' }],
      runAh: async () => '',
    };
    await expect(
      executeLoop(deps, ['--output=specs/p.org', '--parallel-tracks', '--tracks=backend', 'g']),
    ).rejects.toThrow(/All tracks failed/);
  });
});

describe('--fix-format', () => {
  it('rewrites the file in place when the milestone count is preserved', async () => {
    const original = milestoneFile('Original', ['M0', 'M1']);
    const target = path.join(tmp, 'plan.milestones.org');
    fs.writeFileSync(target, original);

    const cleaned = original.replace('#+TITLE: Original', '#+TITLE: Original (tidied)');
    const { deps } = scripted(cleaned);

    await executeLoop(deps, ['--fix-format=plan.milestones.org']);

    expect(fs.readFileSync(target, 'utf8')).toContain('#+TITLE: Original (tidied)');
    expect(fs.existsSync(path.join(tmp, 'plan.milestones.cleaned.org'))).toBe(false);
  });

  it('parks the result instead of overwriting when a milestone was lost', async () => {
    // Losing a milestone means the "formatting only" contract was broken, and
    // overwriting would destroy work no other copy holds.
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const original = milestoneFile('Original', ['M0', 'M1', 'M2']);
    const target = path.join(tmp, 'plan.milestones.org');
    fs.writeFileSync(target, original);

    const { deps } = scripted(milestoneFile('Truncated', ['M0']));
    await executeLoop(deps, ['--fix-format=plan.milestones.org']);

    expect(fs.readFileSync(target, 'utf8')).toBe(original);
    expect(fs.existsSync(path.join(tmp, 'plan.milestones.cleaned.org'))).toBe(true);
    expect(warn.mock.calls.flat().join('\n')).toContain('changed milestone count');
  });

  it('refuses a file that does not exist', async () => {
    const { deps } = scripted('irrelevant');
    await expect(executeLoop(deps, ['--fix-format=nope.org'])).rejects.toThrow(/not found/);
  });
});

describe('the build-from-scratch phase gate', () => {
  /** A ledger whose single subsystem has or has not converged. */
  function writeLedger(dir: string, project: string, converged: boolean): void {
    // A converged history is a PRODUCTIVE round followed by clean re-reviews,
    // never clean rounds alone: `Spec-Writing.md` clause 5 refuses a campaign
    // that never found anything, so a fixture of clean-only rounds would be a
    // fixture the gate rejects — and this helper's `converged: true` leg would
    // silently start meaning "unconverged".
    const rounds = converged
      ? [
          `**** Round 1
     :PROPERTIES:
     :reviewers: chatgpt:security, gemini:sre
     :new_must_fix_count: 3
     :contradictions_introduced: 0
     :frame_challenge_open_count: 0
     :rounds_since_new_must_fix: 0
     :consolidation_passes: 0
     :convergence_verdict: pending
     :END:
`,
          ...[2, 3].map(
            n => `**** Round ${n}
     :PROPERTIES:
     :reviewers: chatgpt:security, gemini:sre
     :new_must_fix_count: 0
     :contradictions_introduced: 0
     :frame_challenge_open_count: 0
     :rounds_since_new_must_fix: ${n - 1}
     :consolidation_passes: 1
     :convergence_verdict: pending
     :END:
`,
          ),
        ]
      : [
          `**** Round 1
     :PROPERTIES:
     :reviewers: chatgpt:security, gemini:sre
     :new_must_fix_count: 4
     :contradictions_introduced: 0
     :frame_challenge_open_count: 0
     :rounds_since_new_must_fix: 0
     :consolidation_passes: 0
     :convergence_verdict: pending
     :END:
`,
        ];
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, `${project}.milestones.org`),
      `#+TITLE: Ledger\n\n* Milestones\n\n** M1: sub\n   :PROPERTIES:\n   :status: in_progress\n   :subsystem: sub\n   :END:\n\n${rounds.join('\n')}`,
    );
  }

  it('refuses to plan from an unconverged spec suite', async () => {
    fs.mkdirSync(path.join(tmp, 'specs/myproj'), { recursive: true });
    writeLedger(path.join(tmp, 'specs/.spec-refinement'), 'myproj', false);

    const { deps } = scripted(milestoneFile('X', ['M0']));
    await expect(
      executeLoop(deps, ['--from-spec=specs/myproj', '--output=p.org', 'goal']),
    ).rejects.toThrow(/has not passed its convergence gate/);
  });

  it('refuses to plan from an incomplete feature catalog', async () => {
    fs.mkdirSync(path.join(tmp, 'specs/features'), { recursive: true });
    writeLedger(path.join(tmp, 'specs/.feature-discovery'), 'features', false);

    const { deps } = scripted(milestoneFile('X', ['M0']));
    await expect(
      executeLoop(deps, ['--from-features=specs/features', '--output=p.org', 'goal']),
    ).rejects.toThrow(/has not passed its completeness gate/);
  });

  it('downgrades the refusal to a warning under --skip-gate', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    fs.mkdirSync(path.join(tmp, 'specs/myproj'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'specs/myproj/Spec.md'), '# spec');
    writeLedger(path.join(tmp, 'specs/.spec-refinement'), 'myproj', false);

    const { deps } = scripted(milestoneFile('X', ['M0']));
    await executeLoop(deps, ['--from-spec=specs/myproj', '--skip-gate', '--output=p.org', 'goal']);

    expect(warn.mock.calls.flat().join('\n')).toContain('phase gate not met');
    expect(fs.existsSync(path.join(tmp, 'p.org'))).toBe(true);
  });

  it('lets a converged suite through', async () => {
    fs.mkdirSync(path.join(tmp, 'specs/myproj'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'specs/myproj/Spec.md'), '# spec');
    writeLedger(path.join(tmp, 'specs/.spec-refinement'), 'myproj', true);

    const { deps } = scripted(milestoneFile('X', ['M0']));
    await executeLoop(deps, ['--from-spec=specs/myproj', '--output=p.org', 'goal']);
    expect(fs.existsSync(path.join(tmp, 'p.org'))).toBe(true);
  });

  it('does not gate a directory that never ran a refinement campaign', async () => {
    fs.mkdirSync(path.join(tmp, 'specs/manual'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'specs/manual/Spec.md'), '# hand-written');

    const { deps } = scripted(milestoneFile('X', ['M0']));
    await executeLoop(deps, ['--from-spec=specs/manual', '--output=p.org', 'goal']);
    expect(fs.existsSync(path.join(tmp, 'p.org'))).toBe(true);
  });

  it('fails closed on an unreadable ledger', async () => {
    // The gate exists to stop a phase starting on unfinished inputs, so an
    // unparseable ledger must refuse rather than wave the run through.
    fs.mkdirSync(path.join(tmp, 'specs/myproj'), { recursive: true });
    fs.mkdirSync(path.join(tmp, 'specs/.spec-refinement'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'specs/.spec-refinement/myproj.milestones.org'), 'garbage');

    const { deps } = scripted(milestoneFile('X', ['M0']));
    await expect(
      executeLoop(deps, ['--from-spec=specs/myproj', '--output=p.org', 'goal']),
    ).rejects.toThrow(/convergence gate/);
  });
});
