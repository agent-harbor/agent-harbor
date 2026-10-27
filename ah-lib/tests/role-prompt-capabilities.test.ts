/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What being an Agent Harbor session makes possible has to be in EVERY working
 * role prompt, and it has to be there as one shared fragment rather than as
 * twelve copies.
 *
 * Six roles times two tiers is twelve documents. The campaign that wrote this
 * text added it to `roles/implementation/` by hand first, as a stopgap, and by
 * the time the other five roles were reached two of the three commands the
 * stopgap named were already wrong -- which is the drift a shared fragment
 * exists to prevent, measured rather than imagined.
 *
 * This file asserts the property at the layer that can see the FILES: the role
 * set is discovered from `roles/` rather than hard-coded, so a seventh role
 * added later is covered the day it lands, and the marker is asserted together
 * with the absence of a pasted copy, so "someone inlined it again" fails too.
 *
 * It deliberately does NOT assert that the expansion works -- `ah-lib` has no
 * TypeScript loader for role prompts at all
 * (`crates/ah-prompt-assembly/src/includes.rs` is the single reader), so the
 * expansion itself is pinned in that crate by
 * `test_an_include_marker_is_expanded_once_and_refuses_what_it_cannot_resolve`
 * and `test_every_working_role_prompt_states_the_in_session_capabilities`, and
 * end to end off the LLM API Proxy's capture by
 * `test_the_capability_fragment_reaches_a_launched_session_as_its_system_prompt`.
 * Three layers, three different failures: this one catches a prompt that lost
 * the marker, the crate one catches a marker that no longer resolves, and the
 * e2e one catches text that is in the repository and never reaches the agent.
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

const ROLES_DIR = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'roles');
const FRAGMENTS_DIR = path.join(ROLES_DIR, 'fragments');

/** The fragment each tier includes, relative to the `ah-lib` root. */
const FRAGMENT_FOR_TIER: Record<string, string> = {
  lite: 'roles/fragments/session-capabilities-lite.md',
  full: 'roles/fragments/session-capabilities.md',
};

/**
 * The three commands the fragment exists to tell its reader about. Asserted as
 * commands rather than as a heading: a heading alone would still pass with
 * every command cut out of the body, which is the shape of claim that gets
 * shipped.
 */
const COMMANDS = ['ah agent command fork', 'ah agent command message', 'ah agent issue confirmed'];

/** The agent-facing guide every system prompt directs its reader to. */
const NOTIFICATIONS_GUIDE = 'ah-lib/skills/agentic-development/Notifications.md';

/**
 * The lite form's budget. The lite tier is appended to a vendor's own system
 * prompt and competes with it for attention, so its size is the reason the tier
 * exists rather than an aesthetic.
 */
const LITE_FRAGMENT_MAX_BYTES = 1400;
const LITE_FRAGMENT_MAX_CONTENT_LINES = 16;
const LITE_PROMPT_MAX_BYTES = 3500;

/**
 * The role directories that carry prompts, discovered rather than listed.
 *
 * `fragments/` is excluded by having no `*-prompt.md` in it, which is the same
 * rule a reader applies, rather than by name -- so a second fragment directory
 * does not need a second exclusion.
 */
function workingRoles(): string[] {
  return fs
    .readdirSync(ROLES_DIR, { withFileTypes: true })
    .filter(entry => entry.isDirectory())
    .map(entry => entry.name)
    .filter(name => fs.existsSync(path.join(ROLES_DIR, name, 'lite-prompt.md')))
    .sort();
}

/** A document with its leading HTML comment block removed. */
function withoutLeadingComment(doc: string): string {
  return doc.replace(/^\s*<!--[\s\S]*?-->\s*/, '');
}

describe('the session-capability fragment', () => {
  const roles = workingRoles();

  it('is carried by every working role prompt, at both tiers, as a marker and not a copy', () => {
    // The premise first: if `roles/` were empty or unreadable, every assertion
    // below would pass over an empty loop. Six is what the registry
    // (`BUILT_IN_ROLES` in `crates/ah-prompt-assembly/src/role.rs`) carries today;
    // the bound is `>=` so adding a role is not a test edit, while deleting the
    // directory is caught.
    expect(roles.length).toBeGreaterThanOrEqual(6);
    expect(roles).toContain('implementation');

    for (const role of roles) {
      for (const [tier, fragment] of Object.entries(FRAGMENT_FOR_TIER)) {
        const file = path.join(ROLES_DIR, role, `${tier}-prompt.md`);
        expect(fs.existsSync(file), `${file} is missing`).toBe(true);
        const text = fs.readFileSync(file, 'utf8');

        // The marker, naming the fragment for THIS tier. Naming the tier is
        // load-bearing: a lite prompt that included the full fragment would
        // satisfy a tier-blind assertion while defeating the whole point of
        // there being two forms.
        expect(text, `${file} does not include ${fragment}`).toContain(
          `<!-- ah-lib:include ${fragment} -->`,
        );

        // …and no pasted copy of the text beside it. This is the assertion
        // that keeps the twelve copies from coming back one role at a time.
        for (const command of COMMANDS) {
          expect(text, `${file} carries a COPY of the capability text (${command})`).not.toContain(
            command,
          );
        }
      }
    }
  });

  it('exists at both tiers and says what it is for', () => {
    for (const [tier, fragment] of Object.entries(FRAGMENT_FOR_TIER)) {
      const file = path.join(ROLES_DIR, '..', fragment);
      expect(fs.existsSync(file), `${fragment} is missing`).toBe(true);
      const text = fs.readFileSync(file, 'utf8');
      for (const command of COMMANDS) {
        expect(text, `${fragment} does not name ${command}`).toContain(command);
      }
      // Agent Notification Channel M7: the system prompt directs agents to the
      // Notifications guide and states when to add `--with-request`, or the
      // flag exists and is never reached at the moment it is needed.
      expect(text, `${fragment} does not point at the Notifications guide`).toContain(
        NOTIFICATIONS_GUIDE,
      );
      expect(text, `${fragment} does not state the compaction trigger`).toContain('--with-request');
      // A fragment may not include a fragment: expansion is one pass and a
      // nested marker is refused, so a marker here would break every prompt
      // that includes it. Asserted here too because the refusal is at launch
      // time and this is cheaper than finding out then.
      expect(withoutLeadingComment(text), `${fragment} nests an include`).not.toContain(
        '<!-- ah-lib:include ',
      );
      expect(tier === 'lite' || tier === 'full').toBe(true);
    }
  });
});

describe('the lite variant stays lite', () => {
  const lite = fs.readFileSync(path.join(FRAGMENTS_DIR, 'session-capabilities-lite.md'), 'utf8');
  const full = fs.readFileSync(path.join(FRAGMENTS_DIR, 'session-capabilities.md'), 'utf8');

  it('is bounded in its own right', () => {
    expect(
      lite.length,
      `the lite fragment is ${lite.length} bytes; the budget is ${LITE_FRAGMENT_MAX_BYTES}`,
    ).toBeLessThanOrEqual(LITE_FRAGMENT_MAX_BYTES);
    const contentLines = withoutLeadingComment(lite).trimEnd().split('\n').length;
    expect(
      contentLines,
      `the lite fragment is ${contentLines} content lines; the budget is ${LITE_FRAGMENT_MAX_CONTENT_LINES}`,
    ).toBeLessThanOrEqual(LITE_FRAGMENT_MAX_CONTENT_LINES);
  });

  it('is a third of the full form rather than a copy of it', () => {
    // The relation, not just the absolute bound: two forms that converged in
    // size would be one form maintained twice, and each would still be under
    // its own cap.
    const liteContent = withoutLeadingComment(lite).length;
    const fullContent = withoutLeadingComment(full).length;
    expect(liteContent).toBeLessThan(fullContent * 0.45);
    // …and not by being empty, which would satisfy every bound above.
    expect(liteContent).toBeGreaterThan(400);
  });

  it('leaves every lite prompt inside its size budget once expanded', () => {
    // The deliverable in its own words: "a capability list that doubles a
    // 21-line prompt defeats the purpose". Measured on the assembled document,
    // because that is what reaches the agent.
    for (const role of workingRoles()) {
      const prompt = fs.readFileSync(path.join(ROLES_DIR, role, 'lite-prompt.md'), 'utf8');
      const expanded = prompt.replace(
        `<!-- ah-lib:include ${FRAGMENT_FOR_TIER.lite} -->`,
        lite,
      ).length;
      expect(
        expanded,
        `roles/${role}/lite-prompt.md assembles to ${expanded} bytes; the budget is ${LITE_PROMPT_MAX_BYTES}`,
      ).toBeLessThanOrEqual(LITE_PROMPT_MAX_BYTES);
      // And it stays smaller than its own full sibling, which is the property
      // that makes it the lite tier at all.
      const fullPrompt = fs.readFileSync(path.join(ROLES_DIR, role, 'full-prompt.md'), 'utf8');
      const expandedFull = fullPrompt.replace(
        `<!-- ah-lib:include ${FRAGMENT_FOR_TIER.full} -->`,
        full,
      ).length;
      expect(expanded, `roles/${role}: lite is not smaller than full`).toBeLessThan(expandedFull);
    }
  });
});

describe('sub-session reporting instructions are actionable', () => {
  const fragment = fs.readFileSync(path.join(FRAGMENTS_DIR, 'sub-session-reporting.md'), 'utf8');
  it('names the blocker command, its server dependency and print-mode fallback', () => {
    expect(fragment).toContain('ah agent command message "$AH_SUPERVISOR_SESSION_ID" --message');
    expect(fragment).toContain('`--await` does not park for a parent');
    expect(fragment).toContain('upstream server');
    expect(fragment).toContain('--print');
    expect(fragment).toContain('unless the task said not to commit');
  });
  it('indents continuation lines in the lite list', () => {
    const lite = fs.readFileSync(path.join(FRAGMENTS_DIR, 'session-capabilities-lite.md'), 'utf8');
    for (const line of withoutLeadingComment(lite).split('\n')) {
      if (!line.trim() || line.startsWith('#') || line.startsWith('- ')) continue;
      expect(line, 'every list continuation stays indented').toMatch(/^ {2}\S/);
    }
  });
});
