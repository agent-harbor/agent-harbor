/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Command, Option } from 'commander';

export * from './args.js';
export * from './conformance.js';
export * from './features.js';
export * from './guardrails.js';
export * from './ledger.js';
export * from './manager-journal.js';
export * from './milestones.js';
export * from './naming.js';
export * from './plan.js';
export * from './refinement-cli.js';
export * from './template.js';
export * from './graph.js';

export interface WorkflowOptions {
  name: string;
  description: string;
  version?: string;
}

export type CompletionHook = (current: string) => Promise<string[]>;

export interface AddOptionOptions {
  /** Shell-completion candidates for this option's value. */
  completion?: CompletionHook;
  /**
   * Accept the flag more than once and collect every value into an array.
   * Without this, commander keeps only the last occurrence — which silently
   * drops values for repeatable flags such as `--tracks` or `--related-spec`.
   */
  repeatable?: boolean;
}

/** Collect repeated option values instead of overwriting them. */
function collect(value: string, previous: string[] | undefined): string[] {
  return previous ? previous.concat([value]) : [value];
}

export class Workflow {
  private program: Command;
  private completionHooks: Map<string, CompletionHook> = new Map();

  constructor(options: WorkflowOptions) {
    this.program = new Command();
    this.program
      .name(options.name)
      .description(options.description)
      .version(options.version || '0.1.0');
  }

  /**
   * Registers a CLI option with an optional autocompletion hook for file paths
   * or dynamic workspace resources.
   *
   * The third parameter accepts either a bare completion hook (the historical
   * shape) or an options object.
   */
  public addOption(
    flags: string,
    description: string,
    hookOrOptions?: CompletionHook | AddOptionOptions,
  ): this {
    const opts: AddOptionOptions =
      typeof hookOrOptions === 'function' ? { completion: hookOrOptions } : (hookOrOptions ?? {});

    const option = new Option(flags, description);
    if (opts.repeatable) {
      option.argParser(collect);
    }
    this.program.addOption(option);

    if (opts.completion) {
      // Extract the long flag name (e.g. --loop -> loop)
      const match = flags.match(/--([a-zA-Z0-9-]+)/);
      if (match) {
        this.completionHooks.set(match[1], opts.completion);
      }
    }
    return this;
  }

  /**
   * Registers a positional argument with an optional completion hook.
   */
  public addArgument(name: string, description: string, completionHook?: CompletionHook): this {
    this.program.argument(`[${name}]`, description);
    if (completionHook) {
      this.completionHooks.set(name, completionHook);
    }
    return this;
  }

  /**
   * Generates shell completion candidates based on registered hooks.
   */
  public async complete(argName: string, current: string): Promise<string[]> {
    const hook = this.completionHooks.get(argName);
    return hook ? await hook(current) : [];
  }

  /**
   * Parse the process arguments.
   *
   * Returns the parsed options merged with the declared positionals (each under
   * its declared name) plus the raw `positional` array.
   *
   * Note on negatable flags: commander folds `--no-x` into the `x` key, so a
   * pair like `--stream` / `--no-stream` surfaces as a tri-state —
   * `undefined` (neither given), `true`, or `false`. Callers that forward flags
   * onward must test against `true`/`false` explicitly rather than truthiness,
   * otherwise the negative form is silently dropped.
   */
  public parse(argv: string[]): Record<string, unknown> {
    this.program.parse(argv);
    const opts = this.program.opts();
    const positional = this.program.args;

    const result: Record<string, unknown> = { ...opts, positional };
    this.program.registeredArguments.forEach((arg, index) => {
      // A positional fills its slot only when no option of the same name was
      // given. Workflows that accept a value both ways (`--milestones M1` and a
      // bare `M1`) must let the explicit flag win.
      if (positional[index] !== undefined && result[arg.name()] === undefined) {
        result[arg.name()] = positional[index];
      }
    });

    return result;
  }

  /**
   * Emits a @run-script directive to yield control to a rigid loop script.
   */
  public emitRunScript(scriptPath: string, args: string[] = []): void {
    console.log(`@run-script ${[scriptPath, ...args.map(quoteArg)].join(' ')}`);
  }

  /**
   * Emits a @spawn-script directive to launch a script concurrently.
   */
  public emitSpawnScript(scriptPath: string, args: string[] = []): void {
    console.log(`@spawn-script ${[scriptPath, ...args.map(quoteArg)].join(' ')}`);
  }
}

/**
 * Quote a single argument for a `@run-script` / `@spawn-script` directive.
 *
 * The engine-side tokenizer (`crates/ah-cli/src/exec_cmd.rs`) treats a
 * backslash as an escape only inside double quotes, and understands `\"` and
 * `\\`. Anything containing whitespace, a quote, or a backslash is therefore
 * wrapped and escaped; everything else is passed through verbatim so paths and
 * `--flag=value` pairs stay readable in the log. A newline is written as `\n`:
 * the directive is a single stdout line, and a raw line break inside an
 * argument ended it there, dropping every argument after it.
 */
export function quoteArg(arg: string): string {
  if (arg.length > 0 && !/[\s"'\\]/.test(arg)) {
    return arg;
  }
  const escaped = arg.replace(/\\/g, '\\\\').replace(/"/g, '\\"').replace(/\r?\n/g, '\\n');
  return `"${escaped}"`;
}
