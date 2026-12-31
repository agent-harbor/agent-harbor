/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The milestone parser's contract with the `oq` CLI and with
 * `ah-lib/specs/milestones-file.schema.toml` (FM1 of
 * milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org).
 *
 * No mocks: every case runs the real `oq` executable (from PATH, or
 * `AH_OQ_BIN`) against the real shipped schema, or against an overlay copy of
 * it written to a temporary directory. The "oq is missing" cases point the
 * real lookup at a path that does not exist rather than stubbing the
 * subprocess.
 *
 * Each test writes its observations to its own log file and prints only that
 * file's path and size when it fails.
 */

import { describe, it, expect } from 'vitest';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseStatusFile, parseStatusFileFromPath } from '../src/parser.js';
import {
  OQ_BIN_ENV,
  OqError,
  OqNotFoundError,
  oqQuery,
  oqValidate,
  resolveAhLibAsset,
} from '../src/oq.js';
import { StatusFileParseError } from '../src/types.js';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
const SHIPPED_SCHEMA = path.join(REPO_ROOT, 'ah-lib/specs/milestones-file.schema.toml');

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

/** The error `fn` throws (failing the test when it throws nothing). */
function thrown(fn: () => unknown): unknown {
  try {
    fn();
  } catch (error) {
    return error;
  }
  throw new Error('expected an error, none was thrown');
}

const VALID_PLAN = `#+TITLE: Schema Contract Plan

* Document
  :PROPERTIES:
  :next_steps: Keep going
  :last_updated: 2026-11-14
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Prove the schema decides
  :related_specs: [[file:specs/A.md][A]]
  :END:

* Milestones

** M1: First
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [X] Done item
      wrapped onto a second line
      - [ ] a nested child, not a deliverable
    - [ ] Open item

    A paragraph ends the first list.

      - [x] A later list, indented deeper, is still a list of deliverables

*** Verification
    - test_name: test_first
      file: tests/first.test.ts
      description: Proves the first thing
      status: passing
`;

describe('schema-backed admission', () => {
  it('test_parser_structural_errors_carry_the_schema_diagnostic', () =>
    logged('parser-structural-errors', record => {
      // Control arm: the unmutated plan is admitted and read.
      const plan = parseStatusFile(VALID_PLAN);
      record('control', plan);
      expect(plan.title).toBe('Schema Contract Plan');
      expect(plan.milestones.map(m => m.id)).toEqual(['M1']);
      expect(plan.milestones[0]?.deliverables).toEqual([
        { description: 'Done item\n      wrapped onto a second line', completed: true },
        { description: 'Open item', completed: false },
        {
          description: 'A later list, indented deeper, is still a list of deliverables',
          completed: true,
        },
      ]);

      // Rejection twins: one structural mutation each. The error is the
      // schema's diagnostic — its rule ID, line and message — not wording of
      // this parser's own.
      const cases: Array<[string, string, Record<string, unknown>]> = [
        [
          'no #+TITLE',
          VALID_PLAN.replace('#+TITLE: Schema Contract Plan\n', ''),
          { ruleId: 'title.missing', line: 1, message: 'Line 1: Missing #+TITLE' },
        ],
        [
          'no executable milestone section',
          VALID_PLAN.replace('* Milestones', '* Work Items'),
          {
            ruleId: 'sections.execution',
            line: undefined,
            message:
              'Missing required section: * Milestones, * Milestone Index, or * Milestone Groups',
          },
        ],
        [
          'no * Introduction',
          VALID_PLAN.replace('* Introduction', '* Preface'),
          {
            ruleId: 'sections.required',
            line: undefined,
            message: 'Missing required section: * Introduction',
          },
        ],
      ];
      for (const [label, source, expected] of cases) {
        expect(source, `${label}: the mutation applied`).not.toBe(VALID_PLAN);
        const error = thrown(() => parseStatusFile(source));
        record(label, { error: String(error), ruleId: (error as StatusFileParseError).ruleId });
        expect(error, label).toBeInstanceOf(StatusFileParseError);
        expect(
          {
            ruleId: (error as StatusFileParseError).ruleId,
            line: (error as StatusFileParseError).line,
            message: (error as Error).message,
          },
          label,
        ).toEqual(expected);
      }

      // Relaxing the prose sections relaxes exactly `sections.required`.
      const relaxed = parseStatusFile(VALID_PLAN.replace('* Introduction', '* Preface'), {
        requireProseSections: false,
      });
      expect(relaxed.introduction.initiativeGoals).toBe('');
    }));

  it('test_parser_admission_follows_an_overlay_schema', () =>
    logged('parser-overlay-schema', record => {
      // The same document, judged by a schema that also requires
      // `* References`: the parser has no opinion of its own about which
      // sections are required, so the overlay alone rejects it.
      const overlayDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-overlay-'));
      try {
        const shipped = fs.readFileSync(SHIPPED_SCHEMA, 'utf8');
        const overlay = shipped.replace(
          '["Document", "Introduction"][] as $name',
          '["Document", "Introduction", "References"][] as $name',
        );
        expect(overlay, 'the overlay edit applied').not.toBe(shipped);
        fs.mkdirSync(path.join(overlayDir, 'specs'));
        const overlayPath = path.join(overlayDir, 'specs/milestones-file.schema.toml');
        fs.writeFileSync(overlayPath, overlay);

        expect(() => parseStatusFile(VALID_PLAN)).not.toThrow();
        const error = thrown(() => parseStatusFile(VALID_PLAN, { schemaPath: overlayPath }));
        record('overlay rejection', String(error));
        expect((error as StatusFileParseError).ruleId).toBe('sections.required');
        expect((error as Error).message).toBe('Missing required section: * References');

        // The ah-lib resolution order puts AH_LIB_OVERLAY_DIR first, as the
        // Rust loader does for `--ah-lib-overlay`.
        expect(resolveAhLibAsset('specs/milestones-file.schema.toml', { overlayDir })).toBe(
          overlayPath,
        );
        expect(resolveAhLibAsset('specs/milestones-file.schema.toml')).toBe(SHIPPED_SCHEMA);
        const withReferences = `${VALID_PLAN}\n* References\n  - [[file:specs/A.md][A]]\n`;
        expect(parseStatusFile(withReferences, { schemaPath: overlayPath }).references).toEqual([
          'specs/A.md',
        ]);

        // A malformed overlay is a configuration error, not a verdict.
        fs.writeFileSync(overlayPath, 'version = [');
        const malformed = thrown(() => parseStatusFile(VALID_PLAN, { schemaPath: overlayPath }));
        record('malformed overlay', String(malformed));
        expect(malformed).toBeInstanceOf(OqError);
        expect((malformed as OqError).exitCode).toBe(2);
      } finally {
        fs.rmSync(overlayDir, { recursive: true, force: true });
      }
    }));

  it('test_resolve_ah_lib_asset_counts_only_absolute_environment_roots', () => {
    // A relative AH_LIB_OVERLAY_DIR or AH_LIB_DIR would name a directory in
    // whichever checkout this runs in; a checkout that plants both is not read.
    const checkout = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-checkout-'));
    const saved = {
      cwd: process.cwd(),
      overlay: process.env.AH_LIB_OVERLAY_DIR,
      lib: process.env.AH_LIB_DIR,
    };
    try {
      for (const root of ['overlay', 'lib']) {
        fs.mkdirSync(path.join(checkout, root, 'specs'), { recursive: true });
        fs.writeFileSync(path.join(checkout, root, 'specs/milestones-file.schema.toml'), 'planted');
      }
      process.chdir(checkout);
      process.env.AH_LIB_OVERLAY_DIR = 'overlay';
      process.env.AH_LIB_DIR = 'lib';
      expect(resolveAhLibAsset('specs/milestones-file.schema.toml')).toBe(SHIPPED_SCHEMA);
    } finally {
      process.chdir(saved.cwd);
      for (const [name, value] of [
        ['AH_LIB_OVERLAY_DIR', saved.overlay],
        ['AH_LIB_DIR', saved.lib],
      ] as const) {
        if (value === undefined) Reflect.deleteProperty(process.env, name);
        else process.env[name] = value;
      }
      fs.rmSync(checkout, { recursive: true, force: true });
    }
  });

  it('test_oq_validate_reports_the_schema_diagnostics_verbatim', () =>
    logged('oq-validate-report', record => {
      // The adapter returns oq's report unchanged: mode, rule order, lines.
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-oq-report-'));
      try {
        const file = path.join(dir, 'plan.milestones.org');
        // Control arm: the unmutated plan has nothing to report.
        fs.writeFileSync(file, VALID_PLAN);
        expect(oqValidate(SHIPPED_SCHEMA, file)).toEqual({ mode: 'inline', diagnostics: [] });
        fs.writeFileSync(
          file,
          VALID_PLAN.replace(':status: in_progress', ':status: started').replace(
            ':last_updated: 2026-11-14',
            ':last_updated: 14.11.2026',
          ),
        );
        const report = oqValidate(SHIPPED_SCHEMA, file);
        record('report', report);
        expect(report).toEqual({
          mode: 'inline',
          diagnostics: [
            {
              rule_id: 'document.last-updated',
              severity: 'error',
              line: 6,
              message: "Invalid date format '14.11.2026', expected YYYY-MM-DD",
            },
            {
              rule_id: 'milestone.required',
              severity: 'error',
              line: 20,
              message:
                "Invalid milestone status 'started', must be one of: planned, in_progress, partially_completed, completed, blocked, superseded, done",
            },
          ],
        });
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    }));
});

describe('list-entry record rules', () => {
  it('test_oq_validate_reports_verification_and_spec_changes_records', () =>
    logged('oq-validate-records', record => {
      // `verification.entry` and `spec-changes.record` through the real oq
      // CLI and the shipped schema: a clean twin, then each rule's rejection.
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-oq-records-'));
      try {
        const file = path.join(dir, 'plan.milestones.org');
        const records = VALID_PLAN.replace(
          '*** Verification',
          [
            '*** Spec Changes',
            '    - spec: specs/A.md',
            '      summary: Changes A.',
            '      commits: 1234567',
            '      approval: approved 2026-11-14 by operator (relayed by fm-mgr)',
            '',
            '*** Verification',
          ].join('\n'),
        );
        fs.writeFileSync(file, records);
        expect(oqValidate(SHIPPED_SCHEMA, file)).toEqual({ mode: 'inline', diagnostics: [] });
        fs.writeFileSync(
          file,
          records
            .replace('approved 2026-11-14 by', 'approved 2026-02-30 by')
            .replace('      status: passing', '      status: green'),
        );
        const report = oqValidate(SHIPPED_SCHEMA, file);
        record('report', report);
        expect(report).toEqual({
          mode: 'inline',
          diagnostics: [
            {
              rule_id: 'verification.entry',
              severity: 'error',
              line: 40,
              message:
                "Invalid status 'green' for test 'test_first', leading verb must be one of: pending, passing/passed, failing/failed, completed, done, delivered/DELIVERED",
            },
            {
              rule_id: 'spec-changes.record',
              severity: 'warning',
              line: 34,
              message:
                'milestone M1 Spec Changes entry 1 (specs/A.md): malformed spec approval "approved 2026-02-30 by operator (relayed by fm-mgr)"',
            },
          ],
        });
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    }));
});

describe('deliverable rows addressed without being implemented', () => {
  const DECIDED =
    'addressed: finding (decided 2026-11-17 by Zahary Karadjov) the page offers no voice control';

  it('test_parser_exposes_a_rows_addressed_line_apart_from_its_description', () =>
    logged('parser-addressed', record => {
      // ah-lib/specs/Milestones-Files.md "Deliverable Rows": the line is a
      // continuation line of the row; the description stays as written.
      const source = VALID_PLAN.replace(
        '      wrapped onto a second line\n',
        `      wrapped onto a second line\n      ${DECIDED}\n`,
      );
      expect(source).not.toBe(VALID_PLAN);
      const plan = parseStatusFile(source);
      record('deliverables', plan.milestones[0]?.deliverables);
      expect(plan.milestones[0]?.deliverables[0]).toEqual({
        description: 'Done item\n      wrapped onto a second line',
        completed: true,
        addressed:
          'finding (decided 2026-11-17 by Zahary Karadjov) the page offers no voice control',
      });
      // Control arm: a row without the line has no `addressed` key at all.
      expect(plan.milestones[0]?.deliverables[1]).toEqual({
        description: 'Open item',
        completed: false,
      });
    }));

  it('test_oq_validate_reports_a_malformed_addressed_line', () =>
    logged('oq-validate-addressed', record => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-oq-addressed-'));
      try {
        const file = path.join(dir, 'plan.milestones.org');
        const decided = VALID_PLAN.replace(
          '    - [ ] Open item',
          `    - [x] Open item\n      ${DECIDED}`,
        );
        fs.writeFileSync(file, decided);
        expect(oqValidate(SHIPPED_SCHEMA, file)).toEqual({ mode: 'inline', diagnostics: [] });
        fs.writeFileSync(file, decided.replace('by Zahary Karadjov', 'by @vmp-mgr'));
        const report = oqValidate(SHIPPED_SCHEMA, file);
        record('report', report);
        expect(report).toEqual({
          mode: 'inline',
          diagnostics: [
            {
              rule_id: 'deliverables.addressed',
              severity: 'error',
              line: 28,
              message:
                "milestone M1 deliverable 'Open item': decider '@vmp-mgr' is not a named human (an agent alias or the bare word operator)",
            },
          ],
        });
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    }));
});

describe('reading list items through oq', () => {
  it('test_parser_keeps_list_text_around_a_bare_double_colon', () =>
    logged('parser-double-colon', record => {
      // Org's description-tag separator is " :: " (whitespace on both sides,
      // https://orgmode.org/worg/org-syntax.html#Items). A bare `::`, as in a
      // Rust path, is item text. oq before 7f25522 took it for a tag and
      // dropped everything before it — 688 items in 102 tracked plans.
      const source = VALID_PLAN.replace(
        '- [ ] Open item',
        '- [ ] Route `TargetEndpoint::DirectRemote` through the proxy\n    - [ ] term :: a real description tag',
      );
      expect(source, 'the mutation applied').not.toBe(VALID_PLAN);
      const plan = parseStatusFile(source);
      const deliverables = plan.milestones[0]?.deliverables ?? [];
      record('deliverables', deliverables);
      expect(deliverables.map(d => d.description)).toEqual([
        'Done item\n      wrapped onto a second line',
        'Route `TargetEndpoint::DirectRemote` through the proxy',
        // Control arm: a real tag (" :: ") is still read as Org reads it,
        // so the text check above is not vacuous.
        'a real description tag',
        'A later list, indented deeper, is still a list of deliverables',
      ]);
    }));
});

describe('the oq adapter contract', () => {
  it('test_oq_adapter_refuses_output_outside_the_cli_contract', () =>
    logged('oq-adapter-contract', record => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-oq-contract-'));
      try {
        const file = path.join(dir, 'plan.milestones.org');
        fs.writeFileSync(file, VALID_PLAN);
        // Control arm: the real oq answers both calls.
        expect(oqQuery('.title', file)).toEqual(['Schema Contract Plan']);
        expect(oqValidate(SHIPPED_SCHEMA, file).diagnostics).toEqual([]);

        // An expression oq cannot compile is exit 2 with oq's stderr.
        const badExpression = thrown(() => oqQuery('.title |||', file));
        record('bad expression', String(badExpression));
        expect(badExpression).toBeInstanceOf(OqError);
        expect((badExpression as OqError).exitCode).toBe(2);
        expect((badExpression as OqError).stderr.length).toBeGreaterThan(0);

        // An executable that is not oq (Node itself, taking `validate` as a
        // script name) exits non-zero with no JSON report: an OqError, never
        // a verdict on the document. This is a real process, not a stub.
        const notOq = thrown(() => oqValidate(SHIPPED_SCHEMA, file, { oqPath: process.execPath }));
        record('not oq', String(notOq));
        expect(notOq).toBeInstanceOf(OqError);
        expect(notOq).not.toBeInstanceOf(OqNotFoundError);
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    }));
});

describe('locating oq', () => {
  it('test_parser_reports_a_missing_oq_and_honours_AH_OQ_BIN', () =>
    logged('parser-missing-oq', record => {
      const missing = path.join(os.tmpdir(), 'ah-no-such-dir', 'oq');
      const byOption = thrown(() => parseStatusFile(VALID_PLAN, { oqPath: missing }));
      record('option', String(byOption));
      expect(byOption).toBeInstanceOf(OqNotFoundError);
      expect((byOption as Error).message).toContain(missing);
      expect((byOption as Error).message).toContain(OQ_BIN_ENV);
      expect((byOption as Error).message).toContain('PATH');

      expect(OQ_BIN_ENV).toBe('AH_OQ_BIN');
      const saved = process.env[OQ_BIN_ENV];
      try {
        process.env[OQ_BIN_ENV] = missing;
        const byEnv = thrown(() => parseStatusFile(VALID_PLAN));
        record('env', String(byEnv));
        expect(byEnv).toBeInstanceOf(OqNotFoundError);
        expect((byEnv as OqNotFoundError).command).toBe(missing);
        // The explicit option outranks the environment.
        expect(parseStatusFile(VALID_PLAN, { oqPath: 'oq' }).title).toBe('Schema Contract Plan');
      } finally {
        if (saved === undefined) delete process.env['AH_OQ_BIN'];
        else process.env[OQ_BIN_ENV] = saved;
      }
    }));

  it('test_parser_removes_its_temporary_org_file', () =>
    logged('parser-temp-cleanup', record => {
      // os.tmpdir() follows TMPDIR, so a private TMPDIR shows exactly what the
      // parser leaves behind, on success and on a schema rejection alike.
      const privateTmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-private-tmp-'));
      const saved = process.env['TMPDIR'];
      try {
        process.env['TMPDIR'] = privateTmp;
        expect(os.tmpdir()).toBe(privateTmp);
        parseStatusFile(VALID_PLAN);
        expect(() => parseStatusFile('* No title\n')).toThrow(StatusFileParseError);
        const left = fs.readdirSync(privateTmp);
        record('left behind', left);
        expect(left).toEqual([]);
      } finally {
        if (saved === undefined) delete process.env['TMPDIR'];
        else process.env['TMPDIR'] = saved;
        fs.rmSync(privateTmp, { recursive: true, force: true });
      }
    }));

  it('test_parser_reads_a_path_in_place', async () => {
    // parseStatusFileFromPath hands the file itself to oq; a missing file is
    // still the filesystem's ENOENT, as before oq.
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-oq-path-'));
    try {
      const file = path.join(dir, 'plan.milestones.org');
      fs.writeFileSync(file, VALID_PLAN);
      const plan = await parseStatusFileFromPath(file);
      expect(plan.milestones[0]?.verification[0]).toEqual({
        testName: 'test_first',
        description: 'Proves the first thing',
        status: 'passing',
        file: 'tests/first.test.ts',
      });
      await expect(parseStatusFileFromPath(path.join(dir, 'absent.org'))).rejects.toThrow(/ENOENT/);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});
