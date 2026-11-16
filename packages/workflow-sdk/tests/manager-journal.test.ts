/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager Journal entries through the `oq` CLI (FM1 of
 * milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org;
 * specs/Manager-Agent.md FM-AREQ26).
 *
 * These are the TypeScript twins of the Rust tests in
 * crates/ah-domain-types/src/manager_journal.rs and use the same entry
 * fixture, so both wrappers are held to the same accept/reject answers.
 *
 * No mocks: every case runs the real `oq` executable (from PATH, or
 * `AH_OQ_BIN`) against the real shipped schema or an overlay copy written to
 * a temporary directory. The "oq is missing" case points the real lookup at a
 * path that does not exist.
 *
 * Each test writes its observations to its own log file and prints only that
 * file's path and size when it fails.
 */

import { describe, expect, it } from 'vitest';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';
import { OqError, OqNotFoundError, type OqDiagnostic } from '@agent-harbor/milestones-file';
import {
  isJournalEntryPath,
  STANDING_STATE_FILE,
  validateJournalEntry,
  validateJournalEntryFile,
} from '../src/manager-journal.js';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
const ENTRY_FIXTURE = path.join(
  REPO_ROOT,
  'crates/ah-domain-types/tests/fixtures/manager-journal/2026/11/2026-11-13T09-30-00Z-fm1-oq-integration.org',
);
const SHIPPED_SCHEMA = path.join(REPO_ROOT, 'ah-lib/specs/manager-journal.schema.toml');
const ACCEPTED = fs.readFileSync(ENTRY_FIXTURE, 'utf8');

const REFS_LINE =
  ':REFS: milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1), specs/Manager-Agent.md#fm-areq26, oq@fb039741\n';
const BODY =
  'The FM1 Rust lint now evaluates ah-lib/specs/milestones-file.schema.toml\n' +
  'through oq-core; see milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1).\n' +
  'Review is pending at agent-harbor@fm-campaign.\n';
const REFS_MESSAGE =
  'Manager Journal :REFS: must be a non-empty, comma-separated list of artifact coordinates';

/** Run `body` with a private log; on failure print the log's path and size. */
function logged(name: string, body: (record: (label: string, value: unknown) => void) => void) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), `ah-test-${name}-`));
  const log = path.join(directory, 'output.log');
  fs.writeFileSync(log, '');
  const record = (label: string, value: unknown): void =>
    fs.appendFileSync(log, `${label}: ${JSON.stringify(value, null, 2)}\n`);
  try {
    body(record);
  } catch (error) {
    record('failure', String(error));
    process.stderr.write(`${name} log: ${log} (${fs.statSync(log).size} bytes)\n`);
    throw error;
  }
}

function error(rule: string, line: number, message: string): OqDiagnostic {
  return { rule_id: `manager-journal-entry.${rule}`, severity: 'error', line, message };
}

function bodyDiagnostic(found: number): OqDiagnostic {
  return error('body', 1, `Manager Journal entry body must be 2-6 lines of text (found ${found})`);
}

describe('Manager Journal entries through oq', () => {
  it('test_manager_journal_ts_accepts_and_parses_the_entry', () =>
    logged('journal-accepts', record => {
      expect(ACCEPTED.includes(REFS_LINE) && ACCEPTED.includes(BODY), 'fixture shape').toBe(true);

      // The file in place and the same text in memory give the same answer.
      const fromFile = validateJournalEntryFile(ENTRY_FIXTURE);
      const fromText = validateJournalEntry(ACCEPTED);
      record('accepted', fromFile);
      expect(fromText).toEqual(fromFile);
      expect(fromFile.validation).toEqual({ mode: null, diagnostics: [] });
      expect(fromFile.entry).toEqual({
        title: 'FM1 oq integration landed for review',
        line: 1,
        scope: 'campaign',
        campaign: 'fleet-and-campaign-manager',
        repos: ['agent-harbor', 'oq'],
        refs: [
          'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1)',
          'specs/Manager-Agent.md#fm-areq26',
          'oq@fb039741',
        ],
        properties: {
          scope: 'campaign',
          campaign: 'fleet-and-campaign-manager',
          repos: 'agent-harbor, oq',
          refs: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1), specs/Manager-Agent.md#fm-areq26, oq@fb039741',
        },
        body: BODY.trimEnd().split('\n'),
      });

      // Boundary controls of the 2-6 body-line contract.
      for (const lines of [2, 6]) {
        const source = ACCEPTED.replace(BODY, 'Pointer line at oq@fb039741.\n'.repeat(lines));
        const result = validateJournalEntry(source);
        record(`${lines} body lines`, result);
        expect(result.validation.diagnostics, `${lines} body lines`).toEqual([]);
        expect(result.entry?.body).toHaveLength(lines);
      }

      // A fleet entry carries no :CAMPAIGN:, and the entry says so by omission.
      const fleet = validateJournalEntry(
        ACCEPTED.replace(':SCOPE: campaign', ':SCOPE: fleet').replace(
          ':CAMPAIGN: fleet-and-campaign-manager\n',
          '',
        ),
      );
      expect(fleet.entry?.scope).toBe('fleet');
      expect(fleet.entry && 'campaign' in fleet.entry).toBe(false);
    }));

  it('test_manager_journal_ts_rejects_missing_refs_bad_body_and_unknown_scope', () =>
    logged('journal-rejects', record => {
      // Rejection twins: the accepted fixture with exactly one mutation each.
      // Every case fails with its own rule's diagnostic only, and yields no entry.
      const cases: Array<[string, string, OqDiagnostic]> = [
        ['missing :REFS:', ACCEPTED.replace(REFS_LINE, ''), error('refs', 1, REFS_MESSAGE)],
        [
          'empty coordinate in :REFS:',
          ACCEPTED.replace('(FM1), specs/', '(FM1), , specs/'),
          error('refs', 6, REFS_MESSAGE),
        ],
        [
          ':SCOPE: campaign without :CAMPAIGN:',
          ACCEPTED.replace(':CAMPAIGN: fleet-and-campaign-manager\n', ''),
          error('campaign', 1, ':SCOPE: campaign requires a :CAMPAIGN: plan slug'),
        ],
        [
          ':SCOPE: repo without :REPOS:',
          ACCEPTED.replace(':SCOPE: campaign', ':SCOPE: repo').replace(
            ':REPOS: agent-harbor, oq\n',
            '',
          ),
          error('repos', 1, ':SCOPE: repo requires a non-empty :REPOS: list'),
        ],
        [
          'unknown :SCOPE:',
          ACCEPTED.replace(':SCOPE: campaign', ':SCOPE: workspace'),
          error('scope', 3, 'Manager Journal :SCOPE: must be fleet, campaign, or repo'),
        ],
        ['one-line body', ACCEPTED.replace(BODY, 'Only one line.\n'), bodyDiagnostic(1)],
        ['seven-line body', ACCEPTED.replace(BODY, 'Line.\n'.repeat(7)), bodyDiagnostic(7)],
        [
          '20-line raw transcript body',
          ACCEPTED.replace(
            BODY,
            Array.from({ length: 20 }, (_, n) => `Raw transcript line ${n + 1}.\n`).join(''),
          ),
          bodyDiagnostic(20),
        ],
      ];
      for (const [label, source, expected] of cases) {
        expect(source, `${label}: the mutation applied`).not.toBe(ACCEPTED);
        const result = validateJournalEntry(source);
        record(label, result);
        expect(result.validation.diagnostics, label).toEqual([expected]);
        expect(result.entry, `${label}: a rejected entry yields no entry`).toBeUndefined();
      }
    }));

  it('test_manager_journal_ts_overlay_schema_and_configuration_errors', () =>
    logged('journal-overlay', record => {
      const overlayDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-journal-overlay-'));
      try {
        // An overlay rule rejects an entry the shipped schema accepts.
        const overlayPath = path.join(overlayDir, 'manager-journal.schema.toml');
        fs.writeFileSync(
          overlayPath,
          `${fs.readFileSync(SHIPPED_SCHEMA, 'utf8')}\n[[rules]]\n` +
            'id = "overlay.refs-name-a-commit"\nselect = ".children[]"\n' +
            'assert = \'.properties.refs | test("@[0-9a-f]{7,40}")\'\n' +
            'message = "Overlay: :REFS: must name at least one <repo>@<sha> coordinate"\n' +
            'line = ".property_lines.refs"\n',
        );
        const commitFree = ACCEPTED.replace(', oq@fb039741', '');
        expect(validateJournalEntry(commitFree).validation.diagnostics).toEqual([]);
        expect(
          validateJournalEntry(ACCEPTED, { schemaPath: overlayPath }).validation.diagnostics,
        ).toEqual([]);
        const rejected = validateJournalEntry(commitFree, { schemaPath: overlayPath });
        record('overlay rejection', rejected);
        expect(rejected).toEqual({
          validation: {
            mode: null,
            diagnostics: [
              {
                rule_id: 'overlay.refs-name-a-commit',
                severity: 'error',
                line: 6,
                message: 'Overlay: :REFS: must name at least one <repo>@<sha> coordinate',
              },
            ],
          },
        });

        // A schema that cannot be evaluated or parsed is an error, never a verdict.
        const unevaluable = path.join(overlayDir, 'unevaluable.schema.toml');
        fs.writeFileSync(
          unevaluable,
          'version = 1\n[[rules]]\nid = "broken"\nassert = "empty"\nmessage = "x"\n',
        );
        const malformed = path.join(overlayDir, 'malformed.schema.toml');
        fs.writeFileSync(malformed, 'version = [');
        for (const schemaPath of [unevaluable, malformed]) {
          let failure: unknown;
          try {
            validateJournalEntry(ACCEPTED, { schemaPath });
          } catch (thrown) {
            failure = thrown;
          }
          record(path.basename(schemaPath), String(failure));
          expect(failure, schemaPath).toBeInstanceOf(OqError);
          expect((failure as OqError).exitCode).toBe(2);
        }

        // A missing oq is named, with the ways to provide one.
        const missing = path.join(overlayDir, 'no-such-oq');
        expect(() => validateJournalEntry(ACCEPTED, { oqPath: missing })).toThrow(OqNotFoundError);
        expect(() => validateJournalEntry(ACCEPTED, { oqPath: missing })).toThrow(/AH_OQ_BIN/);
      } finally {
        fs.rmSync(overlayDir, { recursive: true, force: true });
      }
    }));

  it('test_manager_journal_ts_entry_paths', () => {
    expect(isJournalEntryPath('2026/11/2026-11-13T09-30-00Z-x.org')).toBe(true);
    expect(isJournalEntryPath('misfiled.org')).toBe(true);
    expect(isJournalEntryPath('2026/standing-state.org')).toBe(true);
    expect(isJournalEntryPath(STANDING_STATE_FILE)).toBe(false);
    expect(isJournalEntryPath('2026/11/notes.md')).toBe(false);
    expect(isJournalEntryPath('../outside.org')).toBe(false);
    expect(isJournalEntryPath('/abs/entry.org')).toBe(false);
  });
});
