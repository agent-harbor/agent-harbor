/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The refinement round's guardrails: the checks that stand between a
 * well-meaning model and a destroyed specification.
 *
 * Every function here is PURE — text in, verdict out. That is deliberate: these
 * are the parts of the rigid round an operator must not be able to lose by
 * overriding a loop body, so they live beside the ledger reader and the
 * convergence gate rather than inside any one loop. The impure halves of the
 * same round (the git checkpoint, the durable ledger write) stay native and are
 * called as `ah` sub-tools; see `ah-lib/loops/refinement.ts`.
 *
 * The rules themselves come from `specs/Public/Spec-Writing.md`:
 *
 * - **Design-as-planned voice** — a spec states what the system IS, never what
 *   changed. An apply that narrates its own edit is a lint failure.
 * - **The gutting floor** — a model asked to regenerate a 2500-line spec has
 *   been observed returning a two-line summary that destroyed the file. A
 *   document that collapses to a small fraction of its length is refused,
 *   whatever the model claims it did.
 * - **Single source of truth** — one normalized key assigned two different
 *   values across a subsystem's documents is a contradiction, and a round that
 *   introduces one cannot converge.
 * - **On-topic reviews** — a reviewer that wandered onto a different subsystem
 *   is not evidence about this one.
 */

// ---------------------------------------------------------------------------
// Design-as-planned voice
// ---------------------------------------------------------------------------

/**
 * History/changelog wording that must never appear in a specification.
 *
 * The list is phrase-scoped rather than word-scoped on purpose: a bare
 * "updated" or "previously" false-positives on ordinary design prose ("…the
 * external anchor updated to the joined head" is runtime behaviour, not edit
 * history), and a false rejection discards an otherwise-complete apply.
 */
export const DESIGN_VOICE_BANNED_MARKERS: readonly string[] = [
  'previously documented',
  'previously said',
  'previously specified',
  'previously stated',
  'previously required',
  'changed from',
  'addresses issue',
  'addresses the issue',
  'review found',
  'as noted in the review',
  'per the review',
  'changelog',
  'was updated',
  'has been updated',
  'now updated',
  'we updated',
  'updated to reflect',
  'updated to address',
  'was fixed',
  'has been fixed',
  'now fixed',
  'we fixed',
];

/**
 * The lines present in `updated` that were not present in `original`.
 *
 * A multiset difference, not a set difference: a document that legitimately
 * repeats a line keeps the repeats it started with and only the surplus counts
 * as added.
 */
export function addedLines(original: string, updated: string): string[] {
  const counts = new Map<string, number>();
  for (const line of original.split('\n')) {
    counts.set(line, (counts.get(line) ?? 0) + 1);
  }

  const added: string[] = [];
  for (const line of updated.split('\n')) {
    const remaining = counts.get(line) ?? 0;
    if (remaining > 0) {
      counts.set(line, remaining - 1);
    } else {
      added.push(line);
    }
  }
  return added;
}

/** One voice violation: the banned phrase, and the added line carrying it. */
export interface VoiceViolation {
  marker: string;
  line: string;
}

/**
 * Every design-as-planned voice violation among the lines this edit ADDED.
 *
 * Scoped to added lines so a pre-existing slip elsewhere in a long document
 * cannot fail an unrelated round.
 */
export function designVoiceViolations(original: string, updated: string): VoiceViolation[] {
  const violations: VoiceViolation[] = [];
  for (const line of addedLines(original, updated)) {
    const lowered = line.toLowerCase();
    const marker = DESIGN_VOICE_BANNED_MARKERS.find(banned => lowered.includes(banned));
    if (marker !== undefined) {
      violations.push({ marker, line: line.trim() });
    }
  }
  return violations;
}

/**
 * Fatal wrapper over {@link designVoiceViolations}.
 *
 * Used where there is no repair loop to fall back on (the consolidation pass,
 * which regenerates a whole document). The apply path repairs instead: a single
 * slip in one added line must not discard an otherwise-complete round.
 */
export function lintDesignAsPlannedVoice(original: string, updated: string): void {
  const [first] = designVoiceViolations(original, updated);
  if (first) {
    throw new Error(
      `design-as-planned voice violation: found banned history marker ${JSON.stringify(first.marker)} ` +
        `in added line ${JSON.stringify(first.line)}`,
    );
  }
}

// ---------------------------------------------------------------------------
// The gutting floor
// ---------------------------------------------------------------------------

/**
 * A document may not shrink below this fraction of its original length.
 *
 * A floor, not the primary protection — the primary protection is that the
 * apply step EDITS in place instead of re-emitting the document. This catches
 * the case where it did so anyway.
 */
export const GUTTING_FLOOR_RATIO = 4;

/** UTF-8 byte length, matching the Rust `str::len()` this floor was tuned on. */
function byteLength(value: string): number {
  return new TextEncoder().encode(value).length;
}

/**
 * Whether an edit collapsed the document past the floor. `undefined` when the
 * document is fine; otherwise a description of the collapse.
 */
export function guttingFloorViolation(
  original: string,
  updated: string,
): { originalBytes: number; updatedBytes: number } | undefined {
  const originalBytes = byteLength(original.trim());
  if (originalBytes === 0) return undefined;
  const updatedBytes = byteLength(updated.trim());
  if (updatedBytes * GUTTING_FLOOR_RATIO < originalBytes) {
    return { originalBytes: byteLength(original), updatedBytes: byteLength(updated) };
  }
  return undefined;
}

/** Throwing form of {@link guttingFloorViolation}, naming the document. */
export function assertNotGutted(documentPath: string, original: string, updated: string): void {
  const collapse = guttingFloorViolation(original, updated);
  if (collapse) {
    throw new Error(
      `refine apply collapsed ${documentPath} from ${collapse.originalBytes} to ` +
        `${collapse.updatedBytes} bytes — refusing to accept a gutted document ` +
        '(the apply must edit in place, not rewrite)',
    );
  }
}

// ---------------------------------------------------------------------------
// Single-source-of-truth contradiction detection
// ---------------------------------------------------------------------------

/** One normalized `key -> value` assertion parsed from a document. */
export interface SourceOfTruthAssignment {
  key: string;
  value: string;
}

const ALPHANUMERIC = /[\p{L}\p{N}]/u;

function normalizeSotKey(raw: string): string {
  return Array.from(raw)
    .filter(ch => ALPHANUMERIC.test(ch) || /\s/u.test(ch) || ch === '-' || ch === '_')
    .join('')
    .split(/\s+/u)
    .filter(part => part.length > 0)
    .join(' ')
    .toLowerCase();
}

/** Strip every leading AND trailing character that appears in `chars`. */
function trimChars(value: string, chars: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && chars.includes(value[start]!)) start += 1;
  while (end > start && chars.includes(value[end - 1]!)) end -= 1;
  return value.slice(start, end);
}

function trimStartChars(value: string, chars: string): string {
  let start = 0;
  while (start < value.length && chars.includes(value[start]!)) start += 1;
  return value.slice(start);
}

function normalizeSotValue(raw: string): string {
  return trimChars(raw.trim(), '`"\'.* ')
    .split(/\s+/u)
    .filter(part => part.length > 0)
    .join(' ')
    .toLowerCase();
}

/**
 * Parse every `KEY: VALUE` / `KEY = VALUE` assignment from one document.
 *
 * Prose that merely contains a colon is excluded by requiring a compact,
 * identifier-like key with no sentence punctuation — otherwise every sentence
 * in a spec would register as a competing definition.
 */
export function parseSourceOfTruthAssignments(text: string): SourceOfTruthAssignment[] {
  const out: SourceOfTruthAssignment[] = [];
  for (const raw of text.split('\n')) {
    const line = trimStartChars(trimStartChars(raw.trim(), '-*+#').trim(), '`').trim();
    let separator = line.indexOf(':');
    if (separator < 0) separator = line.indexOf('=');
    if (separator < 0) continue;

    const keyRaw = line.slice(0, separator);
    const valueRaw = line.slice(separator + 1);
    const key = normalizeSotKey(keyRaw);
    const value = normalizeSotValue(valueRaw);
    if (key.length === 0 || value.length === 0) continue;
    if (key.split(' ').length > 4) continue;
    if (/[.!?]/u.test(keyRaw)) continue;
    out.push({ key, value });
  }
  return out;
}

/**
 * The normalized keys assigned two or more distinct values across `documents`
 * — the "not a single source of truth" set. Every key here is a contradiction.
 */
export function contradictoryKeys(documents: string[]): Set<string> {
  const valuesByKey = new Map<string, Set<string>>();
  for (const doc of documents) {
    for (const assignment of parseSourceOfTruthAssignments(doc)) {
      let values = valuesByKey.get(assignment.key);
      if (!values) {
        values = new Set<string>();
        valuesByKey.set(assignment.key, values);
      }
      values.add(assignment.value);
    }
  }
  const contradictory = new Set<string>();
  for (const [key, values] of valuesByKey) {
    if (values.size >= 2) contradictory.add(key);
  }
  return contradictory;
}

/**
 * How many keys became contradictory BECAUSE OF this round.
 *
 * A pre-existing contradiction is not re-charged to a round that did not cause
 * it, and resolving one never counts as introducing one.
 */
export function newlyIntroducedContradictions(before: Set<string>, after: Set<string>): number {
  let count = 0;
  for (const key of after) {
    if (!before.has(key)) count += 1;
  }
  return count;
}

// ---------------------------------------------------------------------------
// On-topic review detection
// ---------------------------------------------------------------------------

/** Minimum length for a token to count as distinctive subsystem vocabulary. */
export const MIN_DISTINCTIVE_TOKEN_LEN = 6;

/** Shared distinctive tokens needed before a review counts as on-topic. */
export const ON_TOPIC_TOKEN_THRESHOLD = 3;

/** Words too common to identify a subsystem, excluded from its vocabulary. */
const GENERIC_CONTENT_TOKENS = new Set([
  'should',
  'shall',
  'system',
  'design',
  'review',
  'section',
  'policy',
  'policies',
  'server',
  'client',
  'request',
  'requests',
  'response',
  'service',
  'services',
  'verify',
  'verified',
  'version',
  'example',
  'content',
  'control',
  'region',
  'regions',
  'default',
  'failure',
  'failover',
  'scenario',
  'recommended',
  'location',
  'problem',
  'severity',
  'finding',
  'findings',
  'specification',
  'document',
  'bundle',
  'external',
  'dependencies',
  'subsystem',
  'current',
  'update',
  'updated',
  'changed',
  'internal',
  'provider',
  'operation',
  'operations',
  'generation',
  'process',
  'processed',
  'support',
  'database',
  'network',
  'state',
  'states',
  'record',
  'records',
  'value',
  'values',
  'change',
  'changes',
  'column',
  'unique',
  'index',
  'table',
  'tables',
  'schema',
  'schemas',
  'identity',
  'identifier',
]);

/** What a bundle is ABOUT: the files it packs and its distinctive vocabulary. */
export interface BundleTopic {
  bundleName: string;
  files: Set<string>;
  contentTokens: Set<string>;
}

function isAsciiAlphanumeric(ch: string): boolean {
  return /[0-9A-Za-z]/.test(ch);
}

function addDelimitedToken(segment: string, tokens: Set<string>): void {
  const trimmed = segment.trim();
  // Only single-token identifiers: a backticked whole clause is not vocabulary.
  if (trimmed.length === 0 || /\s/u.test(trimmed)) return;
  const filtered = Array.from(trimmed)
    .filter(ch => isAsciiAlphanumeric(ch) || ch === '_' || ch === '-')
    .join('');
  const token = trimChars(filtered, '_-');
  if (token.length < MIN_DISTINCTIVE_TOKEN_LEN) return;
  const lowered = token.toLowerCase();
  if (!GENERIC_CONTENT_TOKENS.has(lowered)) tokens.add(lowered);
}

/**
 * Distinctive vocabulary in bundle content: `snake_case` identifiers and
 * backtick-delimited identifiers, minus the generic words every spec uses.
 */
export function collectDistinctiveTokens(bundleContent: string): Set<string> {
  const tokens = new Set<string>();

  for (const rawWord of bundleContent.split(/[^0-9A-Za-z_]+/)) {
    const word = trimChars(rawWord, '_');
    if (word.length < MIN_DISTINCTIVE_TOKEN_LEN) continue;
    // Require a snake_case shape: these are the schema/field identifiers that
    // pin a review to one subsystem.
    if (word.includes('_') && /[A-Za-z]/.test(word)) {
      const lowered = word.toLowerCase();
      if (!GENERIC_CONTENT_TOKENS.has(lowered)) tokens.add(lowered);
    }
  }

  const segments = bundleContent.split('`');
  for (let i = 1; i < segments.length; i += 2) {
    addDelimitedToken(segments[i]!, tokens);
  }

  return tokens;
}

/**
 * Derive a bundle's topic from the packed review bundle.
 *
 * Both bundle header formats are accepted (`# File: <name>` from the synthesized
 * project bundle, ``## `<repo-relative-path>` `` from the native packer) and
 * reduced to the bare file name, because reviewers cite the plain document name.
 */
export function bundleTopic(bundleName: string, bundleContent: string): BundleTopic {
  const files = new Set<string>();
  for (const rawLine of bundleContent.split('\n')) {
    const line = rawLine.trim();
    let packed: string | undefined;
    if (line.startsWith('# File: ')) {
      packed = line.slice('# File: '.length);
    } else if (line.startsWith('## `') && line.endsWith('`')) {
      packed = line.slice('## `'.length, -1);
    }
    if (packed === undefined) continue;
    const trimmed = packed.trim();
    const name = trimmed.split(/[\\/]/).pop() ?? trimmed;
    if (name.endsWith('.md')) files.add(name);
  }

  const contentTokens = collectDistinctiveTokens(bundleContent);
  // A file's own stem is a strong anchor even when the reviewer paraphrases the
  // filename (`enterprise-control-plane` for `Enterprise-Control-Plane.md`).
  for (const file of files) {
    const stem = file.slice(0, -'.md'.length).toLowerCase();
    if (stem.length >= MIN_DISTINCTIVE_TOKEN_LEN) contentTokens.add(stem);
  }

  return { bundleName, files, contentTokens };
}

/**
 * Whether a review actually engages THIS subsystem.
 *
 * Deliberately lenient: a false rejection aborts a campaign, and a thorough
 * review legitimately names foreign specs in its mandatory "external
 * dependencies I could not verify" section. Only a review that references
 * foreign documents, names none of this bundle's files or its name, and shares
 * none of its distinctive vocabulary is rejected.
 */
export function reviewIsOnTopic(reviewOutput: string, topic: BundleTopic): boolean {
  const lowered = reviewOutput.toLowerCase();
  const referencedFiles = new Set<string>();
  for (const rawToken of reviewOutput.split(/[\s,;()[\]]+/)) {
    const token = trimChars(rawToken, '.:"\'`');
    if (token.endsWith('.md')) referencedFiles.add(token);
  }

  // No filename signal at all: nothing to adjudicate, so stay lenient.
  if (referencedFiles.size === 0) return true;

  const namesOwnFile =
    Array.from(referencedFiles).some(file => topic.files.has(file)) ||
    Array.from(topic.files).some(file => {
      const stem = file.slice(0, -'.md'.length);
      return stem.length >= MIN_DISTINCTIVE_TOKEN_LEN && lowered.includes(stem.toLowerCase());
    });
  if (namesOwnFile) return true;

  if (lowered.includes(topic.bundleName.toLowerCase())) return true;

  let sharedTokens = 0;
  for (const token of topic.contentTokens) {
    if (lowered.includes(token)) sharedTokens += 1;
  }
  if (sharedTokens >= ON_TOPIC_TOKEN_THRESHOLD) return true;

  // Nothing to be "different" from: default to on-topic.
  if (topic.contentTokens.size === 0) return true;

  const referencesForeign = Array.from(referencedFiles).some(file => !topic.files.has(file));
  return !(referencesForeign && sharedTokens === 0);
}

// ---------------------------------------------------------------------------
// Triage output
// ---------------------------------------------------------------------------

/** One accepted finding an apply step must fold into the specification. */
export interface TriagedFinding {
  location: string;
  section: string;
  summary: string;
  instruction: string;
  severity: string;
}

function extractTriageField(block: string, key: string): string {
  const prefix = `${key}: `;
  for (const line of block.split('\n')) {
    const trimmed = line.trim();
    if (trimmed.startsWith(prefix)) return trimmed.slice(prefix.length);
  }
  throw new Error(`triage output missing ${key} field`);
}

/**
 * Parse the un-primed triage answer into the findings that must be applied.
 *
 * Only `STATUS: ACCEPT` blocks survive: `ALREADY_PRESENT` is the triage saying
 * the specification already covers the point, which is exactly the signal the
 * convergence gate reads as "this round found nothing new".
 */
export function parseTriagedFindings(content: string): TriagedFinding[] {
  const findings: TriagedFinding[] = [];
  const normalized = content.includes('\n- STATUS: ') ? content : `- STATUS: ${content}`;
  for (const rawBlock of normalized.split('\n- STATUS: ')) {
    if (rawBlock.trim().length === 0) continue;
    const block =
      rawBlock.startsWith('ACCEPT') || rawBlock.startsWith('ALREADY_PRESENT')
        ? `- STATUS: ${rawBlock}`
        : rawBlock;
    if (!block.includes('STATUS: ACCEPT')) continue;

    let severity = 'unset';
    try {
      severity = extractTriageField(block, 'SEVERITY').trim().toLowerCase();
    } catch {
      // SEVERITY is optional for back-compat with older triage output.
    }
    findings.push({
      location: extractTriageField(block, 'LOCATION'),
      section: extractTriageField(block, 'SECTION'),
      summary: extractTriageField(block, 'SUMMARY'),
      instruction: extractTriageField(block, 'INSTRUCTION'),
      severity,
    });
  }
  return findings;
}
