/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager Journal entries, validated by the `oq` Org engine.
 *
 * `specs/Manager-Agent.md` § "Three-Part Manager Context" (Group 3) and
 * `FM-AREQ26` define the entry format: one `.org` file per entry at
 * `<manager-journal-dir>/<YYYY>/<MM>/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org`, a
 * single top-level heading with a `:PROPERTIES:` drawer (`:SCOPE:`,
 * `:CAMPAIGN:`, `:REPOS:`, `:REFS:`) and a 2–6 line pointer-rich body. The
 * structural rules are not code: they are declared in
 * `ah-lib/specs/manager-journal.schema.toml` and evaluated by the `oq` CLI
 * (`oq validate --schema`), the same schema `ah lint` evaluates through the
 * `org-query` crate.
 *
 * This is the TypeScript counterpart of the Rust wrapper
 * `crates/ah-domain-types/src/manager_journal.rs`, with the same accept/reject
 * semantics: an entry is produced exactly when the schema reports no error,
 * and a schema that cannot be evaluated is an exception ({@link OqError}),
 * never an accepted or rejected entry. The CLI subprocess and how `oq` is
 * located are described in `@agent-harbor/milestones-file`'s `oq` module.
 */

import {
  oqQuery,
  oqValidate,
  resolveAhLibAsset,
  withTemporaryOrgFile,
  type OqOptions,
  type OqValidation,
} from '@agent-harbor/milestones-file';

/** The ah-lib asset that declares the entry schema. */
export const MANAGER_JOURNAL_SCHEMA_ASSET = 'specs/manager-journal.schema.toml';

/**
 * The journal header file at the root of the journal directory. It is a
 * summary of standing state, not an entry, so it is not held to the entry
 * schema (`specs/Manager-Agent.md` § "Three-Part Manager Context").
 */
export const STANDING_STATE_FILE = 'standing-state.org';

/** A Manager Journal entry the schema accepted, in domain terms. */
export interface ManagerJournalEntry {
  /** The entry heading, as written. */
  title: string;
  /** One-based line of the entry heading. */
  line: number;
  /** `:SCOPE:` (`fleet`, `campaign` or `repo` under the shipped schema). */
  scope: string;
  /** `:CAMPAIGN:`, the plan slug of a campaign-scoped entry; absent when unset. */
  campaign?: string;
  /** `:REPOS:`, split on commas and whitespace. */
  repos: string[];
  /** `:REFS:`, split on commas; a coordinate may itself contain spaces. */
  refs: string[];
  /** Every drawer property, keys lowercased by oq. */
  properties: Record<string, string>;
  /** The non-blank body lines, trimmed, in order. */
  body: string[];
}

/** The schema's verdict on one entry file. */
export interface JournalValidation {
  /** Ordered, source-located diagnostics from the schema. */
  validation: OqValidation;
  /** The parsed entry; present exactly when no diagnostic is an error. */
  entry?: ManagerJournalEntry;
}

/** Where the schema and the `oq` executable come from. */
export interface JournalOptions extends OqOptions {
  /**
   * The entry schema. Defaults to `specs/manager-journal.schema.toml`
   * resolved through the ah-lib order (`AH_LIB_OVERLAY_DIR`, then
   * `AH_LIB_DIR`, then the checkout's `ah-lib/`), so an `--ah-lib-overlay`
   * schema applies without rebuilding anything.
   */
  schemaPath?: string;
}

/** The heading fields the domain projection reads (oq `docs/contract.md`). */
interface EntryHeading {
  title: string;
  line: number;
  properties: Record<string, string>;
  content: string[];
}

const ENTRY_PROJECTION =
  '.children[0] | select(. != null) | {title, line, properties, content: [.content[].text]}';

/**
 * Validate one Manager Journal entry file and, when the schema accepts it,
 * parse it.
 *
 * Document problems are diagnostics in the result. A thrown error means the
 * schema could not be evaluated or `oq` could not run (`OqError`,
 * `OqNotFoundError`) — a configuration fault the caller must surface.
 */
export function validateJournalEntryFile(
  entryFile: string,
  options: JournalOptions = {},
): JournalValidation {
  const oq: OqOptions = options.oqPath ? { oqPath: options.oqPath } : {};
  const schema = options.schemaPath ?? resolveAhLibAsset(MANAGER_JOURNAL_SCHEMA_ASSET);
  const validation = oqValidate(schema, entryFile, oq);
  if (validation.diagnostics.some(diagnostic => diagnostic.severity === 'error')) {
    return { validation };
  }
  const [heading] = oqQuery(ENTRY_PROJECTION, entryFile, oq) as EntryHeading[];
  return heading ? { validation, entry: entryFromHeading(heading) } : { validation };
}

/**
 * {@link validateJournalEntryFile} for an entry held in memory. The text is
 * written to a private temporary file for the call (oq reads files only) and
 * removed afterwards.
 */
export function validateJournalEntry(
  source: string,
  options: JournalOptions = {},
): JournalValidation {
  return withTemporaryOrgFile(source, entryFile => validateJournalEntryFile(entryFile, options));
}

/**
 * Whether a path, relative to the journal directory, names an entry file: any
 * `.org` file other than the root {@link STANDING_STATE_FILE}. Entries are
 * normally filed under `<YYYY>/<MM>/`, but a misfiled entry is still an entry
 * and must still be validated rather than silently skipped. A path that is
 * absolute or steps outside the directory (`..`) is not an entry.
 */
export function isJournalEntryPath(relative: string): boolean {
  if (relative.length === 0 || /^([/\\]|[A-Za-z]:)/.test(relative)) return false;
  const segments = relative.split(/[/\\]/);
  const normal = segments.every(segment => segment !== '' && segment !== '.' && segment !== '..');
  return normal && relative.endsWith('.org') && relative !== STANDING_STATE_FILE;
}

/** Split a property value into its non-empty, trimmed items. */
function splitList(value: string | undefined, separator: RegExp): string[] {
  return (value ?? '')
    .split(separator)
    .map(item => item.trim())
    .filter(item => item.length > 0);
}

/** Project the schema-accepted heading onto the domain type. */
function entryFromHeading(heading: EntryHeading): ManagerJournalEntry {
  const { properties } = heading;
  const entry: ManagerJournalEntry = {
    title: heading.title,
    line: heading.line,
    scope: properties['scope'] ?? '',
    repos: splitList(properties['repos'], /[,\s]/),
    refs: splitList(properties['refs'], /,/),
    properties,
    body: heading.content.map(line => line.trim()).filter(line => line.length > 0),
  };
  if (properties['campaign'] !== undefined) entry.campaign = properties['campaign'];
  return entry;
}
