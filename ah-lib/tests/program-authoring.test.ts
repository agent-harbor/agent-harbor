/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What the `program`-mode authoring Manager is handed, and what it may not be.
 *
 * `specs/Long-Horizon-Task-Execution.md` §Axis A item 4 specifies a
 * workspace — the typed SDK packages, the loop-driver code, the workflow
 * examples — and the implementation handed out a base URL, a bearer token and no
 * loop directory. The observable consequence was authored loops that called
 * endpoints which do not exist, so the tests here are about the hand-over rather
 * than about the campaign: whether the packages the prompt names are actually
 * importable, whether the example set spans the intended space, and whether the
 * design guidance is one document with two readers rather than two that drift.
 *
 * These are content and resolution tests deliberately. What a real Manager
 * *decides* given this prompt is an eval, not a regression test
 * (`specs/E2E-Orchestration-SDK-Testing-Design.md` §"What is actually
 * under test"); what the SYSTEM hands it is checkable here and nowhere cheaper.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  credentialObjection,
  excludeFromGit,
  programExecutionArguments,
  trackedPathObjection,
} from '../loops/program/artifact.js';
import {
  ASSET_DIRECTORIES,
  AUTHORING_DIR,
  AUTHORING_PACKAGES,
  packageAnchors,
  packagesNamedIn,
  planAuthoringWorkspace,
  prepareAuthoringWorkspace,
  readLoopDesignGuidance,
  renderAuthoringPrompt,
  resolvesFrom,
  type AuthoringWorkspace,
} from '../loops/program/workspace.js';
import { ahLibCandidates, ahLibPath } from '../loops/utils.js';

let tmp: string;

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-program-authoring-'));
});

afterEach(() => {
  fs.rmSync(tmp, { recursive: true, force: true });
});

function prompt(ws: AuthoringWorkspace): string {
  return renderAuthoringPrompt({
    milestoneFile: path.join(tmp, 'plan.milestones.org'),
    milestoneIds: ['M0', 'M1'],
    agent: 'claude',
    maxIterations: 5,
    guidance: '',
    outputPath: path.join(ws.root, 'task-loop.mjs').split(path.sep).join('/'),
    workspace: ws,
  });
}

/**
 * Prose with its line breaks flattened.
 *
 * These documents are `prettier`-formatted markdown, so where a sentence wraps
 * is a formatting decision that must not be able to break an assertion about
 * what the sentence SAYS — which is exactly the class of test that gets deleted
 * rather than fixed the first time a reflow turns it red.
 */
function flow(text: string): string {
  return text.replace(/\s+/g, ' ');
}

describe('the authoring workspace', () => {
  it('installs every SDK package the prompt tells the Manager to import', () => {
    // THE regression, stated as the milestone states it: the prompt names a
    // package the workspace does not install. To the Manager that reads as a
    // package that exists, and the failure surfaces only when the authored
    // program runs — by which point the authoring budget is spent.
    //
    // The check runs both directions on purpose. Reading the package list off
    // the PROMPT catches a prompt that grew a new import; asserting the declared
    // set is present catches a workspace that quietly stopped installing one.
    const ws = prepareAuthoringWorkspace(tmp);
    const named = packagesNamedIn(prompt(ws));

    expect(named.length).toBeGreaterThan(0);
    for (const pkg of named) {
      expect(resolvesFrom(ws.root, pkg), `${pkg} is named in the prompt`).toBe(true);
    }
    for (const pkg of AUTHORING_PACKAGES) {
      expect(named, 'the prompt must tell the Manager to import it').toContain(pkg);
      expect(resolvesFrom(ws.root, pkg)).toBe(true);
    }
    expect(ws.gaps).toEqual([]);
  });

  it('resolves the packages from where the authored program will actually run', () => {
    // Not the same claim as the one above. The Manager READS the workspace; the
    // program it writes IMPORTS from it, and it does so from the artifact's own
    // directory. `import` walks up from the importing file, so a `node_modules`
    // one level away from the artifact would satisfy a directory check and fail
    // at `ERR_MODULE_NOT_FOUND` on the first run.
    const ws = prepareAuthoringWorkspace(tmp);
    const artifact = path.resolve(tmp, AUTHORING_DIR, 'task-loop.mjs');

    expect(path.dirname(artifact)).toBe(ws.root);
    fs.writeFileSync(artifact, "import { sdk } from '@agent-harbor/sdk';\n");
    for (const pkg of AUTHORING_PACKAGES) {
      expect(resolvesFrom(path.dirname(artifact), pkg)).toBe(true);
    }
  });

  it('checks out the shipped loops, spanning the four shapes', () => {
    // The example set IS the design: a Manager given five loops picks or lightly
    // edits one rather than inventing a sixth, so a shape absent from `loops/`
    // is a shape the authored loop will almost never have. Each file below is
    // named by the shipped guidance as the worked example for its shape — if one
    // moves, the guidance points at nothing and this fails rather than the
    // Manager silently losing a shape.
    const ws = prepareAuthoringWorkspace(tmp);
    const shapes = {
      'single-shot': 'subcommands/spec-apply-findings.ts',
      'curated-backlog': 'rigid/research.ts',
      'review-fan-out': 'milestone-execution.ts',
      'research-first': 'rigid/spec-new.ts',
    };
    const guidance = readLoopDesignGuidance();
    for (const [shape, file] of Object.entries(shapes)) {
      expect(fs.existsSync(path.join(ws.root, 'loops', file)), `${shape}: ${file}`).toBe(true);
      expect(guidance, `${shape} must be named in the guidance`).toContain(`loops/${file}`);
      expect(guidance).toContain(shape);
    }
    // They are the SHIPPED loops, not samples — so they import the same SDK the
    // prompt hands over, and cannot drift from the surface they demonstrate.
    const example = fs.readFileSync(path.join(ws.root, 'loops', 'ask.ts'), 'utf8');
    expect(example).toContain("from '@agent-harbor/sdk'");
    // …and the prose the spec names beside the code. It is the item an
    // implementation drops first, because nothing breaks without it — the loop
    // is merely authored by an agent that does not know this project.
    expect(ws.guides).toContain('AI-Development-Guide.md');
    expect(ws.guides).toContain('loop-design.md');
    expect(fs.existsSync(path.join(ws.root, 'guides', 'AI-Development-Guide.md'))).toBe(true);
  });

  it('previews the same inventory without creating anything', () => {
    // `--dry-run` renders this prompt, and the prompt reports the workspace —
    // so the preview needs the inventory without the workspace. A dry run that
    // left an `.ah/` behind has done work it promised not to, which
    // `plan_implement_every_loop_mode_dry_runs_through_the_workflow_engine`
    // asserts directly; a preview that named a package a real run would not
    // install would be the opposite failure, so both halves are here.
    const planned = planAuthoringWorkspace(tmp);
    expect(fs.existsSync(path.join(tmp, '.ah'))).toBe(false);
    expect(planned.gaps).toEqual([]);

    const real = prepareAuthoringWorkspace(tmp);
    expect(planned.packages.map(p => p.name)).toEqual(real.packages.map(p => p.name));
    expect(planned.loopFiles).toBe(real.loopFiles);
    expect(planned.workflowFiles).toBe(real.workflowFiles);
    expect(planned.guides).toEqual(real.guides);
  });

  it('checks out a full copy of ah-lib including workflows, review-agents, and root assets', () => {
    const ws = prepareAuthoringWorkspace(tmp);
    expect(ws.workflowFiles).toBeGreaterThan(0);
    expect(
      fs.existsSync(path.join(ws.root, 'workflows', 'milestone-execution', 'implementation.md')),
    ).toBe(true);
    expect(fs.existsSync(path.join(ws.root, 'review-agents', 'Shared-Review-Harness.md'))).toBe(
      true,
    );
    expect(fs.existsSync(path.join(ws.root, 'agents', 'manager', 'Heartbeat-Decision.md'))).toBe(
      true,
    );
    expect(fs.existsSync(path.join(ws.root, 'agents', 'Manager-Agent.md'))).toBe(true);
    expect(fs.existsSync(path.join(ws.root, 'roles', 'implementation', 'lite-prompt.md'))).toBe(
      true,
    );
    expect(fs.existsSync(path.join(ws.root, 'guides', 'AI-Development-Guide.md'))).toBe(true);
    expect(fs.existsSync(path.join(ws.root, 'AH-lite-system-prompt.md'))).toBe(true);
    expect(fs.existsSync(path.join(ws.root, 'AH-full-system-prompt.md'))).toBe(true);
    expect(fs.existsSync(path.join(ws.root, 'AGENTS.md'))).toBe(true);
  });

  it('names only asset directories the shipped ah-lib actually has', () => {
    // A missing asset directory is skipped silently at checkout, so a name
    // left stale by a rename (`extras` after the move to `extensions`) would
    // drop that whole category from the Manager's copy without any error.
    const missing = ASSET_DIRECTORIES.filter(dir => !fs.existsSync(ahLibPath(dir)));
    expect(missing, 'asset directories absent from the shipped ah-lib').toEqual([]);
  });

  it('checks out the built-in Extensions', () => {
    // The built-in Extensions live under `ah-lib/extensions/<name>`
    // (`ah-lib://extensions/<name>`); the Manager adapting a campaign needs
    // them beside the skills and workflows they extend.
    const shipped = fs
      .readdirSync(ahLibPath('extensions'), { withFileTypes: true })
      .filter(entry => entry.isDirectory())
      .map(entry => entry.name);
    expect(shipped.length).toBeGreaterThan(0);
    const ws = prepareAuthoringWorkspace(tmp);
    for (const name of shipped) {
      expect(fs.existsSync(path.join(ws.root, 'extensions', name)), name).toBe(true);
    }
    expect(fs.existsSync(path.join(ws.root, 'extras'))).toBe(false);
  });

  it('checks out workflows when the loop runs with the campaign workspace as its cwd', () => {
    // When the loop's cwd IS the campaign workspace — as in the
    // `loop_mode_implement_program_*` e2e cases — a second checkout over the
    // same workspace must be idempotent rather than fail with ENOENT.
    const previous = process.cwd();
    const previousAhLibDir = process.env.AH_LIB_DIR;
    process.chdir(tmp);
    process.env.AH_LIB_DIR = previous;
    try {
      const ws = prepareAuthoringWorkspace(tmp);
      expect(ws.workflowFiles).toBeGreaterThan(0);
      expect(
        fs.existsSync(path.join(ws.root, 'workflows', 'milestone-execution', 'implementation.md')),
      ).toBe(true);
      // A re-run over the same workspace — where the destination already
      // exists before the first checkout — is idempotent rather than ENOENT.
      const again = prepareAuthoringWorkspace(tmp);
      expect(again.workflowFiles).toBe(ws.workflowFiles);
      expect(again.loopFiles).toBe(ws.loopFiles);
      expect(again.gaps).toEqual(ws.gaps);
    } finally {
      process.chdir(previous);
      if (previousAhLibDir === undefined) delete process.env.AH_LIB_DIR;
      else process.env.AH_LIB_DIR = previousAhLibDir;
    }
  });

  it('reports what it could not provide instead of leaving a silent gap', () => {
    // A packaged ah-lib that ships assets but no loop sources still authors a
    // program. What it must not do is present an empty example set as a complete
    // one — the Manager reads silence as "there is nothing to choose from",
    // which turns "choose, then adapt, then author" into "author".
    const ws: AuthoringWorkspace = {
      root: path.join(tmp, 'empty'),
      packages: [],
      loopFiles: 0,
      guides: [],
      gaps: ['the shipped loop directory is not present in this ah-lib layout'],
    };
    expect(prompt(ws)).toContain('**MISSING:** the shipped loop directory is not present');
  });
});

describe('the authoring prompt', () => {
  it('splices in the shipped loop-design guidance rather than restating it', () => {
    // One file, two readers: this prompt and `crates/ah-cli/src/manager.rs`'s
    // transparent-mode harness context. Two separately-written copies would
    // agree today and disagree after the first edit to either, and the copy that
    // would go stale is this one — nobody opens it except through a render.
    const rendered = prompt(prepareAuthoringWorkspace(tmp));
    expect(rendered).toContain(readLoopDesignGuidance());
  });

  it('carries the smart loop as a real worked example', () => {
    // It did not, for the whole life of this mode: the placeholder sat inside a
    // ```typescript fence, `prettier` reformatted it to
    // `{ { SMART_LOOP_REFERENCE; } }`, that matched no placeholder, and the
    // substitution silently did nothing. A stub is worse than an omission here,
    // because the prompt still claims a reference implementation follows.
    const rendered = prompt(prepareAuthoringWorkspace(tmp));
    expect(rendered).not.toContain('{{SMART_LOOP_REFERENCE}}');
    expect(rendered, 'the shape `prettier` rewrote the placeholder into').not.toContain(
      'SMART_LOOP_REFERENCE;',
    );
    expect(rendered).toContain('The smart implementation loop');
    expect(rendered, 'the whole file, not an excerpt').toContain(
      "runLoop('smart implement loop', executeLoop);",
    );
  });

  it('tells the Manager to import the packages rather than to call a URL', () => {
    // Handed raw HTTP an authoring Manager spends its budget rediscovering
    // request shapes rather than designing a loop. The base URL and the token
    // still exist — the SDK singleton reads them — but they are the SDK's
    // business, and a prompt that walks the Manager through `fetch` against them
    // is the shape that produced loops calling endpoints that do not exist.
    const rendered = prompt(prepareAuthoringWorkspace(tmp));
    expect(rendered).toContain("import { sdk } from '@agent-harbor/sdk'");
    expect(rendered).not.toMatch(/await fetch\(/);
    expect(rendered).toContain('never handle a credential');
  });

  it('states choose, then adapt, then author — in that order', () => {
    const guidance = readLoopDesignGuidance();
    const choose = guidance.indexOf('**Choose.**');
    const adapt = guidance.indexOf('**Adapt.**');
    const author = guidance.indexOf('**Author.**');
    expect(choose).toBeGreaterThan(-1);
    expect(choose).toBeLessThan(adapt);
    expect(adapt).toBeLessThan(author);
    expect(prompt(prepareAuthoringWorkspace(tmp))).toContain('Choose, then adapt, then author');
  });

  it('says the example set is not exhaustive', () => {
    // The same worked examples that make an author effective also make it
    // converge on them, so permission to leave the set has to be explicit.
    expect(readLoopDesignGuidance()).toContain(
      'This set is not exhaustive and a novel shape is permitted',
    );
  });

  it('informs the Manager that workflows can be adapted as the high-level interface', () => {
    const rendered = prompt(prepareAuthoringWorkspace(tmp));
    expect(rendered).toContain('high-level interface to Agent Harbor');
    expect(rendered).toContain('workflows/');
  });
});

describe('the authored-program handoff', () => {
  it('omits the session deadline by default', () => {
    expect(programExecutionArguments('/repo/plan.milestones.org', ['M0', 'M1'])).toEqual([
      '--file=/repo/plan.milestones.org',
      '--milestones=M0,M1',
    ]);
  });

  it('persists an explicit session deadline for the authored program', () => {
    expect(programExecutionArguments('/repo/plan.milestones.org', ['M0'], 600_001)).toEqual([
      '--file=/repo/plan.milestones.org',
      '--milestones=M0',
      '--timeout=600001',
    ]);
  });
});

describe('the guidance is design guidance, not an API reference', () => {
  // A capability list cannot say which of two LEGAL designs is wrong, and every
  // mistake below is legal. These four are what distinguish the two documents.

  it('states a DEFAULT with its reason', () => {
    const guidance = readLoopDesignGuidance();
    expect(guidance).toContain('Default to `sdk.pipeline`');
    // A default with no reason gets overridden on taste, so the reason is part
    // of the deliverable rather than commentary on it.
    expect(flow(guidance)).toContain('durations vary by an order of magnitude');
    expect(flow(guidance)).toContain('per stage, per round');
  });

  it('spells out the BAD reasoning verbatim, not only the good', () => {
    // An author recognises its own reasoning in a way it does not recognise an
    // abstract rule, so these are quoted as they get thought.
    const guidance = readLoopDesignGuidance();
    for (const bad of [
      'I need to flatten the results first',
      'The stages are conceptually separate',
      'It is cleaner code',
    ]) {
      expect(guidance, `the argument "${bad}" must appear as itself`).toContain(bad);
    }
  });

  it('gives a smell test the author can match a draft against', () => {
    // A concrete code shape, with the rewrite named — not "avoid unnecessary
    // barriers", which no draft ever matches.
    const guidance = readLoopDesignGuidance();
    expect(guidance).toContain('The smell test');
    expect(guidance).toContain('parallel');
    expect(guidance).toContain('pure transform');
    expect(guidance).toContain('Rewrite it as one');
    expect(guidance).toContain('sdk.pipeline(items, implStage, reviewStage)');
  });

  it('names each quality pattern with the failure it answers', () => {
    const guidance = readLoopDesignGuidance();
    const patterns: Array<[string, string]> = [
      ['Adversarial verify', 'correlated errors'],
      ['Perspective-diverse verifiers', 'blind spot'],
      ['Loop until dry', 'misses the tail'],
      ['No silent caps', 'indistinguishable'],
    ];
    for (const [pattern, failure] of patterns) {
      expect(guidance, `${pattern} must be named`).toContain(pattern);
      expect(guidance, `${pattern} must name the failure it answers`).toContain(failure);
    }
    // The refute-by-default prior is the load-bearing half of the first one: N
    // confirming verifiers look like rigor and are nearly uninformative.
    expect(guidance).toContain('refute-by-default');
    expect(flow(guidance)).toContain('not to _confirm_ or to _agree_');
  });
});

describe('the two false imports', () => {
  // A Manager that recognises this domain imports its assumptions from the
  // nearest engine it knows. Two of them are false here and BOTH FAIL SILENTLY,
  // which is why they are called out rather than left to the graph docs.

  it('says a node is NOT a pure function of its inputs', () => {
    const guidance = readLoopDesignGuidance();
    expect(guidance).toContain('A node is NOT a pure function of its inputs');
    expect(guidance).toContain('mutate a shared workspace');
    // The consequence, which is the part an Airflow-shaped reading gets wrong:
    // no edge means no data dependency, not no interference.
    expect(guidance).toContain('not necessarily safe to run concurrently');
    expect(guidance).toContain('need an edge even when neither reads');
  });

  it('says a retry is NOT free, and names the side effects it repeats', () => {
    const guidance = readLoopDesignGuidance();
    expect(guidance).toContain('A retry is NOT free');
    for (const effect of ['pushed a commit', 'opened a pull request', 'sent a notification']) {
      expect(guidance).toContain(effect);
    }
    // And the actionable form, which is what a test can later assert on an
    // authored program: a node that acts outward keeps `fail`.
    expect(guidance).toContain('keeps the default `onFailure: "fail"`');
    expect(guidance).toContain('invisible until the second push');
  });

  it('reaches the Manager through the rendered prompt, not only the file', () => {
    const rendered = prompt(prepareAuthoringWorkspace(tmp));
    expect(rendered).toContain('A node is NOT a pure function of its inputs');
    expect(rendered).toContain('A retry is NOT free');
  });

  it('is visible in a worked example, not only in the guidance', () => {
    // An abstract rule and a rule attached to code the author is about to copy
    // are different things, and the milestone asks for both. `milestone-execution.ts`
    // is one of the checked-out examples, and it is where both assumptions
    // actually bite: what its reviewers share is a WORKING COPY, and its closure
    // step acts on the world.
    const ws = prepareAuthoringWorkspace(tmp);
    const example = fs.readFileSync(path.join(ws.root, 'loops', 'milestone-execution.ts'), 'utf8');
    expect(example).toContain('A phase is not a pure function of its inputs');
    expect(example).toContain('A retry is not free');
    // M33: the worked example used to justify the overlap by claiming the
    // reviewers do not edit the tree. They do now — they fix what they find —
    // so what the example has to teach is the SHARING, and that the answer to
    // it is isolation rather than a promise not to write.
    expect(flow(example)).toContain('what they share is the WORKING COPY');
    expect(flow(example)).toContain(
      'the absence of a data dependency is not the absence of interference',
    );
  });
});

describe('the authored program is a run artifact, not a repository file', () => {
  // The `program`-mode defect M11 found, in its two forms: a live credential in
  // a committed file, and a generated program that the campaign's own commits
  // sweep up.

  function repoAt(dir: string): (args: string[]) => { status: number | null; stdout: string } {
    fs.mkdirSync(dir, { recursive: true });
    const git = (args: string[]) =>
      spawnSync('git', args, { cwd: dir, encoding: 'utf8' }) as {
        status: number | null;
        stdout: string;
      };
    git(['init', '--initial-branch', 'main']);
    git(['config', 'user.email', 'test@example.invalid']);
    git(['config', 'user.name', 'Test']);
    return git;
  }

  it('makes the authoring directory unrepresentable in a commit', () => {
    // Refusing a repository whose ignore rules do not cover `.ah/` would be
    // correct and useless — it would break every repository that has not heard
    // of this tool, over a file this tool creates. Writing the rule is the fix.
    //
    // This is the discriminating half: a bare `git init` ignores nothing, so
    // before the workspace wrote its own rule the artifact was an untracked file
    // one `git add -A` away from the repository.
    const repo = path.join(tmp, 'repo');
    const git = repoAt(repo);
    const artifact = path.join(repo, AUTHORING_DIR, 'task-loop.mjs');

    fs.mkdirSync(path.dirname(artifact), { recursive: true });
    fs.writeFileSync(artifact, 'console.log(1)\n');
    expect(
      git([
        'check-ignore',
        '--quiet',
        '--',
        `${AUTHORING_DIR.split(path.sep).join('/')}/task-loop.mjs`,
      ]).status,
      'a bare repository ignores nothing — this is what the fix changes',
    ).not.toBe(0);
    expect(trackedPathObjection(repo, artifact)).toMatch(/not ignored by git/);

    prepareAuthoringWorkspace(repo);

    expect(trackedPathObjection(repo, artifact)).toBeNull();
    expect(
      git(['status', '--porcelain', '--', AUTHORING_DIR.split(path.sep).join('/')]).stdout.trim(),
      'nothing under the authoring directory may show up as a repository change',
    ).toBe('');
  });

  it('refuses a path git already tracks, which no ignore rule can undo', () => {
    // `.gitignore` does not apply to a path already in the index. Someone who
    // force-added a program to the repository would otherwise get it run, with
    // this run's task-scoped credential, on every campaign in that checkout.
    const repo = path.join(tmp, 'tracked');
    const git = repoAt(repo);
    prepareAuthoringWorkspace(repo);

    const artifact = path.join(repo, AUTHORING_DIR, 'task-loop.mjs');
    fs.writeFileSync(artifact, 'console.log(1)\n');
    git(['add', '--force', '--', `${AUTHORING_DIR.split(path.sep).join('/')}/task-loop.mjs`]);

    expect(trackedPathObjection(repo, artifact)).toMatch(/tracked by git/);
  });

  it('leaves a non-repository workspace alone rather than refusing it', () => {
    const bare = path.join(tmp, 'not-a-repo');
    fs.mkdirSync(bare, { recursive: true });
    expect(trackedPathObjection(bare, path.join(bare, 'task-loop.mjs'))).toBeNull();
  });

  it('refuses a program that embeds a live credential, and allows one that reads it', () => {
    // The check is on the VALUE, not the name. A program saying
    // `process.env.AH_SDK_TOKEN` is doing exactly what the prompt told it to;
    // a program whose source contains what that variable holds is not, and the
    // value in a file outlives the run that minted it.
    const env = { AH_SDK_TOKEN: 'ahsdk_live_2f9c41e0b7', AH_API_KEY: 'ahk_9931aa77c1' };
    expect(credentialObjection('const t = process.env.AH_SDK_TOKEN;', env)).toBeNull();
    expect(credentialObjection("const t = 'ahsdk_live_2f9c41e0b7';", env)).toMatch(
      /embeds the literal value of AH_SDK_TOKEN/,
    );
    expect(credentialObjection("headers['x'] = 'ahk_9931aa77c1';", env)).toMatch(
      /embeds the literal value of AH_API_KEY/,
    );
    // An explicit bearer token is handed down as `AH_BEARER` (its scheme).
    expect(
      credentialObjection("const t = 'eyJhbGciOi.bearer';", { AH_BEARER: 'eyJhbGciOi.bearer' }),
    ).toMatch(/embeds the literal value of AH_BEARER/);
    // A short value is a fixture, not a secret; matching it would reject any
    // program containing that substring anywhere.
    expect(credentialObjection('const mode = "abc";', { AH_SDK_TOKEN: 'abc' })).toBeNull();
  });

  it('excludes a directory including its own rule file', () => {
    const repo = path.join(tmp, 'exclude');
    const git = repoAt(repo);
    const dir = path.join(repo, '.ah', 'program-authoring');
    excludeFromGit(dir);
    fs.writeFileSync(path.join(dir, 'task-loop.mjs'), 'console.log(1)\n');

    expect(git(['status', '--porcelain']).stdout.trim()).toBe('');
  });
});

describe('overlay resolution for program mode', () => {
  it('resolves modified workflows from the authoring workspace overlay', () => {
    const ws = prepareAuthoringWorkspace(tmp);
    const customTemplate = 'Customized implement template for campaign';
    const target = path.join(ws.root, 'workflows', 'milestone-execution', 'custom-test.md');
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, customTemplate);

    const prevOverlay = process.env.AH_LIB_OVERLAY_DIR;
    try {
      process.env.AH_LIB_OVERLAY_DIR = ws.root;
      const candidates = ahLibCandidates('workflows', 'milestone-execution', 'custom-test.md');
      expect(candidates[0]).toBe(target);
      expect(fs.readFileSync(candidates[0], 'utf8')).toBe(customTemplate);
    } finally {
      if (prevOverlay !== undefined) {
        process.env.AH_LIB_OVERLAY_DIR = prevOverlay;
      } else {
        delete process.env.AH_LIB_OVERLAY_DIR;
      }
    }
  });

  it('never resolves an asset or a package from the working directory', () => {
    // A checkout that plants an asset or a package wherever a lookup in it could find one.
    for (const file of [
      path.join(tmp, '.ah', 'program-authoring', 'workflows', 'overlay-test.md'),
      path.join(tmp, '.ah', 'ah-lib-overlay', 'workflows', 'overlay-test.md'),
      path.join(tmp, '.ah', 'ah-lib-overlay', 'loops', 'program', 'anchor.js'),
      path.join(tmp, '.ah', 'ah-lib-overlay', 'package.json'),
      path.join(tmp, 'ah-lib', 'workflows', 'overlay-test.md'),
      path.join(tmp, 'workflows', 'overlay-test.md'),
      path.join(tmp, 'package.json'),
    ]) {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, 'planted');
    }

    const originalCwd = process.cwd();
    const saved = { dir: process.env.AH_LIB_DIR, overlay: process.env.AH_LIB_OVERLAY_DIR };
    delete process.env.AH_LIB_DIR;
    delete process.env.AH_LIB_OVERLAY_DIR;
    try {
      process.chdir(tmp);
      const checkout = fs.realpathSync(tmp);
      const inCheckout = (candidate: string) => {
        const resolved = path.resolve(candidate);
        return [tmp, checkout].some(root => resolved.startsWith(root + path.sep));
      };
      const candidates = ahLibCandidates('workflows', 'overlay-test.md');
      expect(candidates.length).toBeGreaterThan(0);
      expect(candidates.filter(inCheckout)).toEqual([]);
      expect(packageAnchors().filter(inCheckout)).toEqual([]);
      // This ah-lib's own assets still resolve.
      const shipped = ahLibPath('workflows', 'milestone-execution', 'implementation.md');
      expect(fs.existsSync(shipped)).toBe(true);

      // A relative AH_LIB_DIR or AH_LIB_OVERLAY_DIR would be found in the working
      // directory: neither counts.
      process.env.AH_LIB_DIR = 'ah-lib';
      process.env.AH_LIB_OVERLAY_DIR = path.join('.ah', 'ah-lib-overlay');
      expect(ahLibCandidates('workflows', 'overlay-test.md').filter(inCheckout)).toEqual([]);
      expect(packageAnchors().filter(inCheckout)).toEqual([]);

      // An overlay the person names may lie in the checkout and gives prompts, but never packages.
      delete process.env.AH_LIB_DIR;
      process.env.AH_LIB_OVERLAY_DIR = path.join(checkout, '.ah', 'ah-lib-overlay');
      expect(ahLibPath('workflows', 'overlay-test.md')).toBe(
        path.join(checkout, '.ah', 'ah-lib-overlay', 'workflows', 'overlay-test.md'),
      );
      expect(packageAnchors().filter(inCheckout)).toEqual([]);
    } finally {
      process.chdir(originalCwd);
      for (const [name, value] of [
        ['AH_LIB_DIR', saved.dir],
        ['AH_LIB_OVERLAY_DIR', saved.overlay],
      ] as const) {
        if (value === undefined) Reflect.deleteProperty(process.env, name);
        else process.env[name] = value;
      }
    }
  });
});
