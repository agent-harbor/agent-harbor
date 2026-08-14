/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah ask` — the provider fan-out primitive the generation loops are built on.
 *
 * Discovering chat services and local agents, driving them through browser
 * automation, and collecting their answers is native work. It is also already
 * a command: `ah ask --json` returns one record per provider, which is exactly
 * what a loop needs. `Spec-Writing.md` says so directly — "Reviews are `ah ask`
 * invocations and inherit its modality flags" — so a loop that shells out here
 * is using the documented interface rather than reaching around it.
 *
 * That split is what lets the loop bodies live in ah-lib: everything above the
 * fan-out (which documents to generate, in what order, from which template,
 * validated how, written where) is orchestration an operator can change.
 */

import { spawn } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';

/** One provider's answer, mirroring `ah ask --json`'s `results[]` entries. */
export interface ProviderResult {
  provider: string;
  content: string;
  model?: string;
  duration_ms?: number;
  error?: string | null;
  conversation_id?: string | null;
}

/** Provider selection and modality, mirroring the `ah ask` flags. */
export interface AskOptions {
  /** Restrict to one chat service. */
  service?: string;
  /** Fan out to every online service with a configured browser profile. */
  all?: boolean;
  /** Also query local agents with active credentials. */
  withAgents?: boolean;
  /** Query only local agents. */
  onlyAgents?: boolean;
  include?: string[];
  exclude?: string[];
  allowLogin?: boolean;
  model?: string;
  browserProfile?: string;
  timeoutSeconds?: number;
  stream?: boolean;
  /** Thinking modality; `deep-research` is the default for the deepest passes. */
  modality?: 'instant' | 'deep-think' | 'deep-research';
  /** Run each query in a fresh temporary chat — required for review isolation. */
  incognito?: boolean;
}

/** The `ah` executable to shell out to. */
export function ahBinary(): string {
  return process.env.AH_BIN ?? 'ah';
}

/** Translate {@link AskOptions} into `ah ask` flags. */
export function askFlags(options: AskOptions): string[] {
  const flags: string[] = [];
  if (options.service) flags.push(`--service=${options.service}`);
  if (options.all) flags.push('--all');
  if (options.withAgents) flags.push('--with-agents');
  if (options.onlyAgents) flags.push('--only-agents');
  if (options.include?.length) flags.push(`--include=${options.include.join(',')}`);
  if (options.exclude?.length) flags.push(`--exclude=${options.exclude.join(',')}`);
  if (options.allowLogin) flags.push('--allow-login');
  if (options.model) flags.push(`--model=${options.model}`);
  if (options.browserProfile) flags.push(`--browser-profile=${options.browserProfile}`);
  if (options.timeoutSeconds !== undefined) flags.push(`--timeout=${options.timeoutSeconds}`);
  if (options.stream) flags.push('--stream');
  if (options.incognito) flags.push('--incognito');
  switch (options.modality) {
    case 'instant':
      flags.push('--instant');
      break;
    case 'deep-think':
      flags.push('--deep-think');
      break;
    case 'deep-research':
      flags.push('--deep-research');
      break;
    default:
      break;
  }
  return flags;
}

/** Spawn a process, capturing stdout and letting stderr through to the user. */
function run(command: string, args: string[]): Promise<{ code: number; stdout: string }> {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { stdio: ['ignore', 'pipe', 'inherit'] });
    let stdout = '';
    child.stdout.on('data', chunk => {
      stdout += String(chunk);
    });
    child.on('error', err =>
      reject(new Error(`failed to run \`${command} ${args.join(' ')}\`: ${err.message}`)),
    );
    child.on('close', code => resolve({ code: code ?? 1, stdout }));
  });
}

/** Run an `ah` sub-tool, resolving with its stdout or rejecting on failure. */
export async function runAh(args: string[]): Promise<string> {
  const { code, stdout } = await run(ahBinary(), args);
  if (code !== 0) {
    throw new Error(`\`ah ${args.join(' ')}\` exited ${code}`);
  }
  return stdout;
}

/**
 * Ask the configured providers a question and return every provider's answer.
 *
 * The prompt goes through a temp file rather than argv: generation prompts
 * carry whole feature catalogs and specification suites, and every platform
 * has an argv length limit that a real catalog will exceed.
 */
export async function ask(prompt: string, options: AskOptions = {}): Promise<ProviderResult[]> {
  const promptFile = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'ah-ask-')), 'prompt.md');
  fs.writeFileSync(promptFile, prompt, 'utf8');

  try {
    const { code, stdout } = await run(ahBinary(), [
      'ask',
      '--json',
      `--prompt-file=${promptFile}`,
      ...askFlags(options),
    ]);

    let parsed: { results?: ProviderResult[] };
    try {
      parsed = JSON.parse(stdout) as { results?: ProviderResult[] };
    } catch {
      throw new Error(
        code === 0
          ? `\`ah ask\` returned output that is not JSON:\n${stdout.slice(0, 500)}`
          : `\`ah ask\` exited ${code} without a JSON result`,
      );
    }
    return parsed.results ?? [];
  } finally {
    fs.rmSync(path.dirname(promptFile), { recursive: true, force: true });
  }
}

/**
 * The first provider answer that carries content.
 *
 * Fan-out is a redundancy strategy, not a merge strategy: one good answer is
 * the deliverable and the rest are insurance. When every provider failed, the
 * error names each one, because "no answer" with a silent cause is the most
 * expensive failure a long campaign can have.
 */
export function firstSuccessful(results: ProviderResult[], what: string): ProviderResult {
  const usable = results.find(
    result => !result.error && typeof result.content === 'string' && result.content.trim() !== '',
  );
  if (usable) return usable;

  if (results.length === 0) {
    throw new Error(
      `No provider answered while generating ${what}.\n\n` +
        'To set up a browser profile:\n  ah browser-profiles create default && ah browser-profiles login\n' +
        'To use local agents:\n  add --only-agents\n' +
        'To allow managed login acquisition:\n  add --allow-login',
    );
  }
  const reasons = results
    .map(result => `  - ${result.provider}: ${result.error ?? 'empty response'}`)
    .join('\n');
  throw new Error(`Every provider failed while generating ${what}:\n${reasons}`);
}

/** The provider fan-out, as a value a pipeline can be handed. */
export type AskFn = (prompt: string, options?: AskOptions) => Promise<ProviderResult[]>;

/**
 * The outside world a generation pipeline touches.
 *
 * Passing it in rather than importing it means a pipeline can be exercised
 * end to end against a scripted provider — which is how the mocked-provider
 * pipeline tests work without a browser, a login, or a network.
 */
export interface LoopDeps {
  ask: AskFn;
  runAh: (args: string[]) => Promise<string>;
}

/** The real implementations, used whenever a loop runs for real. */
export const defaultDeps: LoopDeps = { ask, runAh };

/** Ask, then take the first usable answer. */
export async function askOne(
  prompt: string,
  what: string,
  options: AskOptions = {},
  deps: LoopDeps = defaultDeps,
): Promise<ProviderResult> {
  return firstSuccessful(await deps.ask(prompt, options), what);
}

/** Read the provider-selection options a loop was invoked with. */
export function askOptionsFromFlags(
  flagString: (name: string, fallback: string) => string,
  flagOptional: (name: string) => string | undefined,
  flagBool: (name: string) => boolean,
  flagList: (name: string) => string[],
): AskOptions {
  const modality: AskOptions['modality'] = flagBool('instant')
    ? 'instant'
    : flagBool('deep-think')
      ? 'deep-think'
      : 'deep-research';

  const options: AskOptions = {
    all: flagBool('all'),
    withAgents: flagBool('with-agents'),
    onlyAgents: flagBool('only-agents'),
    allowLogin: flagBool('allow-login'),
    include: flagList('include'),
    exclude: flagList('exclude'),
    modality,
  };

  const service = flagOptional('service');
  if (service) options.service = service;
  const model = flagOptional('model');
  if (model) options.model = model;
  const browserProfile = flagOptional('browser-profile');
  if (browserProfile) options.browserProfile = browserProfile;
  const timeout = flagOptional('timeout');
  if (timeout) options.timeoutSeconds = Number(timeout);
  // `--stream` / `--no-stream` arrive as an explicit choice or not at all.
  if (flagString('stream', '') !== '' || flagBool('stream')) options.stream = true;

  return options;
}
