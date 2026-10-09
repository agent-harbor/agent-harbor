/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Desktop-Automation skill must tell an agent that a screenshot has two
 * legitimate uses, and which guidance governs each.
 *
 * The skill used to say "use screenshots for visual verification only", with
 * no qualification. That is right while an agent is *understanding* a UI and
 * wrong when it is gathering *visual source material* -- capturing an existing
 * product's screens to build mockups from -- which is exactly what
 * Design-First Product Development asks it to do first. An agent that obeys
 * the unqualified rule never runs the capture pass, and builds mockups of a
 * product it has not looked at.
 *
 * The assertions read the skill FILE, which is what agents receive: `ah-lib`
 * is embedded into the `ah` binary and `ah start --use-desktop-skill` installs
 * `skills/Desktop-Automation.md` verbatim (crates/ah-cli/src/agent/start.rs).
 * Nothing here is mocked; the only inputs are the two markdown files.
 */

import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

const AH_LIB = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const REPO_ROOT = path.join(AH_LIB, '..');
const SKILL_PATH = path.join(AH_LIB, 'skills/Desktop-Automation.md');
const SPEC_PATH = path.join(REPO_ROOT, 'specs/Computer-Use/Skills/Desktop-Automation.md');

function uniqueLog(testName: string): string {
  const directory = path.resolve(process.cwd(), 'target/test-logs/ah-lib/desktop-automation-skill');
  fs.mkdirSync(directory, { recursive: true });
  const file = path.join(directory, `${testName}-${process.pid}-${randomUUID()}.log`);
  fs.writeFileSync(file, `test=${testName}\n`);
  return file;
}

function withRetainedLog(testName: string, body: (log: (line: string) => void) => void): void {
  const file = uniqueLog(testName);
  const log = (line: string) => fs.appendFileSync(file, `${line}\n`);
  try {
    body(log);
    log('result=pass');
  } catch (error) {
    log(`result=fail error=${String(error)}`);
    process.stderr.write(`test log: ${file} (${fs.statSync(file).size} bytes)\n`);
    throw error;
  }
}

/** Split a markdown document into its front matter and `## ` sections. */
function parseSkill(text: string): { frontMatter: string; sections: Map<string, string> } {
  const match = /^---\n([\s\S]*?)\n---\n([\s\S]*)$/.exec(text);
  if (!match) {
    throw new Error('the skill has no front matter');
  }
  const [, frontMatter, body] = match;
  const sections = new Map<string, string>();
  let heading = '';
  for (const line of (body ?? '').split('\n')) {
    const h2 = /^## (.+)$/.exec(line);
    if (h2) {
      heading = h2[1]!.trim();
      sections.set(heading, '');
      continue;
    }
    if (heading) {
      sections.set(heading, `${sections.get(heading)}${line}\n`);
    }
  }
  return { frontMatter: frontMatter ?? '', sections };
}

/** The one section whose heading matches, failing loudly when there is not exactly one. */
function section(sections: Map<string, string>, pattern: RegExp): string {
  const matches = [...sections.entries()].filter(([heading]) => pattern.test(heading));
  expect(
    matches.map(([heading]) => heading),
    `exactly one section matching ${pattern}`,
  ).toHaveLength(1);
  return matches[0]![1];
}

/** Every sentence-ish line in `text` that restricts screenshots to verification. */
function verificationOnlyRules(text: string): string[] {
  return text
    .replace(/\n\s*/g, ' ')
    .split(/(?<=[.!?])\s+/)
    .filter(sentence => /verification only/i.test(sentence));
}

describe('the Desktop-Automation skill', () => {
  /**
   * The skill names both uses of a screenshot -- visual verification of a UI
   * being understood, and gathering visual source material -- and says which
   * guidance applies to which. Fails if the skill keeps telling agents that
   * screenshots are for verification only, which steers them away from the
   * capture pass this milestone adds.
   *
   * @tag ah-cli
   * @tag computer-use
   * @spec specs/Computer-Use/Skills/Desktop-Automation.md
   */
  it('test_the_desktop_automation_skill_separates_understanding_from_source_material', () => {
    withRetainedLog('separates-understanding-from-source-material', log => {
      const skill = fs.readFileSync(SKILL_PATH, 'utf8');
      const { frontMatter, sections } = parseSkill(skill);
      log(`sections=${JSON.stringify([...sections.keys()])}`);

      // Both uses are named up front, before any rule is given.
      const overview = section(sections, /usage guidelines/i);
      expect(overview).toMatch(/understanding a UI/i);
      expect(overview).toMatch(/visual source material/i);
      expect(overview).toMatch(/both uses are legitimate/i);

      // Each use has its own guidance.
      const understanding = section(sections, /understanding/i);
      const sourceMaterial = section(sections, /source material/i);

      // The verification-only rule survives, but only where it is right: in
      // the understanding section, and qualified there.
      const rules = verificationOnlyRules(skill);
      log(`verification-only rules=${JSON.stringify(rules)}`);
      expect(rules.length).toBeGreaterThan(0);
      for (const rule of rules) {
        expect(understanding.replace(/\n\s*/g, ' ')).toContain(rule);
        expect(rule).toMatch(/understanding/i);
      }
      expect(verificationOnlyRules(sourceMaterial)).toEqual([]);
      // The unqualified wording the skill used to carry is gone.
      expect(skill).not.toMatch(/\*\*Use screenshots for visual verification only\.\*\*/);
      expect(skill).not.toMatch(/Tier 3: Visual \(Verification Only\)/);

      // The source-material guidance points at the capture pass and at what
      // makes its output usable: routes, the content-directory layout, and the
      // mockup's link back to its screen.
      expect(sourceMaterial).toContain('ah desktop capture-pass');
      expect(sourceMaterial).toMatch(/route/i);
      expect(sourceMaterial).toContain('assets/captures/');
      expect(sourceMaterial).toContain('data/captures.json');
      expect(sourceMaterial).toContain('sourceCapture');
      expect(sourceMaterial).toMatch(/single color|blank/i);
      // ...and away from treating a loose screenshot as source material.
      expect(sourceMaterial).toMatch(/not with ad-hoc screenshots/i);

      // The description an agent's harness matches the skill by carries the
      // same split, so an agent reaches for the skill when it needs captures.
      expect(frontMatter).toMatch(/source material/i);
      expect(frontMatter).toMatch(/capture pass/i);
      expect(verificationOnlyRules(frontMatter)).toEqual([]);
    });
  });

  /**
   * The specification of the skill is the skill: the copy under `specs/` must
   * not drift from the one agents receive.
   *
   * @tag computer-use
   * @spec specs/Computer-Use/Skills/Desktop-Automation.md
   */
  it('test_the_specified_skill_is_the_shipped_skill', () => {
    withRetainedLog('specified-skill-is-shipped-skill', log => {
      const shipped = fs.readFileSync(SKILL_PATH, 'utf8');
      const specified = fs.readFileSync(SPEC_PATH, 'utf8');
      log(`shipped=${shipped.length} specified=${specified.length}`);
      expect(specified).toBe(shipped);
    });
  });
});
