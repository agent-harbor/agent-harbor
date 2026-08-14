/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `ah spec new` and `ah research` pipelines against a scripted provider.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { executeLoop as runSpec } from '../loops/rigid/spec-new.js';
import { executeLoop as runResearch } from '../loops/rigid/research.js';
import type { LoopDeps, ProviderResult } from '../loops/ask.js';

const AH_LIB = path.resolve(__dirname, '..');

function scripted(content: string | ((prompt: string) => string)): {
  deps: LoopDeps;
  prompts: string[];
  ahCalls: string[][];
} {
  const prompts: string[] = [];
  const ahCalls: string[][] = [];
  const deps: LoopDeps = {
    ask: async (prompt: string): Promise<ProviderResult[]> => {
      prompts.push(prompt);
      return [
        {
          provider: 'mock',
          content: typeof content === 'function' ? content(prompt) : content,
          error: null,
        },
      ];
    },
    runAh: async (args: string[]) => {
      ahCalls.push(args);
      return 'BUNDLE CONTENT';
    },
  };
  return { deps, prompts, ahCalls };
}

let tmp: string;
let cwd: string;

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-gen-test-'));
  cwd = process.cwd();
  process.chdir(tmp);
  process.env.AH_LIB_DIR = AH_LIB;
  delete process.env.AH_LIB_OVERLAY_DIR;
  vi.spyOn(console, 'log').mockImplementation(() => {});
});

afterEach(() => {
  process.chdir(cwd);
  fs.rmSync(tmp, { recursive: true, force: true });
  vi.restoreAllMocks();
});

describe('ah spec new --quick', () => {
  it('writes Spec.md and the Tier-1 document, and stops there', async () => {
    const { deps, prompts } = scripted('# Spec\n\nthe suite');
    await runSpec(deps, ['--project-name=demo', 'Build a note app']);

    expect(fs.existsSync(path.join(tmp, 'specs/demo/Spec.md'))).toBe(true);
    expect(fs.existsSync(path.join(tmp, 'specs/demo/Authoritative-Requirements.md'))).toBe(true);
    // Quick "skips refinement entirely" — one document, no index, no handoff.
    expect(prompts).toHaveLength(1);
    expect(fs.existsSync(path.join(tmp, 'specs/demo/Spec-Index.md'))).toBe(false);
  });

  it('derives the project directory from the description', async () => {
    const { deps } = scripted('# Spec');
    await runSpec(deps, ['Build me a task management tool']);
    expect(fs.existsSync(path.join(tmp, 'specs/task-management-tool/Spec.md'))).toBe(true);
  });

  it('seeds the Tier-1 document from a feature catalog', async () => {
    fs.mkdirSync(path.join(tmp, 'features'), { recursive: true });
    fs.writeFileSync(
      path.join(tmp, 'features/sync.org'),
      '#+TITLE: Offline sync\n* Feature\n:PROPERTIES:\n:origin: developer\n:END:\nSyncs later.\n',
    );
    fs.writeFileSync(
      path.join(tmp, 'features/audit.org'),
      '#+TITLE: Audit log\n* Feature\n:PROPERTIES:\n:origin: agent\n:authoritative_proposal: true\n:END:\nWho did what.\n',
    );

    const { deps } = scripted('# Spec');
    await runSpec(deps, ['--project-name=demo', '--from-features=features', 'Build a note app']);

    const ar = fs.readFileSync(path.join(tmp, 'specs/demo/Authoritative-Requirements.md'), 'utf8');
    expect(ar).toContain('> Build a note app');
    expect(ar).toContain('Offline sync');
    expect(ar).toContain(':origin: developer');
    // The agent proposal is listed, but NOT as binding.
    expect(ar).toContain('pending developer confirmation');
    expect(ar).toContain('Audit log');
  });

  it('requires a description', async () => {
    const { deps } = scripted('# Spec');
    await expect(runSpec(deps, [])).rejects.toThrow(/No project description/);
  });
});

describe('ah spec new --deep', () => {
  it('writes the document set and the index, and announces refinement', async () => {
    const log = vi.spyOn(console, 'log');
    const { deps, prompts } = scripted(prompt => (prompt.includes('API') ? '# API' : '# Document'));

    await runSpec(deps, ['--deep', '--project-name=demo', 'Build a note app']);

    for (const file of ['PRD.md', 'Architecture.md', 'API.md', 'Spec-Index.md']) {
      expect(fs.existsSync(path.join(tmp, 'specs/demo', file)), file).toBe(true);
    }
    expect(prompts).toHaveLength(3);

    const index = fs.readFileSync(path.join(tmp, 'specs/demo/Spec-Index.md'), 'utf8');
    expect(index).toContain('[PRD.md](PRD.md)');
    expect(index).toContain('Product Requirements Document');

    // Deep announces the refinement phase rather than nesting it. Generation
    // runs daemon-free because `ah ask` reaches providers directly; a campaign
    // that orchestrates sub-sessions needs a daemon, so nesting it made
    // generation block for two minutes on something it never uses. `ah spec
    // new --deep` therefore invokes refinement as a second step.
    const printed = log.mock.calls.flat().join('\n');
    expect(printed).toContain('refinement campaign runs next');
    expect(printed).not.toContain('@run-script');
  });
});

describe('ah research', () => {
  const CATALOG = `[
    {"name":"Offline sync","description":"Syncs later.","priority":"P0","origin":"developer"},
    {"name":"Audit log","description":"Who did what.","priority":"P2","origin":"agent","authoritative_proposal":true}
  ]`;

  it('writes a feature file each, the index, and the Tier-1 document', async () => {
    const { deps } = scripted(CATALOG);
    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);

    expect(fs.existsSync(path.join(tmp, 'specs/features/offline-sync.org'))).toBe(true);
    expect(fs.existsSync(path.join(tmp, 'specs/features/audit-log.org'))).toBe(true);
    expect(fs.existsSync(path.join(tmp, 'specs/features/Feature-Index.org'))).toBe(true);
    // The Tier-1 document goes to the spec ROOT, beside `features/`.
    expect(fs.existsSync(path.join(tmp, 'specs/Authoritative-Requirements.md'))).toBe(true);

    const sync = fs.readFileSync(path.join(tmp, 'specs/features/offline-sync.org'), 'utf8');
    expect(sync).toContain(':origin: developer');
    expect(sync).not.toContain(':authoritative_proposal:');

    const audit = fs.readFileSync(path.join(tmp, 'specs/features/audit-log.org'), 'utf8');
    expect(audit).toContain(':authoritative_proposal: true');
  });

  it('expands across passes and halts once a pass finds nothing new', async () => {
    let call = 0;
    const deps: LoopDeps = {
      ask: async () => {
        call++;
        return [
          {
            provider: 'mock',
            error: null,
            content: call === 1 ? CATALOG : '[{"name":"Offline sync"}]',
          },
        ];
      },
      runAh: async () => '',
    };

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=5', 'A note app']);

    // Pass 2 restated a known feature, so the loop stopped rather than
    // burning the remaining three passes.
    expect(call).toBe(2);
  });

  it('runs every requested pass under --no-auto-halt', async () => {
    let call = 0;
    const deps: LoopDeps = {
      ask: async () => {
        call++;
        return [{ provider: 'mock', error: null, content: CATALOG }];
      },
      runAh: async () => '',
    };

    await runResearch(deps, [
      '--output-dir=specs/features',
      '--iterations=3',
      '--no-auto-halt',
      'A note app',
    ]);
    expect(call).toBe(3);
  });

  it('keeps the catalog when a later pass fails', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    let call = 0;
    const deps: LoopDeps = {
      ask: async () => {
        call++;
        return call === 1
          ? [{ provider: 'mock', error: null, content: CATALOG }]
          : [{ provider: 'mock', content: '', error: 'timed out' }];
      },
      runAh: async () => '',
    };

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=3', 'A note app']);
    expect(fs.existsSync(path.join(tmp, 'specs/features/offline-sync.org'))).toBe(true);
  });

  it('fails when the bootstrap pass fails, because there is nothing to keep', async () => {
    const deps: LoopDeps = {
      ask: async () => [{ provider: 'mock', content: '', error: 'down' }],
      runAh: async () => '',
    };
    await expect(runResearch(deps, ['--output-dir=specs/features', 'A note app'])).rejects.toThrow(
      /down/,
    );
  });

  it('prepends --attach-bundle context through ah bundle', async () => {
    const { deps, prompts, ahCalls } = scripted(CATALOG);
    await runResearch(deps, [
      '--output-dir=specs/features',
      '--iterations=1',
      '--attach-bundle=agentfs',
      'A note app',
    ]);

    expect(ahCalls).toContainEqual(['bundle', 'agentfs', '--stdout']);
    expect(prompts[0]).toContain('BUNDLE CONTENT');
  });
});
