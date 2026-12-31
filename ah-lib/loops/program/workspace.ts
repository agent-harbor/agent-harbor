/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The workspace the `program`-mode authoring Manager is launched in.
 *
 * `specs/Long-Horizon-Task-Execution.md` §Axis A item 4 specifies that
 * the Manager is handed "the automation SDK, the harness workspace (loop-driver
 * code), the workflow examples" — and names two properties of that hand-over as
 * load-bearing, both of which an implementation had violated:
 *
 * 1. **The typed packages, not a base URL and a bearer token.** A Manager asked
 *    to author an orchestration program while holding only a URL spends its
 *    budget rediscovering request shapes rather than designing a loop, and
 *    produces loops that call endpoints which do not exist. So
 *    `@agent-harbor/sdk` and `@agent-harbor/workflow-sdk` are INSTALLED here —
 *    resolvable by name both from the Manager's reading and, more importantly,
 *    from the program it writes, which is why the artifact is written into this
 *    same directory rather than beside it.
 * 2. **The example set IS the design.** A Manager given five loops will
 *    overwhelmingly pick or lightly edit one rather than invent a sixth, so a
 *    shape absent from `ah-lib/loops/` is a shape the authored loop will almost
 *    never have. The whole shipped loop directory is checked out, not a curated
 *    subset — and not hand-written samples, which would rot exactly the way the
 *    raw-HTTP prompt did. The shipped loops ARE SDK consumers, so they cannot
 *    drift from the surface they demonstrate.
 *
 * The packages are LINKED rather than copied where the platform allows it, so
 * what the Manager reads is byte-identical to what the loops themselves import.
 * Node resolves a symlinked package to its real path before resolving that
 * package's own dependencies, so a link is enough for the transitive graph too.
 */

import * as fs from 'fs';
import * as path from 'path';
import { createRequire } from 'module';
import { ahLibBaseRoots, ahLibPath, renderWorkflowTemplate } from '../utils.js';
import { excludeFromGit } from './artifact.js';

/**
 * The packages the authoring prompt tells the Manager to import.
 *
 * This list and the prompt's import block are the pair that the regression
 * guards: the failure being prevented is a prompt that names a package the
 * workspace does not install, which reads to the Manager as a package that
 * exists and fails only once the authored program runs.
 */
export const AUTHORING_PACKAGES = ['@agent-harbor/sdk', '@agent-harbor/workflow-sdk'] as const;

/** Where the authoring workspace is prepared, relative to the session workspace. */
export const AUTHORING_DIR = path.join('.ah', 'program-authoring');

/** What `prepareAuthoringWorkspace` actually managed to put in place. */
export interface AuthoringWorkspace {
  /** The absolute directory handed to the Manager. */
  root: string;
  /** Packages installed and resolvable from `root`, with the source of each. */
  packages: Array<{ name: string; from: string; linked: boolean }>;
  /** The number of shipped loop files checked out under `root/loops`. */
  loopFiles: number;
  /** The number of shipped workflow files checked out under `root/workflows`. */
  workflowFiles?: number;
  /** The shipped guides checked out under `root/guides`. */
  guides: string[];
  /** Anything that could not be provided, stated rather than silently absent. */
  gaps: string[];
}

/**
 * Locate an installed package by name, from ah-lib's own point of view.
 *
 * `createRequire` is given a path rather than `import.meta.url` deliberately:
 * ah-lib compiles to CommonJS (it has no `package.json` of its own, because the
 * tree is embedded into the `ah` binary), so `import.meta` is not available in
 * the emitted output, and a resolver that only worked under ESM would fail in
 * the one configuration that ships.
 */
export function resolvePackageRoot(name: string): string | null {
  const anchors = packageAnchors();
  for (const anchor of anchors) {
    try {
      const entry = createRequire(anchor).resolve(name);
      const root = packageRootOf(entry, name);
      if (root) return root;
    } catch {
      /* try the next anchor */
    }
  }
  // The resolver above honours `exports` maps, which is what we want, but it
  // depends on a `node_modules` tree being reachable from an anchor. A directory
  // walk finds the same package in layouts where it is not.
  for (const anchor of anchors) {
    const found = walkUpForPackage(path.dirname(anchor), name);
    if (found) return found;
  }
  return null;
}

/**
 * The paths {@link resolvePackageRoot} resolves FROM: in each ah-lib base root
 * ({@link ahLibBaseRoots}), a file in `loops/` and its `package.json`. They need
 * not exist, because Node walks the directory chain rather than reading them.
 * Neither an overlay nor the working directory is an anchor: an overlay may lie
 * in the repository being worked on, and the packages found from here are
 * installed into the workspace whose program then runs with this run's
 * credential, so a checkout's `node_modules` must not supply them.
 */
export function packageAnchors(): string[] {
  return ahLibBaseRoots().flatMap(root => [
    path.join(root, 'loops', 'program', 'anchor.js'),
    path.join(root, 'package.json'),
  ]);
}

/** Walk up from a resolved entry point to the directory holding its manifest. */
function packageRootOf(entry: string, name: string): string | null {
  let dir = path.dirname(entry);
  for (let depth = 0; depth < 12; depth++) {
    const manifest = path.join(dir, 'package.json');
    if (fs.existsSync(manifest)) {
      try {
        const parsed = JSON.parse(fs.readFileSync(manifest, 'utf8')) as { name?: string };
        if (parsed.name === name) return dir;
      } catch {
        /* an unreadable manifest is not this package's */
      }
    }
    const parent = path.dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return null;
}

function walkUpForPackage(from: string, name: string): string | null {
  let dir = path.resolve(from);
  for (let depth = 0; depth < 12; depth++) {
    const candidate = path.join(dir, 'node_modules', ...name.split('/'));
    if (fs.existsSync(path.join(candidate, 'package.json'))) return candidate;
    const parent = path.dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return null;
}

/**
 * Whether a package name resolves from inside a prepared workspace.
 *
 * This is the property the prompt's import block claims, asserted the way the
 * authored program will experience it — by asking Node's own resolver from a
 * file sitting in the workspace — rather than by checking that a directory
 * exists, which a broken link would also satisfy.
 */
export function resolvesFrom(workspaceRoot: string, name: string): boolean {
  try {
    createRequire(path.join(workspaceRoot, 'task-loop.mjs')).resolve(name);
    return true;
  } catch {
    return false;
  }
}

/**
 * Install one package into the workspace's `node_modules`.
 *
 * A link is preferred so the Manager reads exactly the bytes the shipped loops
 * import. Windows without Developer Mode refuses a symlink to a directory but
 * allows a junction, and `fs.symlinkSync` ignores the type argument on POSIX,
 * so one call covers both; a copy is the last resort for the layouts where
 * neither works.
 */
function installPackage(root: string, name: string, from: string): boolean {
  const target = path.join(root, 'node_modules', ...name.split('/'));
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.rmSync(target, { recursive: true, force: true });
  try {
    fs.symlinkSync(from, target, 'junction');
    return true;
  } catch {
    fs.cpSync(from, target, { recursive: true, dereference: true });
    return false;
  }
}

/**
 * The prose the Manager is handed beside the code.
 *
 * `Long-Horizon-Task-Execution.md` §Axis A names the AI Development Guide
 * alongside the SDK and the examples, and it is the one of the four that an
 * implementation forgets first, because nothing breaks without it — the loop is
 * merely authored by an agent that does not know this project's conventions.
 */
const GUIDES = [
  ['guides', 'AI-Development-Guide.md'],
  ['workflows', 'fragments', 'loop-design.md'],
];

function copyDirectoryIfExists(sourceDir: string, destDir: string): number {
  if (!fs.existsSync(sourceDir)) return 0;
  // A source that IS the destination (an ah-lib overlay named at the
  // authoring workspace itself) is already checked out: deleting it with
  // `rmSync` first would make `cpSync` fail with ENOENT on the path it just
  // removed. Count it instead of copying it onto itself.
  if (path.resolve(sourceDir) === path.resolve(destDir)) return countFiles(destDir);
  fs.rmSync(destDir, { recursive: true, force: true });
  fs.cpSync(sourceDir, destDir, { recursive: true });
  return countFiles(destDir);
}

/**
 * Shipped ah-lib asset directories checked out into the authoring workspace.
 *
 * The Manager in program mode is handed a full copy of ah-lib because it may
 * modify workflows (as the high-level interface to Agent Harbor) or adapt
 * agent roles, reviewers, skills, or loop templates for this campaign.
 * `extensions` holds the built-in Extensions (`ah-lib://extensions/<name>`,
 * resolved by `crates/ah-extensions/src/builtin.rs`); it was `extras` before
 * the Extensions rename.
 *
 * {@link checkOutAhLibAssets} skips a source directory that does not exist (a
 * packaged ah-lib may omit some), so a stale name here fails nowhere at run
 * time; the authoring tests assert every entry exists in the shipped tree.
 */
export const ASSET_DIRECTORIES = [
  'workflows',
  'review-agents',
  'agents',
  'roles',
  'skills',
  'specs',
  'guides',
  'templates',
  'extensions',
] as const;

const ROOT_ASSETS = [
  'AH-lite-system-prompt.md',
  'AH-full-system-prompt.md',
  'AGENTS.md',
  'README.md',
];

/** Check out the shipped workflows directory, returning how many files landed. */
function checkOutWorkflows(root: string): number {
  const source = ahLibPath('workflows');
  const destination = path.join(root, 'workflows');
  return copyDirectoryIfExists(source, destination);
}

/** Check out additional standard library asset categories and root documentation. */
function checkOutAhLibAssets(root: string): void {
  for (const dir of ASSET_DIRECTORIES) {
    const source = ahLibPath(dir);
    if (fs.existsSync(source)) {
      copyDirectoryIfExists(source, path.join(root, dir));
    }
  }
  for (const file of ROOT_ASSETS) {
    const source = ahLibPath(file);
    if (fs.existsSync(source)) {
      fs.copyFileSync(source, path.join(root, file));
    }
  }
}

/** Copy the shipped guides in, returning the names that landed. */
function checkOutGuides(root: string): string[] {
  const guideSource = ahLibPath('guides');
  const destination = path.join(root, 'guides');
  if (fs.existsSync(guideSource)) {
    copyDirectoryIfExists(guideSource, destination);
  } else {
    fs.mkdirSync(destination, { recursive: true });
  }
  const loopDesignSource = ahLibPath('workflows', 'fragments', 'loop-design.md');
  if (fs.existsSync(loopDesignSource)) {
    fs.copyFileSync(loopDesignSource, path.join(destination, 'loop-design.md'));
  }
  const landed: string[] = [];
  for (const segments of GUIDES) {
    const name = segments[segments.length - 1];
    if (fs.existsSync(path.join(destination, name))) {
      landed.push(name);
    }
  }
  return landed;
}

/** Check out the shipped loop directory, returning how many files landed. */
function checkOutLoops(root: string): number {
  const source = ahLibPath('loops');
  const destination = path.join(root, 'loops');
  // Copied rather than linked: the Manager is invited to ADAPT a shipped loop,
  // and an adaptation written through a link would edit the installation. Goes
  // through the shared primitive so a re-run — where the source resolves to
  // the already-checked-out destination — counts instead of deleting itself.
  return copyDirectoryIfExists(source, destination);
}

function countFiles(dir: string): number {
  let total = 0;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    total += entry.isDirectory() ? countFiles(full) : 1;
  }
  return total;
}

/**
 * What a real run WOULD hand the Manager, without writing anything.
 *
 * `--dry-run` renders the authoring prompt, and that prompt reports the
 * workspace's inventory — so the preview needs the inventory without the
 * workspace. It must not simply call {@link prepareAuthoringWorkspace}: a dry
 * run that left an `.ah/` behind has done work it promised not to, which
 * `plan_implement_every_loop_mode_dry_runs_through_the_workflow_engine` asserts
 * on directly.
 *
 * Everything reported here is read off the SHIPPING side — where the packages
 * resolve from, how many loop files exist, which guides are present — so a
 * preview naming something that would not be there is still a bug this can show.
 */
export function planAuthoringWorkspace(workspace: string): AuthoringWorkspace {
  const root = path.resolve(workspace, AUTHORING_DIR);
  const gaps: string[] = [];
  const packages: AuthoringWorkspace['packages'] = [];
  for (const name of AUTHORING_PACKAGES) {
    const from = resolvePackageRoot(name);
    if (!from) {
      gaps.push(`${name} could not be located, so it is NOT importable from this workspace`);
      continue;
    }
    packages.push({ name, from, linked: true });
  }

  const loopSource = ahLibPath('loops');
  const loopFiles = fs.existsSync(loopSource) ? countFiles(loopSource) : 0;
  if (loopFiles === 0) {
    gaps.push('the shipped loop directory is not present in this ah-lib layout');
  }
  const workflowSource = ahLibPath('workflows');
  const workflowFiles = fs.existsSync(workflowSource) ? countFiles(workflowSource) : 0;
  if (workflowFiles === 0) {
    gaps.push('the shipped workflow directory is not present in this ah-lib layout');
  }
  const guides = GUIDES.filter(segments => fs.existsSync(ahLibPath(...segments))).map(
    segments => segments[segments.length - 1],
  );

  return { root, packages, loopFiles, workflowFiles, guides, gaps };
}

/**
 * Prepare the authoring workspace and report what is in it.
 *
 * Gaps are RETURNED rather than thrown. A packaged `ah-lib` that ships only its
 * assets can still author a program; it just does so without the checked-out
 * examples, and the Manager is told that in the inventory rather than left to
 * infer from silence that there are no shipped loops to choose from — which is
 * the reading that turns "choose, then adapt, then author" into "author".
 */
export function prepareAuthoringWorkspace(workspace: string): AuthoringWorkspace {
  const root = path.resolve(workspace, AUTHORING_DIR);
  fs.mkdirSync(root, { recursive: true });
  // Before anything is written into it. The directory is about to hold a
  // generated program, a `node_modules` tree and a checkout of the shipped
  // loops; none of that belongs in the campaign's commits, and the ignore rule
  // has to exist before the files do or a `git add -A` between the two sees them.
  excludeFromGit(root);

  const gaps: string[] = [];
  const packages: AuthoringWorkspace['packages'] = [];
  for (const name of AUTHORING_PACKAGES) {
    const from = resolvePackageRoot(name);
    if (!from) {
      gaps.push(`${name} could not be located, so it is NOT importable from this workspace`);
      continue;
    }
    const linked = installPackage(root, name, from);
    packages.push({ name, from, linked });
  }

  // A manifest so the workspace reads as a project rather than as a directory
  // that happens to contain `node_modules`, and so a Manager that runs
  // `node --input-type=module` or a type-checker gets ESM semantics.
  fs.writeFileSync(
    path.join(root, 'package.json'),
    `${JSON.stringify(
      {
        name: 'ah-program-authoring',
        private: true,
        type: 'module',
        description: 'Workspace for the program-mode authoring Manager.',
        dependencies: Object.fromEntries(packages.map(p => [p.name, '*'])),
      },
      null,
      2,
    )}\n`,
  );

  // Check out the full ah-lib asset tree so the Manager can read and modify workflows,
  // review agents, agent definitions, skills, and guides as the high-level interface.
  checkOutAhLibAssets(root);
  const loopFiles = checkOutLoops(root);
  if (loopFiles === 0) {
    gaps.push('the shipped loop directory is not present in this ah-lib layout');
  }
  const workflowFiles = checkOutWorkflows(root);
  if (workflowFiles === 0) {
    gaps.push('the shipped workflow directory is not present in this ah-lib layout');
  }
  const guides = checkOutGuides(root);

  for (const { name } of packages) {
    if (!resolvesFrom(root, name)) {
      gaps.push(`${name} was installed but does not resolve from the workspace`);
    }
  }

  return { root, packages, loopFiles, workflowFiles, guides, gaps };
}

/** The reference implementation handed to the authoring Manager. */
const REFERENCE_LOOP = ['loops', 'smart', 'implement.ts'];

/**
 * Sentinels for the two assets spliced in AFTER the template is validated.
 *
 * Both are source text full of `${…}`: the reference loop is TypeScript, and the
 * guidance carries a TypeScript snippet in its smell test. Substituting them as
 * ordinary variables would either interpolate their contents or — more likely —
 * make the unresolved-placeholder check fail over the example's own source.
 */
const REFERENCE_SENTINEL = '@@SMART_LOOP_REFERENCE@@';
const GUIDANCE_SENTINEL = '@@LOOP_DESIGN_GUIDANCE@@';

/** Where the shipped loop-design guidance lives, as one file with two readers. */
export const LOOP_DESIGN_GUIDANCE = ['workflows', 'fragments', 'loop-design.md'];

function readReferenceLoop(): string {
  const candidate = ahLibPath(...REFERENCE_LOOP);
  if (fs.existsSync(candidate)) {
    // Fenced HERE rather than in the template. `prettier` formats fenced blocks
    // in markdown, and it rewrote an earlier in-fence `{{SMART_LOOP_REFERENCE}}`
    // into `{ { SMART_LOOP_REFERENCE; } }` — which matched no placeholder, so the
    // substitution silently did nothing and every Manager since has authored
    // without the worked example this mode is built around.
    return `\`\`\`typescript\n${fs.readFileSync(candidate, 'utf8')}\n\`\`\``;
  }
  // A packaged ah-lib that ships only its assets still authors a program; it
  // just does so without the worked example. Saying so beats a silent gap that
  // the Manager reads as "there is no reference".
  return '_(the smart loop source is not available in this ah-lib layout)_';
}

/**
 * The shipped loop-design guidance, spliced in rather than restated.
 *
 * One file, more than one reader: `crates/ah-cli/src/manager.rs` hands the same
 * fragment to the transparent-mode Manager as harness context. Restating it in
 * the prompt would produce two documents that agree today and disagree after the
 * first edit to either — and the one that would go stale is the prompt, because
 * it is the one nobody opens except through a render.
 */
export function readLoopDesignGuidance(): string {
  const candidate = ahLibPath(...LOOP_DESIGN_GUIDANCE);
  if (!fs.existsSync(candidate)) {
    throw new Error(
      `the shipped loop-design guidance is missing (looked for ${candidate}); refusing to ` +
        'author a program from a prompt that is an API reference with the design guidance ' +
        'cut out of it',
    );
  }
  return fs.readFileSync(candidate, 'utf8');
}

/** The campaign facts the authoring prompt reports back to the Manager. */
export interface AuthoringPromptInput {
  milestoneFile: string;
  milestoneIds: string[];
  agent: string;
  maxIterations: number;
  guidance: string;
  outputPath: string;
  workspace: AuthoringWorkspace;
}

/**
 * Render the prompt the authoring Manager is sent.
 *
 * Separated from the loop script because a loop script runs on import: the
 * regression this guards — the prompt naming a package the workspace does not
 * install — is only checkable by a test that can render the prompt and probe the
 * workspace without running a campaign.
 */
export function renderAuthoringPrompt(input: AuthoringPromptInput): string {
  const rendered = renderWorkflowTemplate('milestone-execution/program-authoring.md', {
    MILESTONE_FILE: input.milestoneFile,
    MILESTONE_IDS: input.milestoneIds.join(', '),
    AGENT: input.agent,
    MAX_ITERATIONS: String(input.maxIterations),
    OUTPUT_PATH: input.outputPath,
    GUIDANCE: input.guidance,
    AUTHORING_WORKSPACE: input.workspace.root.split(path.sep).join('/'),
    WORKSPACE_INVENTORY: describeWorkspace(input.workspace),
    LOOP_DESIGN_GUIDANCE: GUIDANCE_SENTINEL,
    SMART_LOOP_REFERENCE: REFERENCE_SENTINEL,
  });
  // `split`/`join` rather than `String.replace`, for two reasons that both
  // produced a wrong prompt when it was written the obvious way. `replace` with
  // a string pattern substitutes only the FIRST occurrence, and the template
  // mentions its own placeholder in a comment — so the comment consumed the
  // splice and the real placeholder shipped as a sentinel. And `replace`
  // interprets `$&` and `$1` in the REPLACEMENT, which is TypeScript source full
  // of template literals.
  const withGuidance = splice(rendered, GUIDANCE_SENTINEL, readLoopDesignGuidance());
  return splice(withGuidance, REFERENCE_SENTINEL, readReferenceLoop());
}

function splice(text: string, sentinel: string, replacement: string): string {
  return text.split(sentinel).join(replacement);
}

/**
 * The packages the rendered prompt actually tells the Manager to import.
 *
 * Read back off the PROMPT rather than off {@link AUTHORING_PACKAGES}, because
 * the failure being detected is the two disagreeing: a prompt that names a
 * package the workspace does not install reads to the Manager as a package that
 * exists, and fails only once the authored program runs.
 */
export function packagesNamedIn(prompt: string): string[] {
  const named = new Set<string>();
  for (const match of prompt.matchAll(/@agent-harbor\/[a-z0-9-]+/g)) named.add(match[0]);
  return [...named].sort();
}

/** The inventory the prompt shows the Manager, one line per thing it has. */
export function describeWorkspace(ws: AuthoringWorkspace): string {
  const lines: string[] = [];
  for (const pkg of ws.packages) {
    lines.push(
      `- \`${pkg.name}\` — installed at \`node_modules/${pkg.name}\`` +
        `${pkg.linked ? ' (linked to the shipped package)' : ''}. Its \`.d.ts\` is the authoritative surface.`,
    );
  }
  if (ws.loopFiles > 0) {
    lines.push(
      `- \`loops/\` — the ${ws.loopFiles} shipped loop files, checked out. These are the loop-driver` +
        ' sources the loop-mode matrix tests, not samples.',
    );
  }
  if (ws.workflowFiles !== undefined && ws.workflowFiles > 0) {
    lines.push(
      `- \`workflows/\` — the ${ws.workflowFiles} shipped workflow prompt templates and step definitions, checked out.` +
        ' Workflows are the high-level interface to Agent Harbor; adapt or specialize them here for your campaign.',
    );
  }
  if (ws.guides.length > 0) {
    lines.push(`- \`guides/\` — ${ws.guides.map(name => `\`${name}\``).join(', ')}.`);
  }
  lines.push(
    '- `review-agents/`, `agents/`, `skills/`, `specs/`, `templates/` — full `ah-lib` standard library checked out.',
  );
  lines.push(
    '- The program you write lands in this directory, so `import` of the packages above' +
      ' resolves from it at run time exactly as it does now.',
  );
  for (const gap of ws.gaps) {
    lines.push(`- **MISSING:** ${gap}.`);
  }
  return lines.join('\n');
}
