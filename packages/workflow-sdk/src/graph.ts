/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Typed graph constructors — `specs/Graph-Workflows.md` §"Graph definition
 * and builder", milestone GW3.
 *
 * A builder program composes nodes with these functions and calls
 * {@link defineGraph}; the result is `WorkflowDefinition` DATA plus a separate
 * layout. Constructing a graph executes nothing: no task, session, script or
 * request. JSON is the definition — {@link compileGraph} validates it with the
 * shared SDK's port of the server's validator and serializes the canonical
 * semantic graph (whose digest is its execution identity) apart from its
 * layout, and {@link writeGraph} writes `workflow.graph.json` and
 * `workflow.layout.json` for an authoring workspace.
 *
 * **Closures are not expressions.** Every place that takes an expression
 * takes an {@link Expr} built by {@link ref}, {@link eq}, … or a JSON value
 * (taken as a literal). A function — or anything else JSON cannot carry: a
 * symbol, a bigint, `undefined` in a list, a non-finite number, a class
 * instance, a cycle — is reported as an `unserializable` diagnostic naming
 * its node and field, and {@link defineGraph} rejects with {@link GraphBuildError}
 * rather than emit a graph that would silently drop it. The one callback a
 * constructor accepts, a {@link forEach} body builder, runs once, during
 * construction, and only its returned node is kept.
 *
 * **Typed ports.** A node declared with an `outputSchema` carries the
 * TypeScript type that schema describes, so `node.out('commitsAhead')` is
 * checked against the schema at compile time, and the validator checks the
 * same path against the same schema at validation time.
 */

import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

import {
  ScriptAssetError,
  WORKFLOW_GRAPH_SCHEMA_VERSION,
  bytesDigest,
  canonicalWorkflowDefinition,
  canonicalWorkflowLayout,
  inferScriptInterpreter,
  readScriptAsset,
  sortDiagnostics,
  validateWorkflowDefinition,
  validateWorkflowLayout,
  type GraphDiagnostic,
  type GraphValidationContext,
  type InferSchema,
  type JsonSchema,
  type RequiredFeature,
  type ScriptInterpreter,
  type SubSessionRole,
  type WorkflowDefinition,
  type WorkflowLayout,
} from '@agent-harbor/sdk';

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

const EXPR = Symbol('agent-harbor.graph.expr');
const NODE = Symbol('agent-harbor.graph.node');

/** A JSON value: what a literal, a schema or an extension payload may hold. */
export type JsonValue =
  | null
  | boolean
  | number
  | string
  | JsonValue[]
  | { [key: string]: JsonValue };

/**
 * A pure expression of the versioned operator vocabulary. `T` is the type the
 * expression evaluates to, as far as the builder knows it.
 */
export interface Expr<T = unknown> {
  readonly [EXPR]: true;
  readonly op: string;
  /** Operands as the author passed them; materialized by {@link defineGraph}. */
  readonly operands: Readonly<Record<string, unknown>>;
  /** Phantom: the evaluated type. */
  readonly __type?: T;
}

/**
 * An expression, or a JSON value taken as a literal. Any expression is
 * accepted in any slot: whether a test is boolean or a deadline a string is
 * decided against the declared schemas by the validator, which sees types the
 * builder cannot (a reference's port). What this type does rule out at compile
 * time is a closure.
 */
export type ExprInput = Expr | JsonValue;

function expr<T>(op: string, operands: Record<string, unknown>): Expr<T> {
  return { [EXPR]: true, op, operands } as Expr<T>;
}

function isExpr(value: unknown): value is Expr {
  return (
    typeof value === 'object' && value !== null && (value as { [EXPR]?: unknown })[EXPR] === true
  );
}

/** A reference: `input.<path>`, `state.<name>`, a loop variable, or `<nodeId>.<path>`. */
export function ref<T = unknown>(path: string): Expr<T> {
  return expr<T>('ref', { path });
}

/** `input.<path>` — a field of the workflow's input. */
export function inputRef<T = unknown>(path: string): Expr<T> {
  return ref<T>(`input.${path}`);
}

/** `state.<name>` — a carried value of an enclosing {@link repeatUntil}. */
export function stateRef<T = unknown>(name: string): Expr<T> {
  return ref<T>(`state.${name}`);
}

/** A literal value. Needed only for an object with an `op` key, which would otherwise read as an expression. */
export function literal<T extends JsonValue>(value: T): Expr<T> {
  return expr<T>('literal', { value });
}

export const eq = (left: ExprInput, right: ExprInput): Expr<boolean> => expr('eq', { left, right });
export const ne = (left: ExprInput, right: ExprInput): Expr<boolean> => expr('ne', { left, right });
export const lt = (left: ExprInput, right: ExprInput): Expr<boolean> => expr('lt', { left, right });
export const le = (left: ExprInput, right: ExprInput): Expr<boolean> => expr('le', { left, right });
export const gt = (left: ExprInput, right: ExprInput): Expr<boolean> => expr('gt', { left, right });
export const ge = (left: ExprInput, right: ExprInput): Expr<boolean> => expr('ge', { left, right });
export const and = (...args: ExprInput[]): Expr<boolean> => expr('and', { args });
export const or = (...args: ExprInput[]): Expr<boolean> => expr('or', { args });
export const not = (arg: ExprInput): Expr<boolean> => expr('not', { arg });
export const exists = (path: string): Expr<boolean> => expr('exists', { path });
export const length = (arg: ExprInput): Expr<number> => expr('length', { arg });

// ---------------------------------------------------------------------------
// Typed ports
// ---------------------------------------------------------------------------

type Prev = [never, 0, 1, 2, 3, 4];

/**
 * Every dotted path into a value of type `T` (to a depth of five), with array
 * indices as numbers. A value of unknown shape admits any path.
 */
export type PortPath<T, D extends number = 5> = [D] extends [never]
  ? string
  : unknown extends T
    ? string
    : T extends readonly (infer E)[]
      ? `${number}` | `${number}.${PortPath<E, Prev[D]>}`
      : T extends object
        ? string extends keyof T
          ? string
          : {
              [K in keyof T & string]: K | `${K}.${PortPath<NonNullable<T[K]>, Prev[D]>}`;
            }[keyof T & string]
        : never;

/** A layout position for a node, kept in the layout, never in the definition. */
export interface Position {
  x: number;
  y: number;
}

/** A node of a graph under construction. `O` is the type of its result. */
export class GraphNode<O = unknown> {
  readonly [NODE] = true;

  /** @internal */
  constructor(
    readonly kind: string,
    readonly id: string,
    /** @internal Fields as the author passed them. */
    readonly fields: Readonly<Record<string, unknown>>,
    /** @internal */
    readonly layout: { position?: Position; collapsed?: boolean } = {},
  ) {}

  /** A reference to this node's result, or to a declared path inside it. */
  out(): Expr<O>;
  out<P extends PortPath<O>>(path: P): Expr<unknown>;
  out(path?: string): Expr<unknown> {
    return ref(path === undefined ? this.id : `${this.id}.${path}`);
  }
}

function isNode(value: unknown): value is GraphNode {
  return value instanceof GraphNode;
}

/** Options every node constructor takes. */
export interface NodeOptions {
  /** Where the node sits in the editor: layout, not semantics. */
  position?: Position;
}

/** Options of a node with a body an editor can collapse. */
export interface ContainerOptions extends NodeOptions {
  collapsed?: boolean;
}

interface OperationOptions<S extends JsonSchema> extends NodeOptions {
  input?: Record<string, ExprInput>;
  outputSchema?: S;
}

function layoutOf(options: { position?: Position; collapsed?: boolean } | undefined): {
  position?: Position;
  collapsed?: boolean;
} {
  const out: { position?: Position; collapsed?: boolean } = {};
  if (options?.position !== undefined) out.position = options.position;
  if (options?.collapsed !== undefined) out.collapsed = options.collapsed;
  return out;
}

function pick(options: object | undefined, keys: string[]): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (options === undefined) return out;
  for (const key of keys) {
    const value = (options as Record<string, unknown>)[key];
    if (value !== undefined) out[key] = value;
  }
  return out;
}

// ---------------------------------------------------------------------------
// Node constructors
// ---------------------------------------------------------------------------

export interface SessionOptions<S extends JsonSchema> extends OperationOptions<S> {
  role: SubSessionRole | 'synthesizer';
  /**
   * A fixed prompt, or an expression computing one when the node is admitted
   * — typically `someScript.out('prompt')`, a prompt a script rendered from
   * what the run has produced so far. A computed prompt must be a string; an
   * unknown one holds the node until it is known.
   */
  prompt: string | Expr;
  requires?: RequiredFeature[];
  tier?: string;
}

/** An agent session of `role` with typed inputs and a typed result. */
export function session<const S extends JsonSchema = JsonSchema>(
  id: string,
  options: SessionOptions<S>,
): GraphNode<InferSchema<S>> {
  return new GraphNode(
    'session',
    id,
    pick(options, ['role', 'prompt', 'input', 'outputSchema', 'requires', 'tier']),
    layoutOf(options),
  );
}

export interface ScriptOptions<S extends JsonSchema> extends OperationOptions<S> {
  description?: string;
  /** Overrides the interpreter the asset's extension implies. */
  interpreter?: ScriptInterpreter;
}

/**
 * A packaged script, run as an opaque node: its internal control flow is not
 * part of the graph. `asset` is a path under the graph's asset root; it is
 * pinned by digest when the graph is defined.
 */
export function script<const S extends JsonSchema = JsonSchema>(
  id: string,
  asset: string,
  options: ScriptOptions<S> = {},
): GraphNode<InferSchema<S>> {
  return new GraphNode(
    'script',
    id,
    { asset, ...pick(options, ['description', 'input', 'outputSchema', 'interpreter']) },
    layoutOf(options),
  );
}

/** A pinned registry revision: `{name, revision}` or `'name@revision'`. */
export type WorkflowTarget = { name: string; revision: string } | `${string}@${string}`;

/** Invoke a pinned reusable workflow revision with typed arguments. */
export function workflow<const S extends JsonSchema = JsonSchema>(
  id: string,
  target: WorkflowTarget,
  options: OperationOptions<S> = {},
): GraphNode<InferSchema<S>> {
  let reference: unknown = target;
  if (typeof target === 'string') {
    const at = target.lastIndexOf('@');
    reference =
      at < 0 ? { name: target } : { name: target.slice(0, at), revision: target.slice(at + 1) };
  }
  return new GraphNode(
    'workflow',
    id,
    { workflow: reference, ...pick(options, ['input', 'outputSchema']) },
    layoutOf(options),
  );
}

/** Perform a registered integration action. */
export function action<const S extends JsonSchema = JsonSchema>(
  id: string,
  name: string,
  options: OperationOptions<S> = {},
): GraphNode<InferSchema<S>> {
  return new GraphNode(
    'action',
    id,
    { action: name, ...pick(options, ['input', 'outputSchema']) },
    layoutOf(options),
  );
}

/**
 * Run a registered observation. Its result may be unknown (the observation
 * failed); a condition on it then waits or blocks — it never takes the false
 * branch — so test the declared result, not whether it {@link exists}.
 */
export function observe<const S extends JsonSchema = JsonSchema>(
  id: string,
  observation: string,
  options: OperationOptions<S> = {},
): GraphNode<InferSchema<S>> {
  return new GraphNode(
    'observe',
    id,
    { observation, ...pick(options, ['input', 'outputSchema']) },
    layoutOf(options),
  );
}

/** Steps run in order; each step sees the results of the steps before it. */
export function sequence(
  id: string,
  steps: GraphNode[],
  options: ContainerOptions = {},
): GraphNode<never> {
  return new GraphNode('sequence', id, { steps }, layoutOf(options));
}

export interface ConditionOptions extends ContainerOptions {
  whenTrue?: GraphNode;
  whenFalse?: GraphNode;
}

/** Select a branch on a boolean test. An unknown test waits or blocks; it never selects `whenFalse`. */
export function condition(
  id: string,
  test: ExprInput,
  options: ConditionOptions,
): GraphNode<never> {
  return new GraphNode(
    'condition',
    id,
    { test, ...pick(options, ['whenTrue', 'whenFalse']) },
    layoutOf(options),
  );
}

export type JoinPolicy =
  | { mode: 'all'; onFailed?: 'fail' | 'exclude' }
  | { mode: 'any' }
  | { mode: 'quorum'; count: number; onFailed?: 'fail' | 'exclude' };

export interface ParallelOptions extends ContainerOptions {
  /** Default: all branches, and a failed branch fails the join. */
  join?: JoinPolicy;
}

/** Fan out; join all, any, or a quorum. Only an all-and-fail join makes the branches' results visible after it. */
export function parallel(
  id: string,
  branches: GraphNode[],
  options: ParallelOptions = {},
): GraphNode<never> {
  return new GraphNode(
    'parallel',
    id,
    { branches, join: options.join ?? { mode: 'all' } },
    layoutOf(options),
  );
}

/** The loop variable of a {@link forEach} body. */
export class LoopVar<T = unknown> {
  constructor(readonly name: string) {}

  /** The current item, or a path inside it. */
  ref(): Expr<T>;
  ref<P extends PortPath<T>>(path: P): Expr<unknown>;
  ref(path?: string): Expr<unknown> {
    return ref(path === undefined ? this.name : `${this.name}.${path}`);
  }
}

export interface ForEachOptions<T> extends ContainerOptions {
  items: ExprInput;
  /** The loop variable's name. */
  as: string;
  /** The dotted path inside each item that is its stable key. */
  itemKey: string;
  /** The body, or a builder run ONCE, at construction, with the loop variable. */
  body: GraphNode | ((item: LoopVar<T>) => GraphNode);
  maxConcurrency?: number;
}

/** Instantiate a body per item, keyed by each item's stable key, with bounded concurrency. */
export function forEach<T = unknown>(id: string, options: ForEachOptions<T>): GraphNode<never> {
  const body =
    typeof options.body === 'function' ? options.body(new LoopVar<T>(options.as)) : options.body;
  return new GraphNode(
    'forEach',
    id,
    {
      items: options.items,
      as: options.as,
      itemKey: options.itemKey,
      body,
      ...pick(options, ['maxConcurrency']),
    },
    layoutOf(options),
  );
}

export interface WaitOptions extends NodeOptions {
  timeoutSeconds?: number;
}

function waitNode<O>(
  id: string,
  until: Record<string, unknown>,
  options: WaitOptions,
): GraphNode<O> {
  return new GraphNode<O>(
    'wait',
    id,
    { until, ...pick(options, ['timeoutSeconds']) },
    layoutOf(options),
  );
}

/** Suspend until a durable deadline (an RFC 3339 instant). */
export function waitForDeadline(id: string, at: ExprInput, options: WaitOptions = {}): GraphNode {
  return waitNode(id, { on: 'deadline', at }, options);
}

/** Suspend until an event of `event` (optionally with this correlation key) is delivered. */
export function waitForEvent(
  id: string,
  event: string,
  options: WaitOptions & { correlation?: ExprInput } = {},
): GraphNode {
  const until: Record<string, unknown> = { on: 'event', event };
  if (options.correlation !== undefined) until['correlation'] = options.correlation;
  return waitNode(id, until, options);
}

/** Suspend until another node — typically in a concurrent branch — completes; its result is this node's. */
export function waitForNode<O>(
  id: string,
  node: GraphNode<O> | string,
  options: WaitOptions = {},
): GraphNode<O> {
  return waitNode<O>(
    id,
    { on: 'operation', node: typeof node === 'string' ? node : node.id },
    options,
  );
}

/** Suspend until a person answers `question`. */
export function waitForHuman(
  id: string,
  question: string,
  options: WaitOptions = {},
): GraphNode<string> {
  return waitNode<string>(id, { on: 'humanResponse', question }, options);
}

/** A value carried from one iteration of a {@link repeatUntil} to the next. */
export interface Carried {
  name: string;
  initial: ExprInput;
  next: ExprInput;
}

export interface RepeatUntilOptions extends ContainerOptions {
  body: GraphNode;
  /** Tested after each round; the loop converges only when it is true. */
  until: ExprInput;
  /** Exhaustion blocks the loop; it never counts as convergence. */
  maxIterations: number;
  carried?: Carried[];
}

/** Run a body in rounds until its completion predicate holds, checkpointing each round. */
export function repeatUntil(id: string, options: RepeatUntilOptions): GraphNode<never> {
  return new GraphNode(
    'repeatUntil',
    id,
    {
      body: options.body,
      until: options.until,
      maxIterations: options.maxIterations,
      ...pick(options, ['carried']),
    },
    layoutOf(options),
  );
}

/** A node of a kind this schema version does not define, preserved untouched. */
export function extension(
  id: string,
  name: string,
  version: string,
  options: NodeOptions & { payload?: JsonValue } = {},
): GraphNode {
  return new GraphNode(
    'extension',
    id,
    { extension: name, version, ...pick(options, ['payload']) },
    layoutOf(options),
  );
}

// ---------------------------------------------------------------------------
// Definition
// ---------------------------------------------------------------------------

/** A builder failure: values a definition cannot carry, or (from {@link compileGraph}) validation diagnostics. */
export class GraphBuildError extends Error {
  override readonly name = 'GraphBuildError';

  constructor(readonly diagnostics: GraphDiagnostic[]) {
    super(
      `${diagnostics.length} problem(s) building the workflow graph; first: ` +
        (diagnostics[0]
          ? `${diagnostics[0].code} at '${diagnostics[0].field}': ${diagnostics[0].message}`
          : 'none'),
    );
  }
}

export interface GraphSpec {
  id: string;
  /** Default: the schema version this SDK writes. */
  schemaVersion?: number;
  description?: string;
  inputSchema?: JsonSchema;
  outputSchema?: JsonSchema;
  body: GraphNode;
  output?: ExprInput;
  /** Explicit asset references; script assets not listed here are pinned from `assetRoot`. */
  assets?: WorkflowDefinition['assets'];
  /** Where script assets are read from to pin them. */
  assetRoot?: string;
  policies?: {
    completion?:
      | { kind: 'outputPredicate'; predicate: ExprInput }
      | { kind: 'commandGate'; gate: string };
    resources?: NonNullable<WorkflowDefinition['policies']>['resources'];
  };
  /** Layout entries; they override node `position`s. */
  layout?: WorkflowLayout;
}

/** A defined graph: the semantic definition, its separate layout, and the bytes of its pinned assets. */
export interface WorkflowGraph {
  definition: WorkflowDefinition;
  layout: WorkflowLayout;
  /** Asset path → the bytes pinned in `definition.assets`. */
  assets: ReadonlyMap<string, Uint8Array>;
}

/**
 * Materialize a builder program's nodes into a definition and a layout, and
 * pin its script assets (asynchronously: they are read from `assetRoot` by
 * the SDK's {@link readScriptAsset}, which never reads outside it). Rejects
 * with {@link GraphBuildError} when a value cannot be serialized (a closure,
 * …) or an asset cannot be pinned; does NOT validate — {@link validateGraph}
 * and {@link compileGraph} do.
 */
export async function defineGraph(spec: GraphSpec): Promise<WorkflowGraph> {
  const m = new Materializer();
  const definition: Record<string, unknown> = {
    id: spec.id,
    schemaVersion: spec.schemaVersion ?? WORKFLOW_GRAPH_SCHEMA_VERSION,
  };
  if (spec.description !== undefined)
    definition['description'] = m.json(spec.description, 'description', undefined);
  if (spec.inputSchema !== undefined)
    definition['inputSchema'] = m.json(spec.inputSchema, 'inputSchema', undefined);
  if (spec.outputSchema !== undefined)
    definition['outputSchema'] = m.json(spec.outputSchema, 'outputSchema', undefined);
  definition['body'] = m.node(spec.body, 'body');
  if (spec.output !== undefined)
    definition['output'] = m.expression(spec.output, 'output', undefined);
  if (spec.policies !== undefined) {
    const policies: Record<string, unknown> = {};
    const completion = spec.policies.completion;
    if (completion !== undefined) {
      policies['completion'] =
        completion.kind === 'outputPredicate'
          ? {
              kind: 'outputPredicate',
              predicate: m.expression(
                completion.predicate,
                'policies.completion.predicate',
                undefined,
              ),
            }
          : m.json(completion, 'policies.completion', undefined);
    }
    if (spec.policies.resources !== undefined) {
      policies['resources'] = m.json(spec.policies.resources, 'policies.resources', undefined);
    }
    definition['policies'] = policies;
  }
  const assets = await m.pinAssets(spec.assets, spec.assetRoot);
  if (assets.refs.length > 0) definition['assets'] = assets.refs;
  if (m.diagnostics.length > 0) throw new GraphBuildError(sortDiagnostics(m.diagnostics));

  const layout: WorkflowLayout = { nodes: { ...m.positions, ...(spec.layout?.nodes ?? {}) } };
  const collapsed = [...new Set([...m.collapsed, ...(spec.layout?.collapsed ?? [])])];
  if (collapsed.length > 0) layout.collapsed = collapsed;
  return { definition: definition as unknown as WorkflowDefinition, layout, assets: assets.bytes };
}

/** Diagnostics of a defined graph: its definition, then its layout (fields prefixed `layout.`). */
export function validateGraph(
  graph: WorkflowGraph,
  context: GraphValidationContext = {},
): GraphDiagnostic[] {
  const withAssets: GraphValidationContext = { ...context, assets: context.assets ?? graph.assets };
  const diagnostics = validateWorkflowDefinition(graph.definition, withAssets);
  if (diagnostics.length > 0) return diagnostics;
  const layout = validateWorkflowLayout(graph.definition, graph.layout).map(d => ({
    ...d,
    field: d.field === '' ? 'layout' : `layout.${d.field}`,
  }));
  return sortDiagnostics([...diagnostics, ...layout]);
}

/** A validated graph, serialized: canonical semantic JSON, its digest, and the layout apart. */
export interface CompiledGraph {
  /** Canonical JSON of the definition — what the server computes for it. */
  definition: string;
  /** `sha256:` of `definition`: the execution identity. Layout is not an input. */
  digest: string;
  /** Canonical JSON of the layout. */
  layout: string;
}

/** Validate and serialize a defined graph; throws {@link GraphBuildError} with every diagnostic when invalid. */
export function compileGraph(
  graph: WorkflowGraph,
  context: GraphValidationContext = {},
): CompiledGraph {
  const diagnostics = validateGraph(graph, context);
  if (diagnostics.length > 0) throw new GraphBuildError(diagnostics);
  const { canonical, digest } = canonicalWorkflowDefinition(graph.definition);
  return { definition: canonical, digest, layout: canonicalWorkflowLayout(graph.layout) };
}

/** The files {@link writeGraph} writes into an authoring directory. */
export const GRAPH_FILE = 'workflow.graph.json';
export const LAYOUT_FILE = 'workflow.layout.json';

/** Compile a graph and write `workflow.graph.json` and `workflow.layout.json` into `directory`. */
export async function writeGraph(
  graph: WorkflowGraph,
  directory: string,
  context: GraphValidationContext = {},
): Promise<CompiledGraph> {
  const compiled = compileGraph(graph, context);
  await mkdir(directory, { recursive: true });
  await writeFile(join(directory, GRAPH_FILE), `${compiled.definition}\n`);
  await writeFile(join(directory, LAYOUT_FILE), `${compiled.layout}\n`);
  return compiled;
}

// ---------------------------------------------------------------------------
// Materialization
// ---------------------------------------------------------------------------

class Materializer {
  readonly diagnostics: GraphDiagnostic[] = [];
  readonly positions: Record<string, Position> = {};
  readonly collapsed: string[] = [];
  /** Script nodes' assets with the interpreter their node names. */
  private readonly scripts: Array<{
    path: string;
    interpreter?: ScriptInterpreter;
    field: string;
    node: string;
  }> = [];

  private unserializable(field: string, node: string | undefined, message: string): void {
    const diagnostic: GraphDiagnostic = { code: 'unserializable', field, message };
    if (node !== undefined) diagnostic.node = node;
    this.diagnostics.push(diagnostic);
  }

  /** A deep copy of a JSON value, reporting whatever JSON cannot carry. */
  json(
    value: unknown,
    field: string,
    node: string | undefined,
    seen: Set<object> = new Set(),
  ): unknown {
    switch (typeof value) {
      case 'string':
        if (/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(value)) {
          this.unserializable(field, node, 'a string with a lone surrogate is not representable');
        }
        return value;
      case 'boolean':
        return value;
      case 'number':
        if (!Number.isFinite(value))
          this.unserializable(field, node, `${value} is not a JSON number`);
        return value;
      case 'function':
        this.unserializable(
          field,
          node,
          'a closure is not serializable; build expressions with ref/eq/and/… and pass JSON values as literals',
        );
        return null;
      case 'undefined':
        this.unserializable(field, node, 'undefined is not a JSON value');
        return null;
      case 'symbol':
      case 'bigint':
        this.unserializable(field, node, `a ${typeof value} is not a JSON value`);
        return null;
      default:
        break;
    }
    if (value === null) return null;
    const object = value as object;
    if (seen.has(object)) {
      this.unserializable(field, node, 'a cyclic value is not serializable');
      return null;
    }
    if (isExpr(object) || isNode(object)) {
      this.unserializable(field, node, 'an expression or node is not a JSON value here');
      return null;
    }
    seen.add(object);
    try {
      if (Array.isArray(object)) {
        return object.map((item, i) => this.json(item, `${field}[${i}]`, node, seen));
      }
      const prototype = Object.getPrototypeOf(object);
      if (prototype !== Object.prototype && prototype !== null) {
        this.unserializable(
          field,
          node,
          `a ${object.constructor?.name ?? 'class'} instance is not a JSON value`,
        );
        return null;
      }
      const out: Record<string, unknown> = {};
      for (const [key, item] of Object.entries(object)) {
        out[key] = this.json(item, field === '' ? key : `${field}.${key}`, node, seen);
      }
      return out;
    } finally {
      seen.delete(object);
    }
  }

  /** An expression from an {@link Expr}, a raw expression object, or a JSON value (a literal). */
  expression(value: unknown, field: string, node: string | undefined): unknown {
    if (isExpr(value)) {
      const out: Record<string, unknown> = { op: value.op };
      for (const [key, operand] of Object.entries(value.operands)) {
        const sub = `${field}.${key}`;
        if (key === 'path') out[key] = this.json(operand, sub, node);
        else if (key === 'value') out[key] = this.json(operand, sub, node);
        else if (key === 'args') {
          out[key] = Array.isArray(operand)
            ? operand.map((arg, i) => this.expression(arg, `${sub}[${i}]`, node))
            : this.json(operand, sub, node);
        } else out[key] = this.expression(operand, sub, node);
      }
      return out;
    }
    if (typeof value === 'object' && value !== null && !Array.isArray(value) && 'op' in value) {
      // A hand-written expression object: kept as written, for the validator to judge.
      return this.json(value, field, node);
    }
    if (typeof value === 'function') {
      this.unserializable(
        field,
        node,
        'a closure is not a graph expression; build it from ref/eq/and/… so it can be serialized and checked',
      );
      return null;
    }
    return { op: 'literal', value: this.json(value, `${field}.value`, node) };
  }

  private bindings(value: unknown, field: string, node: string): unknown {
    if (typeof value !== 'object' || value === null || Array.isArray(value))
      return this.json(value, field, node);
    const out: Record<string, unknown> = {};
    for (const [name, binding] of Object.entries(value))
      out[name] = this.expression(binding, `${field}.${name}`, node);
    return out;
  }

  /** A node from a {@link GraphNode} (or a hand-written node object, kept as written). */
  node(value: unknown, field: string): unknown {
    if (!isNode(value)) {
      if (typeof value === 'function') {
        this.unserializable(
          field,
          undefined,
          'a closure is not a node; build nodes with the graph constructors',
        );
        return null;
      }
      return this.json(value, field, undefined);
    }
    const id = value.id;
    if (value.layout.position !== undefined) this.positions[id] = value.layout.position;
    if (value.layout.collapsed === true) this.collapsed.push(id);
    const out: Record<string, unknown> = { kind: value.kind, id };
    for (const [key, raw] of Object.entries(value.fields)) {
      const sub = `${field}.${key}`;
      switch (key) {
        case 'steps':
        case 'branches':
          out[key] = Array.isArray(raw)
            ? raw.map((child, i) => this.node(child, `${sub}[${i}]`))
            : this.json(raw, sub, id);
          break;
        case 'body':
        case 'whenTrue':
        case 'whenFalse':
          out[key] = this.node(raw, sub);
          break;
        case 'input':
          out[key] = this.bindings(raw, sub, id);
          break;
        case 'prompt':
          // A string is a fixed prompt; an expression computes one.
          out[key] = isExpr(raw) ? this.expression(raw, sub, id) : this.json(raw, sub, id);
          break;
        case 'test':
        case 'items':
        case 'until':
          out[key] =
            value.kind === 'wait' && key === 'until'
              ? this.waitCondition(raw, sub, id)
              : this.expression(raw, sub, id);
          break;
        case 'carried':
          out[key] = Array.isArray(raw)
            ? raw.map((carried: Carried, i) => ({
                name: this.json(carried.name, `${sub}[${i}].name`, id),
                initial: this.expression(carried.initial, `${sub}[${i}].initial`, id),
                next: this.expression(carried.next, `${sub}[${i}].next`, id),
              }))
            : this.json(raw, sub, id);
          break;
        case 'interpreter':
          // Not a node field: it becomes the pinned asset's interpreter.
          break;
        default:
          out[key] = this.json(raw, sub, id);
      }
    }
    if (value.kind === 'script' && typeof value.fields['asset'] === 'string') {
      const script: { path: string; interpreter?: ScriptInterpreter; field: string; node: string } =
        {
          path: value.fields['asset'],
          field: `${field}.asset`,
          node: id,
        };
      const interpreter = value.fields['interpreter'];
      if (typeof interpreter === 'string') script.interpreter = interpreter as ScriptInterpreter;
      this.scripts.push(script);
    }
    return out;
  }

  private waitCondition(raw: unknown, field: string, node: string): unknown {
    if (typeof raw !== 'object' || raw === null) return this.json(raw, field, node);
    const out: Record<string, unknown> = {};
    for (const [key, value] of Object.entries(raw)) {
      out[key] =
        key === 'at' || key === 'correlation'
          ? this.expression(value, `${field}.${key}`, node)
          : this.json(value, `${field}.${key}`, node);
    }
    return out;
  }

  /**
   * The definition's asset references: the explicit ones, then one per script
   * asset they do not list, pinned by the digest of its bytes. Every asset is
   * read with the SDK's {@link readScriptAsset} — the reader `pinScriptAsset`
   * uses — so a path, or a symlink on it, that leads out of `assetRoot` is
   * never read: a script asset that cannot be read is `asset_unavailable` at
   * its node, and a listed asset that cannot be read is absent from the bundle,
   * which the validator reports. (`pinScriptAsset` itself is not called: it
   * builds an operation's inline asset and refuses an interpreter it cannot infer
   * or non-UTF-8 bytes by throwing, which the validator reports here as the
   * diagnostics `asset_invalid` at the node and field.)
   */
  async pinAssets(
    explicit: WorkflowDefinition['assets'],
    assetRoot: string | undefined,
  ): Promise<{ refs: unknown[]; bytes: Map<string, Uint8Array> }> {
    const refs: unknown[] =
      explicit === undefined ? [] : (this.json(explicit, 'assets', undefined) as unknown[]);
    const listed = new Set(refs.map(ref => (ref as { path?: unknown }).path));
    const bytes = new Map<string, Uint8Array>();
    const readAsset = async (path: string): Promise<Uint8Array | string> => {
      if (assetRoot === undefined) return 'no assetRoot was given';
      try {
        return await readScriptAsset(path, { assetRoot });
      } catch (error) {
        if (error instanceof ScriptAssetError) return error.message;
        throw error;
      }
    };
    for (const path of listed) {
      if (typeof path !== 'string') continue;
      const content = await readAsset(path);
      if (typeof content !== 'string') bytes.set(path, content);
    }
    for (const script of this.scripts) {
      if (listed.has(script.path)) continue;
      const content = await readAsset(script.path);
      if (typeof content === 'string') {
        this.diagnostics.push({
          code: 'asset_unavailable',
          field: script.field,
          node: script.node,
          message: `script asset '${script.path}' cannot be pinned: ${content}`,
        });
        continue;
      }
      const ref: Record<string, unknown> = { path: script.path, digest: bytesDigest(content) };
      if (
        script.interpreter !== undefined &&
        script.interpreter !== inferScriptInterpreter(script.path)
      ) {
        ref['interpreter'] = script.interpreter;
      }
      refs.push(ref);
      listed.add(script.path);
      bytes.set(script.path, content);
    }
    return { refs, bytes };
  }
}
