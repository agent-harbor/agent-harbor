/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The provider fan-out the generation and refinement loops are built on.
 *
 * The loops decide *what* to ask and *what to do with the answer*. They must
 * never decide *how* a provider is reached: which browser profile is
 * authenticated, whether a login has to be re-acquired, how a third-party
 * agent's session is driven, and which proxy its API traffic is pinned to are
 * all server-side concerns. So this module is one call —
 * `sdk.ask()` → `POST /api/v1/ask` — and the daemon does the rest.
 *
 * That is the whole reason the loop bodies can live in ah-lib and be
 * overridden: everything above the fan-out (which documents to generate, in
 * what order, from which template, validated how, written where) is
 * orchestration an operator can change, and nothing below it is reachable from
 * here even by accident. No credential is read, passed, or seen by this file.
 */

import { spawn } from 'child_process';
import { sdk, type AskProviderResult, type JsonSchema } from '@agent-harbor/sdk';

/** One provider's answer. The SDK's wire shape, re-exported for the loops. */
export type ProviderResult = AskProviderResult;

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
  /**
   * The shape the answer must have.
   *
   * The SERVER asks for it, validates every answer against it, and reports a
   * provider that could not comply through that result's `error`. A loop that
   * declares one reads `result.value` instead of parsing prose — which is the
   * point: a loop that parses free text eventually mis-parses it, silently, in
   * the direction that lets the campaign proceed.
   */
  schema?: JsonSchema;
  /** Times a non-conforming provider is re-asked with the errors fed back. */
  schemaRepairAttempts?: number;
}

/**
 * A structured answer, or a stated reason there is none.
 *
 * Deliberately NOT `T | undefined`. "The provider answered with an empty list"
 * and "no provider produced a readable answer" are different facts, and a type
 * that flattens them is exactly how an unreadable verdict comes to read as a
 * clean one.
 */
export type StructuredOutcome<T> =
  | { readonly kind: 'value'; readonly provider: string; readonly value: T }
  | { readonly kind: 'unreadable'; readonly reason: string };

/** The `ah` executable to shell out to for the rigid sub-tools. */
export function ahBinary(): string {
  return process.env.AH_BIN ?? 'ah';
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

/**
 * Run an `ah` sub-tool, resolving with its stdout or rejecting on failure.
 *
 * Still a subprocess, and correctly so: these are the rigid, side-effecting
 * tools a loop composes (`ah bundle`, `ah repo …`). They touch the workspace,
 * not a provider, so they carry no credential and need no server round-trip.
 */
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
 * The prompt travels in a request body rather than argv: generation prompts
 * carry whole feature catalogs and specification suites, and every platform has
 * an argv length limit a real catalog will exceed.
 */
export async function ask(prompt: string, options: AskOptions = {}): Promise<ProviderResult[]> {
  const response = await sdk.ask({
    prompt,
    ...(options.service !== undefined ? { service: options.service } : {}),
    ...(options.all !== undefined ? { all: options.all } : {}),
    ...(options.withAgents !== undefined ? { withAgents: options.withAgents } : {}),
    ...(options.onlyAgents !== undefined ? { onlyAgents: options.onlyAgents } : {}),
    ...(options.include?.length ? { include: options.include } : {}),
    ...(options.exclude?.length ? { exclude: options.exclude } : {}),
    ...(options.allowLogin !== undefined ? { allowLogin: options.allowLogin } : {}),
    ...(options.model !== undefined ? { model: options.model } : {}),
    ...(options.browserProfile !== undefined ? { browserProfile: options.browserProfile } : {}),
    ...(options.timeoutSeconds !== undefined ? { timeoutSeconds: options.timeoutSeconds } : {}),
    ...(options.stream !== undefined ? { stream: options.stream } : {}),
    ...(options.modality !== undefined ? { modality: options.modality } : {}),
    ...(options.incognito !== undefined ? { incognito: options.incognito } : {}),
    ...(options.schema !== undefined ? { schema: options.schema } : {}),
    ...(options.schemaRepairAttempts !== undefined
      ? { schemaRepairAttempts: options.schemaRepairAttempts }
      : {}),
  });
  return response.results;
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
 * pipeline tests work without a daemon, a browser, a login, or a network.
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

/**
 * Ask for an answer of a DECLARED shape, and say plainly when there is none.
 *
 * The difference from {@link askOne} is the failure mode, and it is the whole
 * reason this exists. `askOne` throws when no provider produced usable content,
 * which is right for a generation step: there is no document, so there is
 * nothing to do but stop. It is wrong for a GATE signal. A reviewer whose
 * verdict could not be read has not certified anything, and the campaign must
 * carry that fact into the round's record rather than aborting — or, far worse,
 * treating the silence as agreement.
 *
 * Validation happens on the server (`POST /api/v1/ask` with a `schema`), using
 * the one validator `submitResult` also uses, so a document accepted here
 * cannot be refused there.
 */
export async function askStructured<T>(
  prompt: string,
  what: string,
  schema: JsonSchema,
  options: AskOptions = {},
  deps: LoopDeps = defaultDeps,
): Promise<StructuredOutcome<T>> {
  let results: ProviderResult[];
  try {
    results = await deps.ask(prompt, { ...options, schema });
  } catch (err) {
    // The ask could not be ATTEMPTED — no engine, no provider, a ceiling
    // reached. That is not a verdict either, so it is reported as unreadable
    // rather than thrown: the caller decides whether a missing signal stops the
    // campaign, and for a gate signal it must not silently pass it.
    return { kind: 'unreadable', reason: `${what} could not be asked: ${(err as Error).message}` };
  }

  for (const result of results) {
    if (result.error) continue;
    if (result.value === undefined || result.value === null) continue;
    return { kind: 'value', provider: result.provider, value: result.value as T };
  }

  if (results.length === 0) {
    return { kind: 'unreadable', reason: `no provider answered while producing ${what}` };
  }
  const reasons = results
    .map(result => `${result.provider}: ${result.error ?? 'answered outside the declared shape'}`)
    .join('; ');
  return {
    kind: 'unreadable',
    reason: `no provider produced ${what} in the declared shape (${reasons})`,
  };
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
