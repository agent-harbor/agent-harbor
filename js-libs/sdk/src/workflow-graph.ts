/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Validation, normalization and canonical serialization of workflow-graph
 * definitions (`WorkflowDefinition`, schema version 1) —
 * `specs/Graph-Workflows.md` §"Graph validation", milestone GW3.
 *
 * The server's validator (`crates/ah-rest-api-contract/src/workflow_graph.rs`)
 * is the authority: it decides what runs. This module is a port of its rules,
 * so a builder program (`@agent-harbor/workflow-sdk`) sees the same
 * diagnostics — code, field, node — before it sends anything. The two are held
 * to one answer per document by the shared golden fixtures
 * (`crates/ah-rest-api-contract/tests/fixtures/workflow-graphs/`), which both
 * this SDK's suite and the Rust suite run. Keep the functions here in the same
 * order and shape as the Rust ones; a rule changed in one place and not the
 * other fails those fixtures.
 *
 * One asymmetry is deliberate: a declared JSON Schema is checked here only for
 * being schema-shaped (an object or a boolean). Compiling it is the server's,
 * because the server owns the dialect (`ah_rest_server::output_schema`).
 *
 * {@link canonicalWorkflowDefinition} produces exactly the bytes the server's
 * `WorkflowDefinition::canonical_json` produces for the same definition —
 * serde's defaults applied, keys in code-point order, every number as
 * ECMAScript's `Number.prototype.toString` writes it (RFC 8785 §3.2.2.3) — so
 * the digest an author computes is the definition's execution identity.
 * Layout is serialized separately ({@link canonicalWorkflowLayout}) and is not
 * part of that identity.
 *
 * Browser-safe: nothing here imports a Node built-in (the digest is the
 * SDK's own synchronous SHA-256), so the WebUI can bundle the validator.
 */

import { sha256Hex } from './sha256.js';
import type { SdkContracts, WorkflowDefinition, WorkflowLayout } from './workflow-contract.js';

// ---------------------------------------------------------------------------
// Vocabulary and limits (mirrors of the Rust constants)
// ---------------------------------------------------------------------------

/** Every node kind schema version 1 defines (Rust `WorkflowNode::KINDS`). */
export const WORKFLOW_NODE_KINDS = [
  'session',
  'script',
  'workflow',
  'action',
  'observe',
  'sequence',
  'condition',
  'parallel',
  'forEach',
  'wait',
  'repeatUntil',
  'extension',
] as const;

/** Every expression operator schema version 1 defines (Rust `Expression::OPERATORS`). */
export const EXPRESSION_OPERATORS = [
  'ref',
  'literal',
  'eq',
  'ne',
  'lt',
  'le',
  'gt',
  'ge',
  'and',
  'or',
  'not',
  'exists',
  'length',
] as const;

/** The roles a graph `session` node may name (Rust `SUB_SESSION_ROLES`). */
export const SUB_SESSION_ROLES = [
  'implementation',
  'coordinator',
  'reviewer',
  'supervisor',
  'research',
  'planning',
  'synthesizer',
] as const;

/** The schema versions this SDK reads (Rust `SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS`). */
export const SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS: readonly number[] = [1];

export const WORKFLOW_GRAPH_MAX_NODES = 512;
export const WORKFLOW_GRAPH_MAX_DEPTH = 32;
export const MAX_EXPRESSION_DEPTH = 32;
export const MAX_NODE_ID_LEN = 64;
/** The largest 64-bit count a definition may carry: exact in every SDK language. */
export const MAX_SAFE_COUNT = Number.MAX_SAFE_INTEGER;
const MAX_IDENTIFIER_LEN = 200;
const MAX_REGISTERED_NAME_LEN = 100;
const MAX_DESCRIPTION_CHARS = 2000;
const MAX_QUESTION_CHARS = 4000;
const MAX_WAIT_TIMEOUT_SECONDS = 366 * 24 * 60 * 60;
const MAX_ASSET_PATH_LEN = 512;
const MAX_SCRIPT_ASSET_BYTES = 128 * 1024;
const U32_MAX = 4_294_967_295;
const U16_MAX = 65_535;
const SCRIPT_INTERPRETER_NAMES = ['node', 'python', 'bash', 'sh'];

const OPERATION_KINDS = ['session', 'script', 'workflow', 'action', 'observe'];
const CONTROL_KINDS = ['sequence', 'condition', 'parallel', 'forEach', 'repeatUntil'];
const RESERVED_ROOTS = ['input', 'state'];

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

/** Every diagnostic code, in Rust `GraphDiagnosticCode::ALL` order. */
export const GRAPH_DIAGNOSTIC_CODES = [
  'unsupported_schema_version',
  'unsupported_node_kind',
  'unsupported_operator',
  'malformed',
  'invalid_identifier',
  'duplicate_id',
  'schema_invalid',
  'asset_invalid',
  'asset_unavailable',
  'limit_exceeded',
  'unknown_reference',
  'reference_out_of_scope',
  'dependency_cycle',
  'unknown_port',
  'type_mismatch',
  'constant_test',
  'unknown_coerced',
  'unserializable',
  'layout_invalid',
] as const;

export type GraphDiagnosticCode = (typeof GRAPH_DIAGNOSTIC_CODES)[number];

/**
 * One problem with a definition. `field` is a path into the document (dotted
 * keys, `[i]` indices, `''` for the document itself); `node` is the id of the
 * innermost node the field belongs to.
 */
export interface GraphDiagnostic {
  code: GraphDiagnosticCode;
  field: string;
  node?: string;
  message: string;
}

/** Compare two strings by Unicode code point, as Rust and Python order strings. */
export function compareCodePoints(left: string, right: string): number {
  const a = Array.from(left);
  const b = Array.from(right);
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) {
    const x = a[i]!.codePointAt(0)!;
    const y = b[i]!.codePointAt(0)!;
    if (x !== y) return x - y;
  }
  return a.length - b.length;
}

/** Sort diagnostics by field, then code — the order every implementation returns. */
export function sortDiagnostics(diagnostics: GraphDiagnostic[]): GraphDiagnostic[] {
  return diagnostics.sort(
    (l, r) => compareCodePoints(l.field, r.field) || compareCodePoints(l.code, r.code),
  );
}

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

/** What a definition is validated against. Every field defaults to this SDK's own. */
export interface GraphValidationContext {
  /** The negotiated `contracts.workflowGraph` ({@link TaskOrchestrationSDK.negotiateWorkflowGraph}). */
  contract?: SdkContracts['workflowGraph'];
  /** `limits.graphNodes` / `limits.graphDepth`. */
  limits?: { nodes: number; depth: number };
  /**
   * The asset bundle (asset path → bytes or UTF-8 text). When present, every
   * listed asset must be in it with matching bytes.
   */
  assets?: ReadonlyMap<string, Uint8Array | string>;
}

/** This SDK's own workflow-graph contract. */
export function defaultWorkflowGraphContract(): SdkContracts['workflowGraph'] {
  return {
    schemaVersions: [...SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS],
    nodeKinds: [...WORKFLOW_NODE_KINDS],
    expressionOperators: [...EXPRESSION_OPERATORS],
  };
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

type JsonObject = Record<string, unknown>;

function isObject(value: unknown): value is JsonObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function own(object: JsonObject, key: string): unknown {
  return Object.prototype.hasOwnProperty.call(object, key) ? object[key] : undefined;
}

function has(object: JsonObject, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(object, key);
}

function str(value: unknown): string | undefined {
  return typeof value === 'string' ? value : undefined;
}

/** Rust `Value::as_u64`. */
function asU64(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : undefined;
}

function integerIn(value: unknown, min: number, max: number): boolean {
  const n = asU64(value);
  return n !== undefined && n >= min && n <= max;
}

function join(base: string, key: string): string {
  return base === '' ? key : `${base}.${key}`;
}

function index(base: string, i: number): string {
  return `${base}[${i}]`;
}

// ---------------------------------------------------------------------------
// Alphabets
// ---------------------------------------------------------------------------

const NODE_ID = /^[A-Za-z][A-Za-z0-9_-]*$/;
const BINDING_NAME = /^[A-Za-z_][A-Za-z0-9_-]*$/;
const DOTTED_SEGMENT = /^[A-Za-z0-9_-]+$/;
const IDENTIFIER = /^[A-Za-z0-9][A-Za-z0-9._:/@-]*$/;
const REGISTERED_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
const SHA256 = /^sha256:[0-9a-f]{64}$/;
const FEATURE_SEGMENT = /^[A-Za-z0-9_]+$/;
const DIGITS = /^[0-9]+$/;

/** Rust's `char::is_whitespace` (Unicode White_Space). */
const WHITE_SPACE = new Set([
  0x9, 0xa, 0xb, 0xc, 0xd, 0x20, 0x85, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004, 0x2005,
  0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
]);

function isBlank(text: string): boolean {
  for (const ch of text) if (!WHITE_SPACE.has(ch.codePointAt(0)!)) return false;
  return true;
}

function charCount(text: string): number {
  return Array.from(text).length;
}

function utf8Length(text: string): number {
  return Buffer.byteLength(text, 'utf8');
}

function isNodeId(value: string): boolean {
  return NODE_ID.test(value) && value.length <= MAX_NODE_ID_LEN && !RESERVED_ROOTS.includes(value);
}

function isBindingName(value: string): boolean {
  return BINDING_NAME.test(value) && value.length <= MAX_NODE_ID_LEN;
}

function isDottedPath(value: string): boolean {
  return value !== '' && value.split('.').every(segment => DOTTED_SEGMENT.test(segment));
}

/** Rust `is_identifier` (operation keys, revisions, event names, definition ids). */
function isIdentifier(value: string): boolean {
  return IDENTIFIER.test(value) && value.length <= MAX_IDENTIFIER_LEN && !value.includes('..');
}

function isRegisteredName(value: string): boolean {
  return REGISTERED_NAME.test(value) && value.length <= MAX_REGISTERED_NAME_LEN;
}

function isFeatureName(value: string): boolean {
  const parts = value.split('.');
  return parts.length === 2 && parts.every(p => FEATURE_SEGMENT.test(p));
}

function isControlChar(ch: string): boolean {
  const c = ch.codePointAt(0)!;
  return c <= 0x1f || (c >= 0x7f && c <= 0x9f);
}

/** Rust `validate_asset_path`. */
function isAssetPath(path: string): boolean {
  const segmentsOk = path.split('/').every(s => s !== '' && s !== '.' && s !== '..');
  const charactersOk = Array.from(path).every(ch => !isControlChar(ch) && ch !== '\\');
  return path !== '' && utf8Length(path) <= MAX_ASSET_PATH_LEN && segmentsOk && charactersOk;
}

/** Rust `ScriptInterpreter::infer`. */
function inferInterpreter(path: string): string | undefined {
  const dot = path.lastIndexOf('.');
  if (dot < 0) return undefined;
  switch (path.slice(dot + 1)) {
    case 'mjs':
    case 'js':
    case 'cjs':
      return 'node';
    case 'py':
      return 'python';
    case 'sh':
    case 'bash':
      return 'bash';
    default:
      return undefined;
  }
}

/** Rust `is_canonical_version_req`: what `semver::VersionReq` prints. */
function isCanonicalVersionReq(value: string): boolean {
  if (value === '*') return true;
  return value.split(', ').every(comparator => {
    const op = ['^', '~', '>=', '<=', '>', '<', '='].find(o => comparator.startsWith(o));
    if (op === undefined) return false;
    const parts = comparator.slice(op.length).split('.');
    return (
      parts.length >= 1 &&
      parts.length <= 3 &&
      parts.every(
        p => p !== '' && DIGITS.test(p) && (p.length === 1 || !p.startsWith('0')) && p.length <= 15,
      )
    );
  });
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

/** Validate a raw definition document. An empty result means it is valid. */
export function validateWorkflowDefinition(
  raw: unknown,
  context: GraphValidationContext = {},
): GraphDiagnostic[] {
  const numbers = checkNumbers(raw);
  if (numbers.length > 0) return sortDiagnostics(numbers);
  const checker = new Checker(context);
  checker.checkDefinition(raw);
  if (checker.diagnostics.length === 0) {
    semantics(raw as JsonObject, checker.nodes, checker.diagnostics);
  }
  return sortDiagnostics(checker.diagnostics);
}

/**
 * Phase 0 (Rust `normalize_numbers`): a definition is an I-JSON document
 * (RFC 7493, <https://www.rfc-editor.org/rfc/rfc7493#section-2.2>). An integer
 * beyond ±(2^53 − 1) — and every double at or beyond 2^53 is one — reads as a
 * different number here than in serde_json or Python, so it is `malformed` at
 * its field, and those are the only diagnostics. A non-finite number (which
 * JSON cannot carry, but a JavaScript object can) is refused the same way.
 * JavaScript already reads `12.0` as `12`, which is the normalization the
 * other implementations apply. The walk is iterative and attributes each
 * number to the innermost node exactly as the structural pass does.
 */
function checkNumbers(raw: unknown): GraphDiagnostic[] {
  const diagnostics: GraphDiagnostic[] = [];
  if (!isObject(raw)) return diagnostics;
  // [value, field, owning node id, whether the value sits in a node slot]
  const stack: Array<[unknown, string, string | undefined, boolean]> = [];
  for (const key of Object.keys(raw)) stack.push([raw[key], key, undefined, key === 'body']);
  while (stack.length > 0) {
    const [value, field, owner, nodeSlot] = stack.pop()!;
    if (typeof value === 'number') {
      if (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value))) {
        const diagnostic: GraphDiagnostic = {
          code: 'malformed',
          field,
          message:
            `${String(value)} is not exactly representable in every SDK: a definition's ` +
            'integers are at most 2^53 - 1 in magnitude (I-JSON, RFC 7493)',
        };
        if (owner !== undefined) diagnostic.node = owner;
        diagnostics.push(diagnostic);
      }
    } else if (Array.isArray(value)) {
      value.forEach((item, i) => stack.push([item, index(field, i), owner, false]));
    } else if (isObject(value) && nodeSlot) {
      const id = str(own(value, 'id'));
      const children = rawChildrenOf(str(own(value, 'kind')) ?? '', value);
      const childKeys = new Set(children.map(([suffix]) => suffix.split('[')[0]));
      for (const [suffix, child] of children) stack.push([child, join(field, suffix), id, true]);
      for (const key of Object.keys(value)) {
        if (!childKeys.has(key)) stack.push([value[key], join(field, key), id, false]);
      }
    } else if (isObject(value)) {
      for (const key of Object.keys(value))
        stack.push([value[key], join(field, key), owner, false]);
    }
  }
  return diagnostics;
}

/**
 * Validate a layout document against the (valid) definition it lays out:
 * `{nodes: {<id>: {x, y}}, collapsed: [<id>]}`, naming only the definition's
 * nodes and collapsing only nodes with a body.
 */
export function validateWorkflowLayout(definition: unknown, layout: unknown): GraphDiagnostic[] {
  const kinds = new Map<string, string>();
  if (isObject(definition) && own(definition, 'body') !== undefined) {
    collectKinds(own(definition, 'body'), kinds, 0);
  }
  const diagnostics: GraphDiagnostic[] = [];
  const push = (code: GraphDiagnosticCode, field: string, message: string): void => {
    diagnostics.push({ code, field, message });
  };
  if (!isObject(layout)) {
    push('malformed', '', 'a layout must be an object');
    return diagnostics;
  }
  for (const key of Object.keys(layout)) {
    const value = layout[key];
    if (key === 'nodes') {
      if (!isObject(value)) {
        push('malformed', 'nodes', 'must be an object of node id to position');
        continue;
      }
      for (const id of Object.keys(value)) {
        const field = join('nodes', id);
        if (!kinds.has(id)) push('layout_invalid', field, `the definition has no node '${id}'`);
        checkPosition(value[id], field, push);
      }
    } else if (key === 'collapsed') {
      if (!Array.isArray(value)) {
        push('malformed', 'collapsed', 'must be an array of node ids');
        continue;
      }
      const seen = new Set<string>();
      value.forEach((id, i) => {
        const field = index('collapsed', i);
        if (typeof id !== 'string') {
          push('malformed', field, 'must be a node id');
          return;
        }
        if (seen.has(id)) {
          push('malformed', field, `'${id}' is collapsed twice`);
          return;
        }
        seen.add(id);
        const kind = kinds.get(id);
        if (kind === undefined) push('layout_invalid', field, `the definition has no node '${id}'`);
        else if (!CONTROL_KINDS.includes(kind)) {
          push('layout_invalid', field, `'${id}' is a ${kind} node, which has no body to collapse`);
        }
      });
    } else {
      push('malformed', key, `unknown field '${key}'`);
    }
  }
  return sortDiagnostics(diagnostics);
}

function checkPosition(
  position: unknown,
  field: string,
  push: (code: GraphDiagnosticCode, field: string, message: string) => void,
): void {
  if (!isObject(position)) {
    push('malformed', field, 'a position must be an object {x, y}');
    return;
  }
  for (const axis of ['x', 'y']) {
    const value = own(position, axis);
    if (value === undefined) push('malformed', join(field, axis), 'is required');
    else if (typeof value !== 'number') push('malformed', join(field, axis), 'must be a number');
    // A coordinate is an `f64`: JSON cannot carry a non-finite one (serde_json
    // refuses to parse it), but a JavaScript object can.
    else if (!Number.isFinite(value))
      push('malformed', join(field, axis), 'must be a finite number');
  }
  for (const key of Object.keys(position)) {
    if (key !== 'x' && key !== 'y') push('malformed', join(field, key), `unknown field '${key}'`);
  }
}

function collectKinds(node: unknown, kinds: Map<string, string>, depth: number): void {
  if (depth > WORKFLOW_GRAPH_MAX_DEPTH || !isObject(node)) return;
  const id = str(own(node, 'id'));
  const kind = str(own(node, 'kind'));
  if (id === undefined || kind === undefined) return;
  if (!kinds.has(id)) kinds.set(id, kind);
  for (const [, child] of rawChildrenOf(kind, node)) collectKinds(child, kinds, depth + 1);
}

// ---------------------------------------------------------------------------
// Phase 1: structure
// ---------------------------------------------------------------------------

interface NodeEntry {
  id: string;
  kind: string;
  field: string;
  raw: JsonObject;
  parent: number | undefined;
  slot: number;
  children: number[];
}

function nodeFields(kind: string): [string[], string[]] {
  switch (kind) {
    case 'session':
      return [
        ['kind', 'id', 'role', 'prompt', 'input', 'outputSchema', 'requires', 'tier'],
        ['id', 'role', 'prompt'],
      ];
    case 'script':
      return [
        ['kind', 'id', 'asset', 'description', 'input', 'outputSchema'],
        ['id', 'asset'],
      ];
    case 'workflow':
      return [
        ['kind', 'id', 'workflow', 'input', 'outputSchema'],
        ['id', 'workflow'],
      ];
    case 'action':
      return [
        ['kind', 'id', 'action', 'input', 'outputSchema'],
        ['id', 'action'],
      ];
    case 'observe':
      return [
        ['kind', 'id', 'observation', 'input', 'outputSchema'],
        ['id', 'observation'],
      ];
    case 'sequence':
      return [
        ['kind', 'id', 'steps'],
        ['id', 'steps'],
      ];
    case 'condition':
      return [
        ['kind', 'id', 'test', 'whenTrue', 'whenFalse'],
        ['id', 'test'],
      ];
    case 'parallel':
      return [
        ['kind', 'id', 'branches', 'join'],
        ['id', 'branches', 'join'],
      ];
    case 'forEach':
      return [
        ['kind', 'id', 'items', 'as', 'itemKey', 'body', 'maxConcurrency'],
        ['id', 'items', 'as', 'itemKey', 'body'],
      ];
    case 'wait':
      return [
        ['kind', 'id', 'until', 'timeoutSeconds'],
        ['id', 'until'],
      ];
    case 'repeatUntil':
      return [
        ['kind', 'id', 'body', 'until', 'maxIterations', 'carried'],
        ['id', 'body', 'until', 'maxIterations'],
      ];
    case 'extension':
      return [
        ['kind', 'id', 'extension', 'version', 'payload'],
        ['id', 'extension', 'version'],
      ];
    default:
      return [[], []];
  }
}

/** The child nodes of a raw node of `kind`, with field suffixes, in preorder field order. */
function rawChildrenOf(kind: string, object: JsonObject): Array<[string, unknown]> {
  const out: Array<[string, unknown]> = [];
  const list = (key: string): void => {
    const items = own(object, key);
    if (Array.isArray(items)) items.forEach((item, i) => out.push([index(key, i), item]));
  };
  switch (kind) {
    case 'sequence':
      list('steps');
      break;
    case 'parallel':
      list('branches');
      break;
    case 'condition':
      for (const key of ['whenTrue', 'whenFalse']) {
        const branch = own(object, key);
        if (isObject(branch)) out.push([key, branch]);
      }
      break;
    case 'forEach':
    case 'repeatUntil': {
      const body = own(object, 'body');
      if (isObject(body)) out.push(['body', body]);
      break;
    }
    default:
      break;
  }
  return out;
}

class Checker {
  readonly diagnostics: GraphDiagnostic[] = [];
  readonly nodes: NodeEntry[] = [];
  private readonly firstById = new Map<string, number>();
  private readonly contract: SdkContracts['workflowGraph'];
  private readonly limits: { nodes: number; depth: number };
  private readonly bundle: ReadonlyMap<string, Uint8Array | string> | undefined;
  private nodeCount = 0;
  private maxDepth: number;
  private maxIterations: number | undefined;
  private maxConcurrency: number | undefined;
  private readonly assets = new Map<string, boolean>();
  private current: string | undefined;

  constructor(context: GraphValidationContext) {
    this.contract = context.contract ?? defaultWorkflowGraphContract();
    this.limits = context.limits ?? {
      nodes: WORKFLOW_GRAPH_MAX_NODES,
      depth: WORKFLOW_GRAPH_MAX_DEPTH,
    };
    this.bundle = context.assets;
    this.maxDepth = this.limits.depth;
  }

  private report(code: GraphDiagnosticCode, field: string, message: string): void {
    const diagnostic: GraphDiagnostic = { code, field, message };
    if (this.current !== undefined) diagnostic.node = this.current;
    this.diagnostics.push(diagnostic);
  }

  private malformed(field: string, message: string): void {
    this.report('malformed', field, message);
  }

  private checkKeys(object: JsonObject, base: string, allowed: string[], required: string[]): void {
    for (const key of Object.keys(object)) {
      if (!allowed.includes(key)) this.malformed(join(base, key), `unknown field '${key}'`);
    }
    for (const key of required) {
      if (!has(object, key)) this.malformed(join(base, key), 'is required');
    }
  }

  checkDefinition(raw: unknown): void {
    if (!isObject(raw)) {
      this.malformed('', 'a workflow definition must be a JSON object');
      return;
    }
    const version = own(raw, 'schemaVersion');
    if (version === undefined) {
      this.malformed('schemaVersion', 'is required');
      return;
    }
    const v = asU64(version);
    if (v === undefined) {
      this.malformed('schemaVersion', 'must be an integer');
      return;
    }
    const readable =
      SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS.includes(v) &&
      this.contract.schemaVersions.includes(v);
    if (!readable) {
      const supported = SUPPORTED_WORKFLOW_GRAPH_SCHEMA_VERSIONS.filter(s =>
        this.contract.schemaVersions.includes(s),
      );
      this.report(
        'unsupported_schema_version',
        'schemaVersion',
        `schemaVersion ${v} is not supported; supported: [${supported.join(', ')}]`,
      );
      return;
    }
    this.checkKeys(
      raw,
      '',
      [
        'id',
        'schemaVersion',
        'description',
        'inputSchema',
        'outputSchema',
        'body',
        'output',
        'assets',
        'policies',
      ],
      ['id', 'body'],
    );
    const id = own(raw, 'id');
    if (id !== undefined) {
      if (typeof id !== 'string') this.malformed('id', 'must be a string');
      else if (!isIdentifier(id)) {
        this.report(
          'invalid_identifier',
          'id',
          "a definition id is 1..=200 characters of [A-Za-z0-9._:/@-], starting with a letter or digit, with no '..'",
        );
      }
    }
    if (has(raw, 'description'))
      this.checkText('description', raw['description'], MAX_DESCRIPTION_CHARS, false);
    for (const key of ['inputSchema', 'outputSchema']) {
      if (has(raw, key)) this.checkSchema(key, raw[key]);
    }
    if (has(raw, 'policies')) this.checkPolicies(raw['policies']);
    if (has(raw, 'assets')) this.checkAssets(raw['assets']);
    if (has(raw, 'output')) this.checkExpression('output', raw['output'], 1);
    if (has(raw, 'body')) this.checkNode(raw['body'], 'body', 1, undefined, 0);
    if (this.nodeCount > this.limits.nodes) {
      this.current = undefined;
      this.report(
        'limit_exceeded',
        'body',
        `the definition has ${this.nodeCount} nodes; the limit is ${this.limits.nodes}`,
      );
    }
  }

  private checkText(field: string, value: unknown, maxChars: number, nonBlank: boolean): void {
    if (typeof value !== 'string') this.malformed(field, 'must be a string');
    else if (charCount(value) > maxChars)
      this.malformed(field, `must be at most ${maxChars} characters`);
    else if (nonBlank && isBlank(value)) this.malformed(field, 'must not be blank');
  }

  private checkRegisteredName(field: string, value: unknown): void {
    if (typeof value !== 'string') this.malformed(field, 'must be a string');
    else if (!isRegisteredName(value)) {
      this.malformed(
        field,
        `must be a registered name: 1..=${MAX_REGISTERED_NAME_LEN} characters of [A-Za-z0-9._-], starting with a letter or digit`,
      );
    }
  }

  private checkSchema(field: string, schema: unknown): void {
    if (!isObject(schema) && typeof schema !== 'boolean') {
      this.report('schema_invalid', field, 'a JSON Schema must be an object (or a boolean)');
    }
  }

  private checkPositive(field: string, value: unknown, max: number): number | undefined {
    if (integerIn(value, 1, max)) return value as number;
    this.malformed(field, `must be an integer in 1..=${max}`);
    return undefined;
  }

  private checkPolicies(policies: unknown): void {
    if (!isObject(policies)) {
      this.malformed('policies', 'must be an object');
      return;
    }
    this.checkKeys(policies, 'policies', ['completion', 'resources'], []);
    if (has(policies, 'resources')) {
      const resources = policies['resources'];
      if (!isObject(resources)) this.malformed('policies.resources', 'must be an object');
      else {
        this.checkKeys(
          resources,
          'policies.resources',
          ['maxIterations', 'maxConcurrency', 'maxDurationSeconds', 'maxDepth', 'maxCostTokens'],
          [],
        );
        if (has(resources, 'maxIterations')) {
          this.maxIterations = this.checkPositive(
            'policies.resources.maxIterations',
            resources['maxIterations'],
            U32_MAX,
          );
        }
        if (has(resources, 'maxConcurrency')) {
          this.maxConcurrency = this.checkPositive(
            'policies.resources.maxConcurrency',
            resources['maxConcurrency'],
            U32_MAX,
          );
        }
        if (has(resources, 'maxDepth')) {
          const depth = this.checkPositive(
            'policies.resources.maxDepth',
            resources['maxDepth'],
            U32_MAX,
          );
          if (depth !== undefined) this.maxDepth = Math.min(this.maxDepth, depth);
        }
        for (const key of ['maxDurationSeconds', 'maxCostTokens']) {
          if (has(resources, key)) {
            this.checkPositive(join('policies.resources', key), resources[key], MAX_SAFE_COUNT);
          }
        }
      }
    }
    if (has(policies, 'completion')) {
      const field = 'policies.completion';
      const completion = policies['completion'];
      if (!isObject(completion)) {
        this.malformed(field, 'must be an object');
        return;
      }
      const kind = own(completion, 'kind');
      if (kind === 'outputPredicate') {
        this.checkKeys(completion, field, ['kind', 'predicate'], ['predicate']);
        if (has(completion, 'predicate')) {
          this.checkExpression(join(field, 'predicate'), completion['predicate'], 1);
        }
      } else if (kind === 'commandGate') {
        this.checkKeys(completion, field, ['kind', 'gate'], ['gate']);
        if (has(completion, 'gate'))
          this.checkRegisteredName(join(field, 'gate'), completion['gate']);
      } else {
        this.malformed(join(field, 'kind'), "must be 'outputPredicate' or 'commandGate'");
      }
    }
  }

  private checkAssets(assets: unknown): void {
    if (!Array.isArray(assets)) {
      this.malformed('assets', 'must be an array');
      return;
    }
    assets.forEach((asset, i) => {
      const base = index('assets', i);
      if (!isObject(asset)) {
        this.malformed(base, 'an asset reference must be an object');
        return;
      }
      this.checkKeys(
        asset,
        base,
        ['path', 'digest', 'interpreter', 'adapterVersion', 'requiredCapabilities'],
        ['path', 'digest'],
      );
      let interpreterOk = true;
      const explicit = has(asset, 'interpreter');
      if (explicit) {
        const name = asset['interpreter'];
        if (typeof name !== 'string' || !SCRIPT_INTERPRETER_NAMES.includes(name)) {
          interpreterOk = false;
          this.report(
            'asset_invalid',
            join(base, 'interpreter'),
            'must be one of node, python, bash, sh',
          );
        }
      }
      if (has(asset, 'adapterVersion')) {
        this.checkText(
          join(base, 'adapterVersion'),
          asset['adapterVersion'],
          MAX_REGISTERED_NAME_LEN,
          true,
        );
      }
      if (has(asset, 'requiredCapabilities')) {
        const field = join(base, 'requiredCapabilities');
        const capabilities = asset['requiredCapabilities'];
        if (!Array.isArray(capabilities))
          this.malformed(field, 'must be an array of feature names');
        else {
          const seen = new Set<string>();
          capabilities.forEach((capability, j) => {
            const f = index(field, j);
            if (typeof capability === 'string' && isFeatureName(capability)) {
              if (seen.has(capability)) this.malformed(f, `'${capability}' is listed twice`);
              else seen.add(capability);
            } else this.malformed(f, "must be a feature name '<group>.<name>'");
          });
        }
      }
      const digest = own(asset, 'digest');
      if (digest !== undefined && !(typeof digest === 'string' && SHA256.test(digest))) {
        this.report(
          'asset_invalid',
          join(base, 'digest'),
          "must be 'sha256:' and 64 lowercase hex digits",
        );
      }
      if (!has(asset, 'path')) return;
      const pathField = join(base, 'path');
      const path = asset['path'];
      if (typeof path !== 'string') {
        this.report('asset_invalid', pathField, 'must be a string');
        return;
      }
      if (!isAssetPath(path)) {
        this.report(
          'asset_invalid',
          pathField,
          "must be a relative '/'-separated path of at most 512 bytes with no empty, '.' or '..' segment",
        );
        return;
      }
      if (this.assets.has(path)) {
        this.report('asset_invalid', pathField, `asset '${path}' is listed twice`);
        return;
      }
      this.assets.set(path, interpreterOk && (explicit || inferInterpreter(path) !== undefined));
      if (this.bundle !== undefined) {
        const content = this.bundle.get(path);
        if (content === undefined) {
          this.report('asset_unavailable', pathField, `the asset bundle has no '${path}'`);
          return;
        }
        const bytes = typeof content === 'string' ? Buffer.from(content, 'utf8') : content;
        if (bytes.length > MAX_SCRIPT_ASSET_BYTES) {
          this.report(
            'limit_exceeded',
            pathField,
            `asset '${path}' is ${bytes.length} bytes; the limit is ${MAX_SCRIPT_ASSET_BYTES}`,
          );
          return;
        }
        if (!isUtf8(bytes)) {
          this.report('asset_invalid', pathField, `asset '${path}' is not UTF-8 text`);
          return;
        }
        const actual = `sha256:${sha256Hex(bytes)}`;
        if (typeof digest === 'string' && SHA256.test(digest) && digest !== actual) {
          this.report(
            'asset_unavailable',
            join(base, 'digest'),
            `asset '${path}' hashes to ${actual}, not the pinned digest`,
          );
        }
      }
    });
  }

  private checkNode(
    raw: unknown,
    field: string,
    depth: number,
    parent: number | undefined,
    slot: number,
  ): void {
    this.nodeCount += 1;
    const outer = this.current;
    if (!isObject(raw)) {
      this.malformed(field, 'a node must be a JSON object');
      return;
    }
    const rawId = str(own(raw, 'id'));
    this.current = rawId;
    this.checkNodeBody(raw, field, depth, parent, slot, rawId);
    this.current = outer;
  }

  private checkNodeBody(
    object: JsonObject,
    field: string,
    depth: number,
    parent: number | undefined,
    slot: number,
    rawId: string | undefined,
  ): void {
    if (depth > this.maxDepth) {
      this.report(
        'limit_exceeded',
        field,
        `nodes nest ${depth} deep here; the limit is ${this.maxDepth}`,
      );
      return;
    }
    if (!has(object, 'kind')) {
      this.malformed(join(field, 'kind'), 'is required');
      return;
    }
    const kind = object['kind'];
    if (typeof kind !== 'string') {
      this.malformed(join(field, 'kind'), 'must be a string');
      return;
    }
    if (
      !(WORKFLOW_NODE_KINDS as readonly string[]).includes(kind) ||
      !this.contract.nodeKinds.includes(kind)
    ) {
      this.report(
        'unsupported_node_kind',
        join(field, 'kind'),
        `node kind '${kind}' is not supported; supported: [${this.contract.nodeKinds.join(', ')}]`,
      );
      return;
    }
    const [allowed, required] = nodeFields(kind);
    this.checkKeys(object, field, allowed, required);
    let entryIndex: number | undefined;
    if (has(object, 'id')) {
      if (rawId === undefined) this.malformed(join(field, 'id'), 'must be a string');
      else if (!isNodeId(rawId)) {
        this.report(
          'invalid_identifier',
          join(field, 'id'),
          `a node id is 1..=${MAX_NODE_ID_LEN} characters of [A-Za-z0-9_-] starting with a letter, and not 'input' or 'state'`,
        );
      } else if (this.firstById.has(rawId)) {
        this.report('duplicate_id', join(field, 'id'), `node id '${rawId}' is already used`);
      } else {
        entryIndex = this.nodes.length;
        this.firstById.set(rawId, entryIndex);
        this.nodes.push({ id: rawId, kind, field, raw: object, parent, slot, children: [] });
        if (parent !== undefined) this.nodes[parent]!.children.push(entryIndex);
      }
    }
    this.checkKindFields(kind, object, field);
    let childSlot = 0;
    for (const [suffix, child] of rawChildrenOf(kind, object)) {
      this.checkNode(child, join(field, suffix), depth + 1, entryIndex, childSlot);
      childSlot += 1;
    }
  }

  private checkKindFields(kind: string, object: JsonObject, field: string): void {
    const at = (key: string): string => join(field, key);
    if (has(object, 'input')) this.checkBindings(at('input'), object['input']);
    if (has(object, 'outputSchema')) this.checkSchema(at('outputSchema'), object['outputSchema']);
    switch (kind) {
      case 'session': {
        if (has(object, 'role')) {
          const role = object['role'];
          if (
            typeof role !== 'string' ||
            !(SUB_SESSION_ROLES as readonly string[]).includes(role)
          ) {
            this.malformed(at('role'), `must be one of ${SUB_SESSION_ROLES.join(', ')}`);
          }
        }
        // A fixed prompt, or an expression computing one (`SessionPrompt` in
        // the contract crate); its type is checked with the references.
        if (has(object, 'prompt')) {
          if (isObject(object['prompt'])) this.checkExpression(at('prompt'), object['prompt'], 1);
          else this.checkText(at('prompt'), object['prompt'], Number.POSITIVE_INFINITY, true);
        }
        if (has(object, 'tier'))
          this.checkText(at('tier'), object['tier'], MAX_REGISTERED_NAME_LEN, true);
        if (has(object, 'requires')) this.checkRequires(at('requires'), object['requires']);
        break;
      }
      case 'script': {
        if (has(object, 'description')) {
          this.checkText(at('description'), object['description'], MAX_DESCRIPTION_CHARS, false);
        }
        if (has(object, 'asset')) {
          const path = object['asset'];
          if (typeof path !== 'string') this.malformed(at('asset'), 'must be an asset path');
          else {
            const runnable = this.assets.get(path);
            if (runnable === undefined) {
              this.report(
                'asset_unavailable',
                at('asset'),
                `the definition lists no asset '${path}'`,
              );
            } else if (!runnable) {
              this.report(
                'asset_invalid',
                at('asset'),
                `asset '${path}' names no interpreter and its extension implies none`,
              );
            }
          }
        }
        break;
      }
      case 'workflow': {
        if (has(object, 'workflow')) {
          const base = at('workflow');
          const reference = object['workflow'];
          if (!isObject(reference)) this.malformed(base, 'must be an object {name, revision}');
          else {
            this.checkKeys(reference, base, ['name', 'revision'], ['name', 'revision']);
            if (has(reference, 'name'))
              this.checkRegisteredName(join(base, 'name'), reference['name']);
            if (has(reference, 'revision')) {
              const revision = reference['revision'];
              if (typeof revision !== 'string' || !isIdentifier(revision)) {
                this.malformed(
                  join(base, 'revision'),
                  'must be a revision identifier of [A-Za-z0-9._:/@-]',
                );
              }
            }
          }
        }
        break;
      }
      case 'action':
        if (has(object, 'action')) this.checkRegisteredName(at('action'), object['action']);
        break;
      case 'observe':
        if (has(object, 'observation'))
          this.checkRegisteredName(at('observation'), object['observation']);
        break;
      case 'sequence': {
        if (has(object, 'steps')) {
          const steps = object['steps'];
          if (!Array.isArray(steps)) this.malformed(at('steps'), 'must be an array of nodes');
          else if (steps.length === 0) this.malformed(at('steps'), 'must hold at least one step');
        }
        break;
      }
      case 'condition': {
        if (has(object, 'test')) this.checkExpression(at('test'), object['test'], 1);
        for (const key of ['whenTrue', 'whenFalse']) {
          if (has(object, key) && !isObject(object[key])) this.malformed(at(key), 'must be a node');
        }
        if (!has(object, 'whenTrue') && !has(object, 'whenFalse')) {
          this.malformed(at('whenTrue'), 'a condition needs a whenTrue or whenFalse branch');
        }
        break;
      }
      case 'parallel': {
        let count: number | undefined;
        if (has(object, 'branches')) {
          const branches = object['branches'];
          if (!Array.isArray(branches)) this.malformed(at('branches'), 'must be an array of nodes');
          else if (branches.length === 0)
            this.malformed(at('branches'), 'must hold at least one branch');
          else count = branches.length;
        }
        if (
          count !== undefined &&
          this.maxConcurrency !== undefined &&
          count > this.maxConcurrency
        ) {
          this.report(
            'limit_exceeded',
            at('branches'),
            `${count} branches exceed the definition's maxConcurrency of ${this.maxConcurrency}`,
          );
        }
        if (has(object, 'join')) this.checkJoin(at('join'), object['join'], count);
        break;
      }
      case 'forEach': {
        if (has(object, 'items')) this.checkExpression(at('items'), object['items'], 1);
        if (has(object, 'as')) {
          const name = object['as'];
          if (typeof name !== 'string') this.malformed(at('as'), 'must be a string');
          else if (!isNodeId(name)) {
            this.report(
              'invalid_identifier',
              at('as'),
              "a loop variable is a node-id-shaped name, not 'input' or 'state'",
            );
          }
        }
        if (has(object, 'itemKey')) {
          const key = object['itemKey'];
          if (typeof key !== 'string' || !isDottedPath(key)) {
            this.malformed(at('itemKey'), 'must be a dotted path inside each item');
          }
        }
        if (has(object, 'maxConcurrency')) {
          const limit = this.checkPositive(at('maxConcurrency'), object['maxConcurrency'], U32_MAX);
          if (
            limit !== undefined &&
            this.maxConcurrency !== undefined &&
            limit > this.maxConcurrency
          ) {
            this.report(
              'limit_exceeded',
              at('maxConcurrency'),
              `exceeds the definition's maxConcurrency of ${this.maxConcurrency}`,
            );
          }
        }
        if (has(object, 'body') && !isObject(object['body']))
          this.malformed(at('body'), 'must be a node');
        break;
      }
      case 'wait': {
        if (has(object, 'until')) this.checkWaitCondition(at('until'), object['until']);
        if (has(object, 'timeoutSeconds')) {
          this.checkPositive(
            at('timeoutSeconds'),
            object['timeoutSeconds'],
            MAX_WAIT_TIMEOUT_SECONDS,
          );
        }
        break;
      }
      case 'repeatUntil': {
        if (has(object, 'until')) this.checkExpression(at('until'), object['until'], 1);
        if (has(object, 'maxIterations')) {
          const limit = this.checkPositive(at('maxIterations'), object['maxIterations'], U32_MAX);
          if (
            limit !== undefined &&
            this.maxIterations !== undefined &&
            limit > this.maxIterations
          ) {
            this.report(
              'limit_exceeded',
              at('maxIterations'),
              `exceeds the definition's maxIterations of ${this.maxIterations}`,
            );
          }
        }
        if (has(object, 'carried')) this.checkCarried(at('carried'), object['carried']);
        if (has(object, 'body') && !isObject(object['body']))
          this.malformed(at('body'), 'must be a node');
        break;
      }
      case 'extension': {
        if (has(object, 'extension'))
          this.checkRegisteredName(at('extension'), object['extension']);
        if (has(object, 'version'))
          this.checkText(at('version'), object['version'], MAX_REGISTERED_NAME_LEN, true);
        break;
      }
      default:
        break;
    }
  }

  private checkBindings(field: string, bindings: unknown): void {
    if (!isObject(bindings)) {
      this.malformed(field, 'must be an object of binding name to expression');
      return;
    }
    for (const name of Object.keys(bindings)) {
      const bindingField = join(field, name);
      if (!isBindingName(name)) {
        this.report(
          'invalid_identifier',
          bindingField,
          "a binding name is 1..=64 characters of [A-Za-z0-9_-] starting with a letter or '_'",
        );
      }
      this.checkExpression(bindingField, bindings[name], 1);
    }
  }

  private checkJoin(field: string, policy: unknown, branches: number | undefined): void {
    if (!isObject(policy)) {
      this.malformed(field, 'must be an object with a mode');
      return;
    }
    const checkOnFailed = (): void => {
      if (has(policy, 'onFailed')) {
        const value = policy['onFailed'];
        if (value !== 'fail' && value !== 'exclude') {
          this.malformed(join(field, 'onFailed'), "must be 'fail' or 'exclude'");
        }
      }
    };
    const mode = own(policy, 'mode');
    if (mode === 'all') {
      this.checkKeys(policy, field, ['mode', 'onFailed'], []);
      checkOnFailed();
    } else if (mode === 'any') {
      this.checkKeys(policy, field, ['mode'], []);
    } else if (mode === 'quorum') {
      this.checkKeys(policy, field, ['mode', 'count', 'onFailed'], ['count']);
      checkOnFailed();
      if (has(policy, 'count')) {
        const max = branches ?? U32_MAX;
        if (!integerIn(policy['count'], 1, max)) {
          this.malformed(
            join(field, 'count'),
            `must be an integer in 1..=${max} (the number of branches)`,
          );
        }
      }
    } else {
      this.malformed(join(field, 'mode'), "must be 'all', 'any' or 'quorum'");
    }
  }

  private checkWaitCondition(field: string, until: unknown): void {
    if (!isObject(until)) {
      this.malformed(field, "must be an object with an 'on' discriminator");
      return;
    }
    const on = own(until, 'on');
    if (on === 'deadline') {
      this.checkKeys(until, field, ['on', 'at'], ['at']);
      if (has(until, 'at')) this.checkExpression(join(field, 'at'), until['at'], 1);
    } else if (on === 'event') {
      this.checkKeys(until, field, ['on', 'event', 'correlation'], ['event']);
      if (has(until, 'event')) {
        const event = until['event'];
        if (typeof event !== 'string' || !isIdentifier(event)) {
          this.malformed(
            join(field, 'event'),
            'must be an event name of [A-Za-z0-9._:/@-], starting with a letter or digit',
          );
        }
      }
      if (has(until, 'correlation')) {
        this.checkExpression(join(field, 'correlation'), until['correlation'], 1);
      }
    } else if (on === 'operation') {
      this.checkKeys(until, field, ['on', 'node'], ['node']);
      if (has(until, 'node') && typeof until['node'] !== 'string') {
        this.malformed(join(field, 'node'), 'must be a node id');
      }
    } else if (on === 'humanResponse') {
      this.checkKeys(until, field, ['on', 'question'], ['question']);
      if (has(until, 'question')) {
        this.checkText(join(field, 'question'), until['question'], MAX_QUESTION_CHARS, true);
      }
    } else {
      this.malformed(
        join(field, 'on'),
        "must be 'deadline', 'event', 'operation' or 'humanResponse'",
      );
    }
  }

  private checkCarried(field: string, carried: unknown): void {
    if (!Array.isArray(carried)) {
      this.malformed(field, 'must be an array of carried values');
      return;
    }
    const names = new Set<string>();
    carried.forEach((value, i) => {
      const base = index(field, i);
      if (!isObject(value)) {
        this.malformed(base, 'a carried value must be an object {name, initial, next}');
        return;
      }
      this.checkKeys(value, base, ['name', 'initial', 'next'], ['name', 'initial', 'next']);
      if (has(value, 'name')) {
        const name = value['name'];
        if (typeof name !== 'string') this.malformed(join(base, 'name'), 'must be a string');
        else if (!isNodeId(name)) {
          this.report(
            'invalid_identifier',
            join(base, 'name'),
            "a carried value's name is node-id-shaped, not 'input' or 'state'",
          );
        } else if (names.has(name)) {
          this.report(
            'invalid_identifier',
            join(base, 'name'),
            `carried value '${name}' is declared twice`,
          );
        } else names.add(name);
      }
      for (const key of ['initial', 'next']) {
        if (has(value, key)) this.checkExpression(join(base, key), value[key], 1);
      }
    });
  }

  private checkRequires(field: string, requires: unknown): void {
    if (!Array.isArray(requires)) {
      this.malformed(field, 'must be an array of feature requirements');
      return;
    }
    requires.forEach((requirement, i) => {
      const base = index(field, i);
      if (!isObject(requirement)) {
        this.malformed(base, 'a requirement must be an object');
        return;
      }
      this.checkKeys(
        requirement,
        base,
        [
          'name',
          'feature',
          'versionReq',
          'version_req',
          'attributes',
          'attributeConstraints',
          'attribute_constraints',
          'scopeRequired',
          'scope_required',
        ],
        [],
      );
      for (const [left, right] of [
        ['name', 'feature'],
        ['versionReq', 'version_req'],
        ['attributeConstraints', 'attribute_constraints'],
        ['scopeRequired', 'scope_required'],
      ] as const) {
        if (has(requirement, left) && has(requirement, right)) {
          this.malformed(join(base, right), `'${right}' repeats '${left}'`);
        }
      }
      const name = has(requirement, 'name') ? requirement['name'] : own(requirement, 'feature');
      if (name === undefined) this.malformed(join(base, 'name'), 'is required');
      else if (typeof name !== 'string' || !isFeatureName(name)) {
        const key = has(requirement, 'name') ? 'name' : 'feature';
        this.malformed(join(base, key), "must be a feature name '<group>.<name>'");
      }
      for (const key of ['versionReq', 'version_req']) {
        if (has(requirement, key)) {
          const req = requirement[key];
          if (typeof req !== 'string' || !isCanonicalVersionReq(req)) {
            this.malformed(
              join(base, key),
              "must be '*' or canonical comparators like '^1.2' or '>=1.0, <2.0'",
            );
          }
        }
      }
      if (has(requirement, 'attributes') && !isObject(requirement['attributes'])) {
        this.malformed(join(base, 'attributes'), 'must be an object');
      }
      for (const key of ['attributeConstraints', 'attribute_constraints']) {
        if (has(requirement, key))
          this.checkAttributeConstraints(join(base, key), requirement[key]);
      }
      for (const key of ['scopeRequired', 'scope_required']) {
        if (!has(requirement, key)) continue;
        const scope = requirement[key];
        let valid = false;
        if (scope === null) valid = true;
        else if (typeof scope === 'string')
          valid = scope === 'system_wide' || scope === 'singleton';
        else if (isObject(scope)) {
          const inner = own(scope, 'per_session_account');
          valid =
            Object.keys(scope).length === 1 &&
            isObject(inner) &&
            Object.keys(inner).length === 1 &&
            has(inner, 'max_concurrent') &&
            integerIn(inner['max_concurrent'], 0, U16_MAX);
        }
        if (!valid) {
          this.malformed(
            join(base, key),
            "must be 'system_wide', 'singleton' or {per_session_account: {max_concurrent}}",
          );
        }
      }
    });
  }

  private checkAttributeConstraints(field: string, constraints: unknown): void {
    if (!Array.isArray(constraints)) {
      this.malformed(field, 'must be an array of attribute constraints');
      return;
    }
    constraints.forEach((constraint, i) => {
      let valid = false;
      if (isObject(constraint) && Object.keys(constraint).length === 1) {
        const variant = Object.keys(constraint)[0]!;
        const body = constraint[variant];
        if (isObject(body)) {
          const keys = Object.keys(body);
          const keyOk = typeof own(body, 'key') === 'string';
          if (variant === 'equals' || variant === 'contains') {
            valid = keys.length === 2 && keyOk && has(body, 'value');
          } else if (variant === 'one_of') {
            valid = keys.length === 2 && keyOk && Array.isArray(own(body, 'values'));
          }
        }
      }
      if (!valid) {
        this.malformed(
          index(field, i),
          'must be {equals: {key, value}}, {one_of: {key, values}} or {contains: {key, value}}',
        );
      }
    });
  }

  private checkExpression(field: string, raw: unknown, depth: number): void {
    if (depth > MAX_EXPRESSION_DEPTH) {
      this.report(
        'limit_exceeded',
        field,
        `expressions nest ${depth} deep here; the limit is ${MAX_EXPRESSION_DEPTH}`,
      );
      return;
    }
    if (!isObject(raw)) {
      this.malformed(field, "an expression must be an object with an 'op'");
      return;
    }
    if (!has(raw, 'op')) {
      this.malformed(join(field, 'op'), 'is required');
      return;
    }
    const op = raw['op'];
    if (typeof op !== 'string') {
      this.malformed(join(field, 'op'), 'must be a string');
      return;
    }
    if (
      !(EXPRESSION_OPERATORS as readonly string[]).includes(op) ||
      !this.contract.expressionOperators.includes(op)
    ) {
      this.report(
        'unsupported_operator',
        join(field, 'op'),
        `expression operator '${op}' is not supported; supported: [${this.contract.expressionOperators.join(', ')}]`,
      );
      return;
    }
    switch (op) {
      case 'ref':
      case 'exists': {
        this.checkKeys(raw, field, ['op', 'path'], ['path']);
        if (has(raw, 'path')) {
          const path = raw['path'];
          if (typeof path !== 'string' || !isDottedPath(path)) {
            this.malformed(join(field, 'path'), 'must be a dotted reference path');
          }
        }
        break;
      }
      case 'literal':
        this.checkKeys(raw, field, ['op', 'value'], ['value']);
        break;
      case 'eq':
      case 'ne':
      case 'lt':
      case 'le':
      case 'gt':
      case 'ge':
        this.checkKeys(raw, field, ['op', 'left', 'right'], ['left', 'right']);
        for (const key of ['left', 'right']) {
          if (has(raw, key)) this.checkExpression(join(field, key), raw[key], depth + 1);
        }
        break;
      case 'and':
      case 'or': {
        this.checkKeys(raw, field, ['op', 'args'], ['args']);
        if (has(raw, 'args')) {
          const args = raw['args'];
          if (!Array.isArray(args))
            this.malformed(join(field, 'args'), 'must be an array of expressions');
          else if (args.length === 0)
            this.malformed(join(field, 'args'), 'must hold at least one expression');
          else {
            args.forEach((arg, i) =>
              this.checkExpression(index(join(field, 'args'), i), arg, depth + 1),
            );
          }
        }
        break;
      }
      case 'not':
      case 'length':
        this.checkKeys(raw, field, ['op', 'arg'], ['arg']);
        if (has(raw, 'arg')) this.checkExpression(join(field, 'arg'), raw['arg'], depth + 1);
        break;
      default:
        break;
    }
  }
}

function isUtf8(bytes: Uint8Array): boolean {
  try {
    new TextDecoder('utf-8', { fatal: true }).decode(bytes);
    return true;
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------------------
// Phase 2: semantics
// ---------------------------------------------------------------------------

type Ty = 'any' | 'boolean' | 'number' | 'string' | 'array' | 'object' | 'null';

function tyOfValue(value: unknown): Ty {
  if (value === null) return 'null';
  if (typeof value === 'boolean') return 'boolean';
  if (typeof value === 'number') return 'number';
  if (typeof value === 'string') return 'string';
  if (Array.isArray(value)) return 'array';
  return 'object';
}

function tyOfSchema(schema: unknown): Ty {
  const type = isObject(schema) ? own(schema, 'type') : undefined;
  switch (type) {
    case 'boolean':
      return 'boolean';
    case 'number':
    case 'integer':
      return 'number';
    case 'string':
      return 'string';
    case 'array':
      return 'array';
    case 'object':
      return 'object';
    case 'null':
      return 'null';
    default:
      return 'any';
  }
}

function fits(ty: Ty, allowed: Ty[]): boolean {
  return ty === 'any' || allowed.includes(ty);
}

type Point = { before: number } | { after: number | undefined };

interface Scope {
  visible: Set<number>;
  loopVars: Array<[string, unknown]>;
  states: string[];
}

function cloneScope(scope: Scope): Scope {
  return {
    visible: new Set(scope.visible),
    loopVars: [...scope.loopVars],
    states: [...scope.states],
  };
}

type Placement = 'after' | 'concurrent' | 'hidden';

function semantics(raw: JsonObject, nodes: NodeEntry[], diagnostics: GraphDiagnostic[]): void {
  if (nodes.length === 0) return;
  const sem = new Semantics(raw, nodes);
  const exports = sem.walk(0, { visible: new Set(), loopVars: [], states: [] });
  const finalScope: Scope = { visible: new Set(exports), loopVars: [], states: [] };
  if (has(raw, 'output'))
    sem.expression(raw['output'], 'output', { after: undefined }, finalScope, undefined);
  const policies = own(raw, 'policies');
  const completion = isObject(policies) ? own(policies, 'completion') : undefined;
  if (isObject(completion) && has(completion, 'predicate')) {
    const ty = sem.expression(
      completion['predicate'],
      'policies.completion.predicate',
      { after: undefined },
      finalScope,
      undefined,
    );
    sem.require(
      ty,
      ['boolean'],
      'policies.completion.predicate',
      undefined,
      'a completion predicate',
    );
  }
  sem.checkWaitCycles();
  diagnostics.push(...sem.diagnostics);
}

class Semantics {
  readonly diagnostics: GraphDiagnostic[] = [];
  private readonly byId = new Map<string, number>();
  private readonly inputSchema: unknown;
  private readonly allLoopVars = new Set<string>();
  private readonly allStates = new Set<string>();
  private readonly concurrentWaits: Array<[number, number]> = [];

  constructor(
    raw: JsonObject,
    private readonly nodes: NodeEntry[],
  ) {
    nodes.forEach((node, i) => this.byId.set(node.id, i));
    this.inputSchema = own(raw, 'inputSchema');
    for (const node of nodes) {
      if (node.kind === 'forEach') {
        const name = str(own(node.raw, 'as'));
        if (name !== undefined) this.allLoopVars.add(name);
      }
      if (node.kind === 'repeatUntil') {
        const carried = own(node.raw, 'carried');
        if (Array.isArray(carried)) {
          for (const value of carried) {
            const name = isObject(value) ? str(own(value, 'name')) : undefined;
            if (name !== undefined) this.allStates.add(name);
          }
        }
      }
    }
  }

  private report(
    code: GraphDiagnosticCode,
    field: string,
    node: number | undefined,
    message: string,
  ): void {
    const diagnostic: GraphDiagnostic = { code, field, message };
    if (node !== undefined) diagnostic.node = this.nodes[node]!.id;
    this.diagnostics.push(diagnostic);
  }

  require(ty: Ty, allowed: Ty[], field: string, node: number | undefined, what: string): void {
    if (!fits(ty, allowed)) {
      this.report(
        'type_mismatch',
        field,
        node,
        `${what} must be ${allowed.join(' or ')}, not ${ty}`,
      );
    }
  }

  private field(node: number, key: string): string {
    return join(this.nodes[node]!.field, key);
  }

  walk(i: number, scope: Scope): number[] {
    const node = this.nodes[i]!;
    const raw = node.raw;
    switch (node.kind) {
      case 'session':
      case 'script':
      case 'workflow':
      case 'action':
      case 'observe':
        this.bindings(i, scope);
        return [i];
      case 'extension':
        return [i];
      case 'wait':
        this.wait(i, scope);
        return [i];
      case 'sequence': {
        const inner = cloneScope(scope);
        const exported: number[] = [];
        for (const child of node.children) {
          const out = this.walk(child, inner);
          out.forEach(n => inner.visible.add(n));
          exported.push(...out);
        }
        return exported;
      }
      case 'condition': {
        const field = this.field(i, 'test');
        if (has(raw, 'test')) {
          const test = raw['test'];
          const ty = this.expression(test, field, { before: i }, scope, i);
          this.require(ty, ['boolean'], field, i, "a condition's test");
          if (isObject(test) && own(test, 'op') === 'literal') {
            this.report('constant_test', field, i, 'a constant test makes one branch unreachable');
          }
        }
        for (const child of node.children) this.walk(child, scope);
        return [];
      }
      case 'parallel': {
        const exported: number[] = [];
        for (const child of node.children) exported.push(...this.walk(child, scope));
        return joinsAllOrFails(raw) ? exported : [];
      }
      case 'forEach': {
        const itemsField = this.field(i, 'items');
        let itemSchema: unknown = undefined;
        if (has(raw, 'items')) {
          const items = raw['items'];
          const ty = this.expression(items, itemsField, { before: i }, scope, i);
          this.require(ty, ['array'], itemsField, i, "a for-each's items");
          itemSchema = this.itemSchema(items, scope);
          // The definition is a tree, so every node is reachable from `body`
          // unless a constant closes the way: a literal test, or a for-each
          // over a literal empty list.
          if (
            isObject(items) &&
            own(items, 'op') === 'literal' &&
            Array.isArray(own(items, 'value')) &&
            (own(items, 'value') as unknown[]).length === 0
          ) {
            this.report(
              'constant_test',
              itemsField,
              i,
              'a for-each over an empty literal list never runs its body',
            );
          }
        }
        const inner = cloneScope(scope);
        const name = str(own(raw, 'as'));
        if (name !== undefined) {
          if (this.byId.has(name) || scope.loopVars.some(([n]) => n === name)) {
            this.report(
              'invalid_identifier',
              this.field(i, 'as'),
              i,
              `loop variable '${name}' shadows a node id or an enclosing loop variable`,
            );
          }
          inner.loopVars.push([name, itemSchema]);
        }
        for (const child of node.children) this.walk(child, inner);
        return [];
      }
      case 'repeatUntil': {
        const carriedRaw = own(raw, 'carried');
        const carried: unknown[] = Array.isArray(carriedRaw) ? carriedRaw : [];
        carried.forEach((value, k) => {
          if (!isObject(value)) return;
          const base = index(this.field(i, 'carried'), k);
          const name = str(own(value, 'name'));
          if (name !== undefined && scope.states.includes(name)) {
            this.report(
              'invalid_identifier',
              join(base, 'name'),
              i,
              `carried value '${name}' shadows an enclosing loop's carried value`,
            );
          }
          if (has(value, 'initial')) {
            this.expression(value['initial'], join(base, 'initial'), { before: i }, scope, i);
          }
        });
        const inner = cloneScope(scope);
        for (const value of carried) {
          const name = isObject(value) ? str(own(value, 'name')) : undefined;
          if (name !== undefined) inner.states.push(name);
        }
        const exported: number[] = [];
        for (const child of node.children) exported.push(...this.walk(child, inner));
        const after = cloneScope(inner);
        exported.forEach(n => after.visible.add(n));
        carried.forEach((value, k) => {
          if (isObject(value) && has(value, 'next')) {
            const field = join(index(this.field(i, 'carried'), k), 'next');
            this.expression(value['next'], field, { after: i }, after, i);
          }
        });
        const untilField = this.field(i, 'until');
        if (has(raw, 'until')) {
          const until = raw['until'];
          const ty = this.expression(until, untilField, { after: i }, after, i);
          this.require(ty, ['boolean'], untilField, i, "a repeat's until");
          if (isObject(until) && own(until, 'op') === 'literal') {
            this.report(
              'constant_test',
              untilField,
              i,
              'a constant until either never repeats or can never converge',
            );
          }
        }
        return exported;
      }
      default:
        return [];
    }
  }

  private bindings(i: number, scope: Scope): void {
    // A computed session prompt is read where the node's inputs are, and must
    // be a string.
    if (this.nodes[i]!.kind === 'session') {
      const prompt = own(this.nodes[i]!.raw, 'prompt');
      if (isObject(prompt)) {
        const field = this.field(i, 'prompt');
        const ty = this.expression(prompt, field, { before: i }, scope, i);
        this.require(ty, ['string'], field, i, "a session's prompt");
      }
    }
    const bindings = own(this.nodes[i]!.raw, 'input');
    if (!isObject(bindings)) return;
    for (const name of Object.keys(bindings)) {
      const field = join(this.field(i, 'input'), name);
      this.expression(bindings[name], field, { before: i }, scope, i);
    }
  }

  private wait(i: number, scope: Scope): void {
    const until = own(this.nodes[i]!.raw, 'until');
    if (!isObject(until)) return;
    const base = this.field(i, 'until');
    const on = own(until, 'on');
    if (on === 'deadline') {
      if (has(until, 'at')) {
        const field = join(base, 'at');
        const ty = this.expression(until['at'], field, { before: i }, scope, i);
        this.require(ty, ['string'], field, i, 'a deadline');
      }
    } else if (on === 'event') {
      if (has(until, 'correlation')) {
        const field = join(base, 'correlation');
        const ty = this.expression(until['correlation'], field, { before: i }, scope, i);
        this.require(ty, ['string', 'number'], field, i, 'a correlation key');
      }
    } else if (on === 'operation') {
      const field = join(base, 'node');
      const targetId = str(own(until, 'node'));
      if (targetId === undefined) return;
      const target = this.byId.get(targetId);
      if (target === undefined) {
        this.report('unknown_reference', field, i, `there is no node '${targetId}' to wait on`);
        return;
      }
      if (target === i) {
        this.report('dependency_cycle', field, i, 'a wait cannot wait on itself');
        return;
      }
      const kind = this.nodes[target]!.kind;
      if (!OPERATION_KINDS.includes(kind) && kind !== 'wait') {
        this.report(
          'unknown_port',
          field,
          i,
          `'${targetId}' is a ${kind} node, which has no result to wait on`,
        );
        return;
      }
      if (scope.visible.has(target)) return;
      const placement = this.classify({ before: i }, target);
      if (placement === 'concurrent' && this.guaranteedInBranch(target, i)) {
        this.concurrentWaits.push([i, target]);
      } else if (placement === 'after') {
        this.report(
          'dependency_cycle',
          field,
          i,
          `'${targetId}' can only run after this wait completes`,
        );
      } else {
        this.report(
          'reference_out_of_scope',
          field,
          i,
          `'${targetId}' is not guaranteed to run exactly once where this wait can see it`,
        );
      }
    }
  }

  private itemSchema(items: unknown, scope: Scope): unknown {
    if (!isObject(items) || own(items, 'op') !== 'ref') return undefined;
    const path = str(own(items, 'path'));
    if (path === undefined) return undefined;
    const schema = this.rootSchema(path, scope);
    if (schema === undefined) return undefined;
    const resolved = resolvePort(schema, path.split('.').slice(1));
    if (!resolved.ok || resolved.schema === undefined) return undefined;
    const itemSchema = isObject(resolved.schema) ? own(resolved.schema, 'items') : undefined;
    return isObject(itemSchema) || typeof itemSchema === 'boolean' ? itemSchema : undefined;
  }

  private rootSchema(path: string, scope: Scope): unknown {
    const root = path.split('.')[0]!;
    if (root === 'input') return this.inputSchema;
    for (let k = scope.loopVars.length - 1; k >= 0; k--) {
      if (scope.loopVars[k]![0] === root) return scope.loopVars[k]![1];
    }
    const target = this.byId.get(root);
    if (target === undefined) return undefined;
    return scope.visible.has(target) ? this.portSchema(target) : undefined;
  }

  private portSchema(i: number): unknown {
    const node = this.nodes[i]!;
    if (OPERATION_KINDS.includes(node.kind)) return own(node.raw, 'outputSchema');
    if (node.kind === 'wait') {
      const until = own(node.raw, 'until');
      if (isObject(until) && own(until, 'on') === 'operation') {
        const targetId = str(own(until, 'node'));
        const target = targetId === undefined ? undefined : this.byId.get(targetId);
        if (target !== undefined && OPERATION_KINDS.includes(this.nodes[target]!.kind)) {
          return own(this.nodes[target]!.raw, 'outputSchema');
        }
      }
    }
    return undefined;
  }

  expression(
    raw: unknown,
    field: string,
    point: Point,
    scope: Scope,
    node: number | undefined,
  ): Ty {
    if (!isObject(raw)) return 'any';
    const op = own(raw, 'op');
    const sub = (key: string): string => join(field, key);
    switch (op) {
      case 'literal':
        return has(raw, 'value') ? tyOfValue(raw['value']) : 'any';
      case 'ref':
      case 'exists': {
        const path = str(own(raw, 'path')) ?? '';
        const ty = this.reference(path, sub('path'), point, scope, node, op === 'exists');
        return op === 'exists' ? 'boolean' : ty;
      }
      case 'eq':
      case 'ne':
        for (const key of ['left', 'right']) {
          if (has(raw, key)) this.expression(raw[key], sub(key), point, scope, node);
        }
        return 'boolean';
      case 'lt':
      case 'le':
      case 'gt':
      case 'ge': {
        const types: Ty[] = [];
        for (const key of ['left', 'right']) {
          if (has(raw, key)) {
            const ty = this.expression(raw[key], sub(key), point, scope, node);
            this.require(
              ty,
              ['number', 'string'],
              sub(key),
              node,
              "an ordered comparison's operand",
            );
            types.push(ty);
          }
        }
        if (types.length === 2) {
          const [left, right] = types as [Ty, Ty];
          if (
            left !== 'any' &&
            right !== 'any' &&
            left !== right &&
            fits(left, ['number', 'string']) &&
            fits(right, ['number', 'string'])
          ) {
            this.report('type_mismatch', sub('right'), node, `compares a ${left} with a ${right}`);
          }
        }
        return 'boolean';
      }
      case 'and':
      case 'or': {
        const args = own(raw, 'args');
        if (Array.isArray(args)) {
          args.forEach((arg, k) => {
            const argField = index(sub('args'), k);
            const ty = this.expression(arg, argField, point, scope, node);
            this.require(ty, ['boolean'], argField, node, 'a logical operand');
          });
        }
        return 'boolean';
      }
      case 'not':
        if (has(raw, 'arg')) {
          const ty = this.expression(raw['arg'], sub('arg'), point, scope, node);
          this.require(ty, ['boolean'], sub('arg'), node, 'a logical operand');
        }
        return 'boolean';
      case 'length':
        if (has(raw, 'arg')) {
          const ty = this.expression(raw['arg'], sub('arg'), point, scope, node);
          this.require(ty, ['array', 'string', 'object'], sub('arg'), node, "length's operand");
        }
        return 'number';
      default:
        return 'any';
    }
  }

  private reference(
    path: string,
    field: string,
    point: Point,
    scope: Scope,
    node: number | undefined,
    exists: boolean,
  ): Ty {
    const segments = path.split('.');
    const root = segments[0]!;
    const rest = segments.slice(1);
    const port = (schema: unknown, what: string): Ty => {
      if (schema === undefined) return 'any';
      const resolved = resolvePort(schema, rest);
      if (resolved.ok) return tyOfSchema(resolved.schema);
      this.report('unknown_port', field, node, `${what}: ${resolved.problem}`);
      return 'any';
    };
    if (root === 'input') return port(this.inputSchema, 'the workflow input');
    if (root === 'state') {
      const name = rest[0];
      if (name === undefined) {
        this.report('unknown_reference', field, node, "'state' needs a carried value's name");
        return 'any';
      }
      if (!scope.states.includes(name)) {
        const code = this.allStates.has(name) ? 'reference_out_of_scope' : 'unknown_reference';
        this.report(code, field, node, `no enclosing repeat carries '${name}'`);
      }
      return 'any';
    }
    for (let k = scope.loopVars.length - 1; k >= 0; k--) {
      if (scope.loopVars[k]![0] === root)
        return port(scope.loopVars[k]![1], `loop variable '${root}'`);
    }
    const target = this.byId.get(root);
    if (target === undefined) {
      const code = this.allLoopVars.has(root) ? 'reference_out_of_scope' : 'unknown_reference';
      this.report(
        code,
        field,
        node,
        `'${root}' names no input, state, loop variable or node in scope`,
      );
      return 'any';
    }
    const kind = this.nodes[target]!.kind;
    if (!OPERATION_KINDS.includes(kind) && kind !== 'wait' && kind !== 'extension') {
      this.report(
        'unknown_port',
        field,
        node,
        `'${root}' is a ${kind} node, which has no result; reference a node inside it`,
      );
      return 'any';
    }
    if (exists && kind === 'observe') {
      this.report(
        'unknown_coerced',
        field,
        node,
        `exists() over observation '${root}' would read an unknown observation as false; test the observation's declared result instead`,
      );
    }
    if (!scope.visible.has(target)) {
      const placement = this.classify(point, target);
      if (placement === 'after') {
        this.report(
          'dependency_cycle',
          field,
          node,
          `'${root}' can only run after the point that reads it`,
        );
      } else if (placement === 'concurrent') {
        this.report(
          'reference_out_of_scope',
          field,
          node,
          `'${root}' runs concurrently with the point that reads it; join first`,
        );
      } else {
        this.report(
          'reference_out_of_scope',
          field,
          node,
          `'${root}' is not guaranteed to have a result where it is read`,
        );
      }
      return 'any';
    }
    return port(this.portSchema(target), `node '${root}'`);
  }

  private ancestors(i: number): number[] {
    const chain = [i];
    let cursor = this.nodes[i]!.parent;
    while (cursor !== undefined) {
      chain.push(cursor);
      cursor = this.nodes[cursor]!.parent;
    }
    return chain.reverse();
  }

  private classify(point: Point, target: number): Placement {
    const targetChain = this.ancestors(target);
    let owner: number;
    let before: boolean;
    if ('before' in point) {
      owner = point.before;
      before = true;
    } else if (point.after !== undefined) {
      owner = point.after;
      before = false;
    } else {
      return 'hidden';
    }
    if (targetChain.includes(owner)) return before ? 'after' : 'hidden';
    const ownerChain = this.ancestors(owner);
    let common = 0;
    while (
      common < ownerChain.length &&
      common < targetChain.length &&
      ownerChain[common] === targetChain[common]
    ) {
      common += 1;
    }
    if (common === 0 || common >= ownerChain.length || common >= targetChain.length)
      return 'hidden';
    const lca = ownerChain[common - 1]!;
    const ownerSlot = this.nodes[ownerChain[common]!]!.slot;
    const targetSlot = this.nodes[targetChain[common]!]!.slot;
    const kind = this.nodes[lca]!.kind;
    if (kind === 'sequence' && targetSlot > ownerSlot) return 'after';
    if (kind === 'parallel') return 'concurrent';
    return 'hidden';
  }

  private guaranteedInBranch(target: number, wait: number): boolean {
    const waitChain = this.ancestors(wait);
    let cursor = this.nodes[target]!.parent;
    while (cursor !== undefined) {
      if (waitChain.includes(cursor)) return true;
      const node = this.nodes[cursor]!;
      const ok =
        node.kind === 'sequence' || (node.kind === 'parallel' && joinsAllOrFails(node.raw));
      if (!ok) return false;
      cursor = node.parent;
    }
    return true;
  }

  checkWaitCycles(): void {
    if (this.concurrentWaits.length === 0) return;
    const count = this.nodes.length;
    const edges: number[][] = Array.from({ length: count * 2 }, () => []);
    this.nodes.forEach((node, i) => {
      if (node.children.length === 0) edges[2 * i]!.push(2 * i + 1);
      for (const child of node.children) {
        edges[2 * i]!.push(2 * child);
        edges[2 * child + 1]!.push(2 * i + 1);
      }
      if (node.kind === 'sequence') {
        for (let k = 0; k + 1 < node.children.length; k++) {
          edges[2 * node.children[k]! + 1]!.push(2 * node.children[k + 1]!);
        }
      }
    });
    for (const [wait, target] of this.concurrentWaits) edges[2 * target + 1]!.push(2 * wait + 1);
    for (const [wait, target] of this.concurrentWaits) {
      if (reaches(edges, 2 * wait + 1, 2 * target + 1)) {
        this.report(
          'dependency_cycle',
          join(this.field(wait, 'until'), 'node'),
          wait,
          `waiting on '${this.nodes[target]!.id}' closes a cycle of waits across branches`,
        );
      }
    }
  }
}

function joinsAllOrFails(raw: JsonObject): boolean {
  const policy = own(raw, 'join');
  if (!isObject(policy) || own(policy, 'mode') !== 'all') return false;
  return (own(policy, 'onFailed') ?? 'fail') === 'fail';
}

function reaches(edges: number[][], from: number, to: number): boolean {
  const seen = new Array<boolean>(edges.length).fill(false);
  const stack = [from];
  while (stack.length > 0) {
    const at = stack.pop()!;
    if (at === to) return true;
    if (seen[at]) continue;
    seen[at] = true;
    stack.push(...edges[at]!);
  }
  return false;
}

type Resolution = { ok: true; schema: unknown } | { ok: false; problem: string };

/**
 * Follow `segments` into `schema` (Rust `resolve_port`): the declared
 * properties of an object ARE its port, so a segment outside `properties` is
 * an error unless `additionalProperties` admits it.
 */
function resolvePort(schema: unknown, segments: string[]): Resolution {
  let current: unknown = schema;
  for (let k = 0; k < segments.length; k++) {
    const segment = segments[k]!;
    if (current === undefined) return { ok: true, schema: undefined };
    if (!isObject(current)) {
      if (current === false) return { ok: false, problem: 'the schema admits no value' };
      return { ok: true, schema: undefined };
    }
    const prefix = k === 0 ? 'the result' : segments.slice(0, k).join('.');
    const type = own(current, 'type');
    if (
      type === 'string' ||
      type === 'number' ||
      type === 'integer' ||
      type === 'boolean' ||
      type === 'null'
    ) {
      return { ok: false, problem: `'${prefix}' is a ${type}; it has no field '${segment}'` };
    }
    if (type === 'array') {
      if (DIGITS.test(segment)) {
        current = own(current, 'items');
        continue;
      }
      return {
        ok: false,
        problem: `'${prefix}' is an array; index it with a number, not '${segment}'`,
      };
    }
    const properties = own(current, 'properties');
    const additional = own(current, 'additionalProperties');
    if (isObject(properties)) {
      if (has(properties, segment)) {
        current = properties[segment];
        continue;
      }
      if (additional === undefined || additional === false) {
        return {
          ok: false,
          problem: `field '${segment}' is not declared by the schema of '${prefix}'`,
        };
      }
      current = additional === true ? undefined : additional;
    } else {
      current = isObject(additional) ? additional : undefined;
    }
  }
  return { ok: true, schema: current };
}

// ---------------------------------------------------------------------------
// Normalization and canonical JSON
// ---------------------------------------------------------------------------

/**
 * Apply the typed contract's serde defaults to a VALID definition, so the
 * result is exactly what the server's `serde_json::to_value(&definition)`
 * holds: empty collections omitted, `policies.resources` always present,
 * join `onFailed` defaulted to `fail`, extension `payload` defaulted to null,
 * and feature requirements in their long form.
 */
export function normalizeWorkflowDefinition(definition: unknown): JsonObject {
  if (!isObject(definition)) throw new TypeError('a workflow definition must be an object');
  const out: JsonObject = {
    id: definition['id'],
    schemaVersion: definition['schemaVersion'],
  };
  for (const key of ['description', 'inputSchema', 'outputSchema']) {
    if (has(definition, key)) out[key] = definition[key];
  }
  out['body'] = normalizeNode(definition['body']);
  if (has(definition, 'output')) out['output'] = definition['output'];
  const assets = own(definition, 'assets');
  if (Array.isArray(assets) && assets.length > 0) {
    out['assets'] = assets.map(asset => {
      const a = asset as JsonObject;
      const ref: JsonObject = { path: a['path'], digest: a['digest'] };
      for (const key of ['interpreter', 'adapterVersion']) if (has(a, key)) ref[key] = a[key];
      const caps = own(a, 'requiredCapabilities');
      if (Array.isArray(caps) && caps.length > 0) ref['requiredCapabilities'] = caps;
      return ref;
    });
  }
  const policies = own(definition, 'policies');
  const normalizedPolicies: JsonObject = {};
  if (isObject(policies) && has(policies, 'completion')) {
    normalizedPolicies['completion'] = policies['completion'];
  }
  normalizedPolicies['resources'] =
    isObject(policies) && isObject(own(policies, 'resources')) ? own(policies, 'resources') : {};
  out['policies'] = normalizedPolicies;
  return out;
}

function copyPresent(from: JsonObject, to: JsonObject, keys: string[]): void {
  for (const key of keys) if (has(from, key)) to[key] = from[key];
}

function nonEmptyBindings(from: JsonObject, to: JsonObject): void {
  const input = own(from, 'input');
  if (isObject(input) && Object.keys(input).length > 0) to['input'] = input;
}

function normalizeNode(raw: unknown): JsonObject {
  const node = raw as JsonObject;
  const kind = node['kind'] as string;
  const out: JsonObject = { kind, id: node['id'] };
  switch (kind) {
    case 'session': {
      out['role'] = node['role'];
      out['prompt'] = node['prompt'];
      nonEmptyBindings(node, out);
      copyPresent(node, out, ['outputSchema']);
      const requires = own(node, 'requires');
      if (Array.isArray(requires) && requires.length > 0) {
        out['requires'] = requires.map(r => normalizeRequirement(r as JsonObject));
      }
      copyPresent(node, out, ['tier']);
      break;
    }
    case 'script':
      out['asset'] = node['asset'];
      copyPresent(node, out, ['description']);
      nonEmptyBindings(node, out);
      copyPresent(node, out, ['outputSchema']);
      break;
    case 'workflow':
    case 'action':
    case 'observe': {
      const key = kind === 'workflow' ? 'workflow' : kind === 'action' ? 'action' : 'observation';
      out[key] = node[key];
      nonEmptyBindings(node, out);
      copyPresent(node, out, ['outputSchema']);
      break;
    }
    case 'sequence':
      out['steps'] = (node['steps'] as unknown[]).map(normalizeNode);
      break;
    case 'condition':
      out['test'] = node['test'];
      for (const key of ['whenTrue', 'whenFalse']) {
        if (has(node, key)) out[key] = normalizeNode(node[key]);
      }
      break;
    case 'parallel': {
      out['branches'] = (node['branches'] as unknown[]).map(normalizeNode);
      const policy = node['join'] as JsonObject;
      const mode = policy['mode'];
      if (mode === 'any') out['join'] = { mode };
      else if (mode === 'all') out['join'] = { mode, onFailed: own(policy, 'onFailed') ?? 'fail' };
      else
        out['join'] = { mode, count: policy['count'], onFailed: own(policy, 'onFailed') ?? 'fail' };
      break;
    }
    case 'forEach':
      out['items'] = node['items'];
      out['as'] = node['as'];
      out['itemKey'] = node['itemKey'];
      out['body'] = normalizeNode(node['body']);
      copyPresent(node, out, ['maxConcurrency']);
      break;
    case 'wait': {
      const until = node['until'] as JsonObject;
      const on = until['on'];
      const normalized: JsonObject = { on };
      if (on === 'deadline') normalized['at'] = until['at'];
      else if (on === 'event') {
        normalized['event'] = until['event'];
        copyPresent(until, normalized, ['correlation']);
      } else if (on === 'operation') normalized['node'] = until['node'];
      else normalized['question'] = until['question'];
      out['until'] = normalized;
      copyPresent(node, out, ['timeoutSeconds']);
      break;
    }
    case 'repeatUntil': {
      out['body'] = normalizeNode(node['body']);
      out['until'] = node['until'];
      out['maxIterations'] = node['maxIterations'];
      const carried = own(node, 'carried');
      if (Array.isArray(carried) && carried.length > 0) out['carried'] = carried;
      break;
    }
    case 'extension':
      out['extension'] = node['extension'];
      out['version'] = node['version'];
      out['payload'] = has(node, 'payload') ? node['payload'] : null;
      break;
    default:
      throw new TypeError(`unknown node kind '${kind}'`);
  }
  return out;
}

/**
 * A requirement in the long form `RequiredFeature` serializes to:
 * `attributes` sugar appended to the explicit constraints as `equals`
 * entries in key order, an absent `versionReq` as `*`.
 */
function normalizeRequirement(requirement: JsonObject): JsonObject {
  const explicit = (own(requirement, 'attributeConstraints') ??
    own(requirement, 'attribute_constraints') ??
    []) as unknown[];
  const attributes = own(requirement, 'attributes');
  const sugar = isObject(attributes)
    ? Object.keys(attributes)
        .sort(compareCodePoints)
        .map(key => ({ equals: { key, value: attributes[key] } }))
    : [];
  return {
    name: own(requirement, 'name') ?? own(requirement, 'feature'),
    version_req: own(requirement, 'versionReq') ?? own(requirement, 'version_req') ?? '*',
    attribute_constraints: [...explicit, ...sugar],
    scope_required: own(requirement, 'scopeRequired') ?? own(requirement, 'scope_required') ?? null,
  };
}

/** A layout as `WorkflowLayout` serializes: `nodes` always, `collapsed` when non-empty. */
export function normalizeWorkflowLayout(layout: WorkflowLayout): JsonObject {
  const nodes: JsonObject = {};
  for (const [id, position] of Object.entries(layout.nodes ?? {})) {
    nodes[id] = { x: position.x, y: position.y };
  }
  const out: JsonObject = { nodes };
  if (layout.collapsed !== undefined && layout.collapsed.length > 0)
    out['collapsed'] = layout.collapsed;
  return out;
}

/**
 * Serialize a graph document canonically, byte for byte as the server's
 * `canonical_graph_json` does: object keys in code-point order, no
 * whitespace, strings escaped as serde_json escapes them, and every number in
 * its ECMAScript `Number.prototype.toString` form ({@link formatNumber}).
 */
export function canonicalJson(value: unknown): string {
  const parts: string[] = [];
  writeCanonical(value, parts);
  return parts.join('');
}

function writeCanonical(value: unknown, out: string[]): void {
  if (value === null) {
    out.push('null');
  } else if (typeof value === 'boolean') {
    out.push(value ? 'true' : 'false');
  } else if (typeof value === 'number') {
    out.push(formatNumber(value));
  } else if (typeof value === 'string') {
    out.push(escapeString(value));
  } else if (Array.isArray(value)) {
    out.push('[');
    value.forEach((item, i) => {
      if (i > 0) out.push(',');
      writeCanonical(item, out);
    });
    out.push(']');
  } else if (isObject(value)) {
    const keys = Object.keys(value)
      .filter(k => value[k] !== undefined)
      .sort(compareCodePoints);
    out.push('{');
    keys.forEach((key, i) => {
      if (i > 0) out.push(',');
      out.push(escapeString(key), ':');
      writeCanonical(value[key], out);
    });
    out.push('}');
  } else {
    throw new TypeError(`${typeof value} is not a JSON value`);
  }
}

/**
 * A number in its canonical form: ECMAScript's `Number::toString`
 * (ECMA-262 §6.1.6.1.20, <https://tc39.es/ecma262/#sec-numeric-types-number-tostring>;
 * RFC 8785 §3.2.2.3) — `12`, `0`, `0.000001`, `1e-7`, `5e-324`. The server
 * (`ecmascript_number`) and the Python SDK implement the same format.
 */
export function formatNumber(value: number): string {
  if (!Number.isFinite(value)) throw new TypeError('non-finite numbers are not JSON');
  return String(value);
}

/** A string as serde_json escapes it: `"`, `\`, the C escapes, other controls as `\u00xx`. */
function escapeString(text: string): string {
  let out = '"';
  for (const ch of text) {
    const c = ch.codePointAt(0)!;
    if (ch === '"') out += '\\"';
    else if (ch === '\\') out += '\\\\';
    else if (ch === '\n') out += '\\n';
    else if (ch === '\r') out += '\\r';
    else if (ch === '\t') out += '\\t';
    else if (c === 0x08) out += '\\b';
    else if (c === 0x0c) out += '\\f';
    else if (c < 0x20) out += `\\u${c.toString(16).padStart(4, '0')}`;
    else if (c >= 0xd800 && c <= 0xdfff) {
      throw new TypeError('a lone surrogate is not representable in a definition');
    } else out += ch;
  }
  return `${out}"`;
}

/** The canonical semantic serialization and digest of a valid definition. */
export interface CanonicalDefinition {
  /** Canonical JSON — the bytes the server's `WorkflowDefinition::canonical_json` produces. */
  canonical: string;
  /** `sha256:` of `canonical`: the definition's execution identity. */
  digest: string;
}

export function canonicalWorkflowDefinition(
  definition: WorkflowDefinition | JsonObject,
): CanonicalDefinition {
  const canonical = canonicalJson(normalizeWorkflowDefinition(definition));
  return { canonical, digest: `sha256:${sha256Hex(canonical)}` };
}

/** The canonical serialization of a layout, kept beside — never inside — its definition. */
export function canonicalWorkflowLayout(layout: WorkflowLayout): string {
  return canonicalJson(normalizeWorkflowLayout(layout));
}
