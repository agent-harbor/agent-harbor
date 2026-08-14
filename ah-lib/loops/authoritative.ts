/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The Tier-1 authoritative-requirements document.
 *
 * `Spec-Writing.md` §Provenance splits a spec suite in two: what the developer
 * actually said, which is binding, and what an agent inferred, which is
 * revisable. `Authoritative-Requirements.md` is the binding half, and it is
 * emitted as part of every mode's core suite so that later refinement rounds —
 * which are free to rewrite anything else — have something they may not
 * contradict.
 *
 * A feature's `:origin:` decides which half it lands in. An agent may *propose*
 * that one of its own findings belongs in the authoritative set, but a proposal
 * stays `:origin: agent` until the developer confirms it: an agent that could
 * promote its own inference to binding would make the distinction meaningless.
 */

import * as fs from 'fs';
import * as path from 'path';
import { renderTemplate } from '@agent-harbor/workflow-sdk';
import { readAhLibAsset } from './utils.js';

/** The canonical file name of the Tier-1 document. */
export const AUTHORITATIVE_REQUIREMENTS_FILE = 'Authoritative-Requirements.md';

export interface FeatureRef {
  basename: string;
  title: string;
  description: string;
}

/** `:origin:` — anything unrecognised is `agent`, never silently authoritative. */
export type FeatureOrigin = 'developer' | 'agent';

export function parseOrigin(raw: string | undefined): FeatureOrigin {
  return raw?.trim().toLowerCase() === 'developer' ? 'developer' : 'agent';
}

/** Extract the `#+TITLE:` value from org text. */
export function orgTitle(text: string): string | undefined {
  for (const line of text.split('\n')) {
    const trimmed = line.trimStart();
    for (const prefix of ['#+TITLE:', '#+title:']) {
      if (trimmed.startsWith(prefix)) {
        const value = trimmed.slice(prefix.length).trim();
        if (value) return value;
      }
    }
  }
  return undefined;
}

/** Extract a PROPERTIES-drawer value like `:origin: developer`. */
export function orgProperty(text: string, key: string): string | undefined {
  for (const line of text.split('\n')) {
    const trimmed = line.trim();
    if (trimmed.startsWith(key)) {
      const value = trimmed.slice(key.length).trim();
      if (value) return value;
    }
  }
  return undefined;
}

/** The short description between the properties drawer's `:END:` and the next heading. */
export function orgDescription(text: string): string | undefined {
  const end = text.indexOf(':END:');
  if (end < 0) return undefined;
  const after = text.slice(end + ':END:'.length);
  const stop = after.indexOf('\n*');
  const description = (stop < 0 ? after : after.slice(0, stop)).trim();
  return description.length > 0 ? description : undefined;
}

/**
 * Resolve the spec root for a features directory.
 *
 * The canonical layout puts feature files under `<spec_root>/features/`, so a
 * directory literally named `features` resolves to its parent. The Tier-1
 * document is written at the spec root because the Manager reader scans the
 * root for both the document and the `:origin: developer` features beneath it.
 */
export function specRootForFeaturesDir(featuresDir: string): string {
  const resolved = path.resolve(featuresDir);
  if (path.basename(resolved) === 'features') {
    const parent = path.dirname(resolved);
    if (parent && parent !== resolved) return parent;
  }
  return resolved;
}

/** Split a feature catalog into the developer-stated set and agent proposals. */
export function readCatalogProvenance(featuresDir: string): {
  developerFeatures: FeatureRef[];
  proposals: FeatureRef[];
} {
  const developerFeatures: FeatureRef[] = [];
  const proposals: FeatureRef[] = [];

  if (!fs.existsSync(featuresDir)) {
    return { developerFeatures, proposals };
  }

  const entries = fs
    .readdirSync(featuresDir, { withFileTypes: true })
    .filter(
      entry =>
        entry.isFile() && path.extname(entry.name) === '.org' && entry.name !== 'Feature-Index.org',
    )
    .map(entry => entry.name)
    .sort();

  for (const name of entries) {
    const text = fs.readFileSync(path.join(featuresDir, name), 'utf8');
    const basename = path.basename(name, '.org');
    const ref: FeatureRef = {
      basename,
      title: orgTitle(text) ?? basename,
      description: orgDescription(text) ?? '',
    };

    const origin = parseOrigin(orgProperty(text, ':origin:'));
    const isProposal =
      orgProperty(text, ':authoritative_proposal:')?.trim().toLowerCase() === 'true';

    if (origin === 'developer') {
      developerFeatures.push(ref);
    } else if (isProposal) {
      proposals.push(ref);
    }
  }

  return { developerFeatures, proposals };
}

/** Render the Tier-1 document from its ah-lib template. */
export function renderAuthoritativeRequirements(
  description: string,
  developerFeatures: FeatureRef[],
  proposals: FeatureRef[],
): string {
  const trimmed = description.trim();
  const projectIntent =
    trimmed.length === 0
      ? '_No developer description was provided._'
      : // Quote the developer's own words verbatim — this section is the
        // record of what was actually asked for, not a paraphrase of it.
        trimmed
          .split('\n')
          .map(line => `> ${line}`)
          .join('\n');

  const mandated =
    developerFeatures.length === 0
      ? '_No features have been confirmed as developer-authoritative yet._'
      : developerFeatures
          .map(
            f =>
              `- **${f.title.trim()}** — ${f.description.trim()} ` +
              `(see [\`${f.basename}.org\`](features/${f.basename}.org), \`:origin: developer\`)`,
          )
          .join('\n');

  const proposed =
    proposals.length === 0
      ? '_None. Agents have not proposed additions to the authoritative set._'
      : [
          'These are agent proposals only. They are NOT authoritative until the developer ' +
            'confirms them; until then they remain `:origin: agent`.',
          '',
          ...proposals.map(
            p =>
              `- [ ] **${p.title.trim()}** — ${p.description.trim()} ` +
              `(proposed from [\`${p.basename}.org\`](features/${p.basename}.org))`,
          ),
        ].join('\n');

  return renderTemplate(readAhLibAsset('templates', AUTHORITATIVE_REQUIREMENTS_FILE), {
    PROJECT_INTENT: projectIntent,
    MANDATED_FEATURES: mandated,
    PROPOSED_ADDITIONS: proposed,
  });
}

/** Write the Tier-1 document at a spec root, returning its path. */
export function writeAuthoritativeRequirements(
  specRoot: string,
  description: string,
  developerFeatures: FeatureRef[],
  proposals: FeatureRef[],
): string {
  fs.mkdirSync(specRoot, { recursive: true });
  const target = path.join(specRoot, AUTHORITATIVE_REQUIREMENTS_FILE);
  fs.writeFileSync(
    target,
    renderAuthoritativeRequirements(description, developerFeatures, proposals),
    'utf8',
  );
  return target;
}

/**
 * Emit the Tier-1 document for a spec run, seeded from a feature catalog when
 * one was supplied.
 */
export function emitAuthoritativeRequirements(
  projectDir: string,
  description: string,
  featuresDir?: string,
): string {
  const { developerFeatures, proposals } = featuresDir
    ? readCatalogProvenance(featuresDir)
    : { developerFeatures: [], proposals: [] };

  const target = writeAuthoritativeRequirements(
    projectDir,
    description,
    developerFeatures,
    proposals,
  );
  console.log(
    `Wrote ${target} (${developerFeatures.length} developer-authoritative feature(s), ` +
      `${proposals.length} agent proposal(s))`,
  );
  return target;
}
