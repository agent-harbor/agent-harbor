import { Command, Option } from 'commander';

export interface WorkflowOptions {
  name: string;
  description: string;
  version?: string;
}

export type CompletionHook = (current: string) => Promise<string[]>;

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
   */
  public addOption(
    flags: string,
    description: string,
    completionHook?: CompletionHook
  ): this {
    const option = new Option(flags, description);
    this.program.addOption(option);
    
    if (completionHook) {
      // Extract the long flag name (e.g. --loop -> loop)
      const match = flags.match(/--([a-zA-Z0-9-]+)/);
      if (match) {
        this.completionHooks.set(match[1], completionHook);
      }
    }
    return this;
  }

  /**
   * Registers a positional argument with an optional completion hook.
   */
  public addArgument(
    name: string,
    description: string,
    completionHook?: CompletionHook
  ): this {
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
    if (this.completionHooks.has(argName)) {
      return await this.completionHooks.get(argName)!(current);
    }
    return [];
  }

  /**
   * Parse the process arguments.
   */
  public parse(argv: string[]): Record<string, any> {
    this.program.parse(argv);
    const opts = this.program.opts();
    const args = this.program.args;
    // Map positionals to their names if tracked
    const result: Record<string, any> = { ...opts, positional: args };
    
    // We can extract the names from the registered arguments.
    // @ts-expect-error - access private commander property
    const registeredArgs = this.program._args || [];
    registeredArgs.forEach((arg: any, index: number) => {
      if (args[index] !== undefined) {
        result[arg.name()] = args[index];
      }
    });

    return result;
  }

  /**
   * Emits a @run-script directive to yield control to a rigid loop script.
   */
  public emitRunScript(scriptPath: string): void {
    console.log(`@run-script ${scriptPath}`);
  }

  /**
   * Emits a @spawn-script directive to launch a script concurrently.
   */
  public emitSpawnScript(scriptPath: string): void {
    console.log(`@spawn-script ${scriptPath}`);
  }
}
