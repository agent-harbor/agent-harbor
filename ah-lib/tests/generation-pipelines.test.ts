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

// M31. These used to be `'# Spec'` and `'# Document'` — three and two words
// respectively — and the pipeline wrote them to disk as the project's
// specification. They are now documents, because `validateGeneratedSpec`
// refuses an answer that is not one: a provider refusal, a truncated stream and
// a two-word stub all look the same on disk, and until M31 all three landed
// under the name the suite index and every refinement round refer to.
//
// Each fixture covers the sections its own template asks for, which is what
// makes these tests about the pipeline rather than about the validator's mood.
const SPEC_ANSWER = `# Note App Specification

## Requirements

- Notes have a title, a body and a last-edited timestamp.
- Notes sync between devices, and edits made offline reconcile on reconnect.

## Architecture

A local-first client over an append-only operation log, with a server that
merges logs and fans changes back out to the other devices.

## API

- \`GET /notes\` lists notes.
- \`POST /notes\` creates one.
`;

const PRD_ANSWER = `# Note App PRD

## Overview

A note-taking application for people who work across several devices and
cannot rely on being online.

## Requirements

- Capture a note in under two seconds from a cold start.
- Never lose an edit made while offline.
`;

const ARCHITECTURE_ANSWER = `# Note App Architecture

## Overview

A local-first client and a merge server, connected by an append-only
operation log that either side can replay.

## Components

- Editor — renders and edits a note.
- Sync engine — batches operations and reconciles on reconnect.
- Merge server — orders operations and fans them back out.
`;

const API_ANSWER = `# Note App API

## Overview

A small JSON API over HTTPS. Every endpoint is authenticated and every
mutation is expressed as an operation on the log.

## Endpoints

- \`GET /notes\` lists notes.
- \`POST /notes\` creates one.
- \`POST /sync\` exchanges operation logs.
`;

/** The deep suite's three documents, routed by each template's own marker. */
function deepAnswer(prompt: string): string {
  if (prompt.includes('senior API designer')) return API_ANSWER;
  if (prompt.includes('senior systems architect')) return ARCHITECTURE_ANSWER;
  return PRD_ANSWER;
}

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
    const { deps, prompts } = scripted(SPEC_ANSWER);
    await runSpec(deps, ['--project-name=demo', 'Build a note app']);

    expect(fs.existsSync(path.join(tmp, 'specs/Public/demo/Spec.md'))).toBe(true);
    expect(fs.existsSync(path.join(tmp, 'specs/Public/demo/Authoritative-Requirements.md'))).toBe(
      true,
    );
    // Quick "skips refinement entirely" — one document, no index, no handoff.
    expect(prompts).toHaveLength(1);
    expect(fs.existsSync(path.join(tmp, 'specs/Public/demo/Spec-Index.md'))).toBe(false);
  });

  it('derives the project directory from the description', async () => {
    const { deps } = scripted(SPEC_ANSWER);
    await runSpec(deps, ['Build me a task management tool']);
    expect(fs.existsSync(path.join(tmp, 'specs/Public/task-management-tool/Spec.md'))).toBe(true);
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

    const { deps } = scripted(SPEC_ANSWER);
    await runSpec(deps, ['--project-name=demo', '--from-features=features', 'Build a note app']);

    const ar = fs.readFileSync(
      path.join(tmp, 'specs/Public/demo/Authoritative-Requirements.md'),
      'utf8',
    );
    expect(ar).toContain('> Build a note app');
    expect(ar).toContain('Offline sync');
    expect(ar).toContain(':origin: developer');
    // The agent proposal is listed, but NOT as binding.
    expect(ar).toContain('pending developer confirmation');
    expect(ar).toContain('Audit log');
  });

  it('requires a description', async () => {
    const { deps } = scripted(SPEC_ANSWER);
    await expect(runSpec(deps, [])).rejects.toThrow(/No project description/);
  });
});

describe('ah spec new --deep', () => {
  it('writes the document set and the index, and announces refinement', async () => {
    const log = vi.spyOn(console, 'log');
    const { deps, prompts } = scripted(deepAnswer);

    await runSpec(deps, ['--deep', '--project-name=demo', '--agent=claude', 'Build a note app']);

    for (const file of ['PRD.md', 'Architecture.md', 'API.md', 'Spec-Index.md']) {
      expect(fs.existsSync(path.join(tmp, 'specs/Public/demo', file)), file).toBe(true);
    }
    expect(prompts).toHaveLength(3);

    const index = fs.readFileSync(path.join(tmp, 'specs/Public/demo/Spec-Index.md'), 'utf8');
    expect(index).toContain('[PRD.md](PRD.md)');
    expect(index).toContain('Product Requirements Document');

    // The index must list the WHOLE suite. It used to list only the generated
    // documents and omit `Authoritative-Requirements.md` — the binding half,
    // written to the same directory, and the document a reader is most likely
    // to be looking for. The loop's own completion line counted it
    // (`written.length + 1`) while the index did not, which is the
    // disagreement the M24 audit found.
    expect(index).toContain('[Authoritative-Requirements.md](Authoritative-Requirements.md)');
    for (const file of fs.readdirSync(path.join(tmp, 'specs/Public/demo'))) {
      if (file === 'Spec-Index.md') continue;
      expect(index, `${file} is in the suite and must be in its index`).toContain(
        `[${file}](${file})`,
      );
    }

    // What makes deep "deep" is the handoff into refinement, and the loop —
    // not the Rust front-end — emits it, so the campaign is addressed at the
    // project name THIS run derived rather than one re-derived by a caller.
    const printed = log.mock.calls.flat().join('\n');
    expect(printed).toContain('@run-script ah-lib/dist/loops/agentic/spec-refine.js');
    expect(printed).toContain('--project-name=demo');
    expect(printed).toContain('--until-converged');
  });

  it('hands the campaign the project name it derived, not the raw description', async () => {
    const log = vi.spyOn(console, 'log');
    const { deps } = scripted(deepAnswer);

    await runSpec(deps, [
      '--deep',
      '--output-dir=out',
      '--agent=claude',
      'Build me a task management tool',
    ]);

    const printed = log.mock.calls.flat().join('\n');
    expect(printed).toContain('--project-name=task-management-tool');
    expect(printed).toContain('--output-dir=out');
  });

  // M14: an agent named on the invocation must reach the campaign the handoff
  // starts, not just the run that emits it.
  //
  // The `spec` workflow router forwards `--agent` for every action, so `ah exec
  // spec new --deep --agent codex` arrives here with a name — and the handoff
  // dropped it, leaving `agentic/spec-refine.js` to fall back to its own
  // `claude` default and supervise the whole refinement campaign with an agent
  // the operator did not ask for. Same shape as `agentic/design.ts` and the
  // fixed refinement loops: named in the invocation, absent from the request.
  it('forwards the campaign agent to the refinement handoff', async () => {
    const log = vi.spyOn(console, 'log');
    const { deps } = scripted(deepAnswer);

    await runSpec(deps, ['--deep', '--project-name=demo', '--agent=codex', 'Build a note app']);

    const printed = log.mock.calls.flat().join('\n');
    expect(printed).toContain('@run-script ah-lib/dist/loops/agentic/spec-refine.js');
    expect(printed).toContain('--agent=codex');
  });

  // M22. M14 added the forwarding above and stopped there, so the case that
  // named NO agent kept the behaviour the forwarding existed to remove: the
  // flag was omitted, and `agentic/spec-refine.ts` answered the omission with
  // its own hardcoded `claude`. The loop-mode matrix ran exactly that shape —
  // `--only-agents --include <agent>` and no `--agent` — and four of its five
  // cases generated their suite as the named agent and refined it as Claude.
  //
  // These three tests are the resolution's whole contract, and each FAILS
  // against the pre-M22 loop: the first two because the old loop emitted no
  // `--agent=` at all, the third because the old loop happily handed off
  // without one.
  it('reads the campaign agent from a single --only-agents --include', async () => {
    const log = vi.spyOn(console, 'log');
    const { deps } = scripted(deepAnswer);

    await runSpec(deps, [
      '--deep',
      '--project-name=demo',
      '--only-agents',
      '--include=codex',
      'Build a note app',
    ]);

    const printed = log.mock.calls.flat().join('\n');
    // Under `--only-agents` the include list IS the set of agents the run may
    // use, so a list of one names the campaign's agent. Handing the campaign a
    // different one would send traffic to an agent the invocation excluded.
    expect(printed).toContain('--agent=codex');
    // …and it SAYS so. A campaign that resolved the right agent silently is the
    // same run with the evidence removed.
    expect(printed).toContain('Refinement campaign agent: codex');
  });

  it('prefers an explicit --agent over the include list', async () => {
    const log = vi.spyOn(console, 'log');
    const { deps } = scripted(deepAnswer);

    await runSpec(deps, [
      '--deep',
      '--project-name=demo',
      '--only-agents',
      '--include=codex',
      '--agent=gemini',
      'Build a note app',
    ]);

    const printed = log.mock.calls.flat().join('\n');
    expect(printed).toContain('--agent=gemini');
    expect(printed).not.toContain('--agent=codex');
  });

  it('refuses a deep run whose campaign agent nothing named', async () => {
    const { deps, prompts } = scripted(deepAnswer);

    await expect(
      runSpec(deps, ['--deep', '--project-name=demo', 'Build a note app']),
    ).rejects.toThrow(/runs as an agent this invocation never named/);

    // Refused BEFORE generation, not after it. A campaign that cannot start
    // should cost one line, not three document-generating fan-outs first.
    expect(prompts).toHaveLength(0);
    expect(fs.existsSync(path.join(tmp, 'specs/Public/demo/PRD.md'))).toBe(false);
  });

  // An ambiguous roster is not a name. Two agents under `--only-agents` say
  // "use either of these for the asks"; neither of them is the one agent the
  // supervising campaign runs as, and picking the first would be the same
  // invented default one layer up.
  it('refuses a deep run whose include list names more than one agent', async () => {
    const { deps } = scripted(deepAnswer);

    await expect(
      runSpec(deps, [
        '--deep',
        '--project-name=demo',
        '--only-agents',
        '--include=codex,gemini',
        'Build a note app',
      ]),
    ).rejects.toThrow(/runs as an agent this invocation never named/);
  });

  it('makes no handoff in quick mode', async () => {
    const log = vi.spyOn(console, 'log');
    const { deps } = scripted(SPEC_ANSWER);
    await runSpec(deps, ['--project-name=demo', 'Build a note app']);
    expect(log.mock.calls.flat().join('\n')).not.toContain('@run-script');
  });
});

describe('ah research', () => {
  const CATALOG = `[
    {"name":"Offline sync","description":"Syncs later.","priority":"P1","origin":"developer"},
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
      '--attach-bundle=agentharborfs',
      'A note app',
    ]);

    expect(ahCalls).toContainEqual(['bundle', 'agentharborfs', '--stdout']);
    expect(prompts[0]).toContain('BUNDLE CONTENT');
  });
});
