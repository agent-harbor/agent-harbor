/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Per-target conventions for the design campaign.
 *
 * Everything an agent *reads* lives in ah-lib and is overridable: the Manager
 * playbook (`ah-lib/agents/manager/design/<target>.md`), the shared prompt
 * templates (`ah-lib/workflows/design/*.md`), and the per-target guardrail and
 * finalization fragments (`ah-lib/workflows/design/targets/<target>/*.md`).
 *
 * What stays here is only what the *loop* needs to know mechanically: which
 * files a concept must produce, which page the developer previews, and the
 * default style directions to fan out across.
 */

import { ahLibAssetExists, readAhLibAsset } from './utils.js';

/** Fragment set used when a target has no directory of its own. */
const DEFAULT_TARGET_FRAGMENTS = 'default';

export interface DesignTarget {
  /** The ah-lib skill file that codifies this target's craft, if there is one. */
  skill?: string;
  /** Directions handed to the concurrent explorers when `--styles` is absent. */
  defaultStyles: string[];
  /** The page the developer previews, relative to a concept directory. */
  previewEntry: string;
  /** Files every concept must produce. */
  requiredArtifacts: string[];
}

const LOGO: DesignTarget = {
  skill: 'Logo-Design',
  defaultStyles: ['Minimalist', 'Brutalist', 'Playful', 'Corporate'],
  previewEntry: 'preview.html',
  requiredArtifacts: ['logo.svg', 'preview.html'],
};

const WEBSITE: DesignTarget = {
  skill: 'Website-Prototyping',
  defaultStyles: [
    'Glassmorphism Future',
    'Brutalist Archive',
    'Holographic Matrix',
    'Deep-Tech Minimalist',
  ],
  previewEntry: 'index.html',
  requiredArtifacts: ['index.html', 'style.css'],
};

const GENERIC: DesignTarget = {
  defaultStyles: ['Direction A', 'Direction B', 'Direction C'],
  previewEntry: 'index.html',
  requiredArtifacts: ['index.html'],
};

const TARGETS: Record<string, DesignTarget> = {
  logo: LOGO,
  website: WEBSITE,
};

/** Conventions for a design target, falling back to a generic prototype shape. */
export function designTarget(target: string): DesignTarget {
  return TARGETS[target.toLowerCase()] ?? GENERIC;
}

/**
 * Read a per-target prompt fragment, falling back to the `default` set.
 *
 * A new design target therefore needs only two markdown files plus a Manager
 * playbook — no code change — and an operator can retune an existing target's
 * guardrails through an ah-lib overlay.
 */
export function designFragment(target: string, name: 'guardrails' | 'finalization'): string {
  const slug = target.toLowerCase();
  const own = ['workflows', 'design', 'targets', slug, `${name}.md`];
  const segments = ahLibAssetExists(...own)
    ? own
    : ['workflows', 'design', 'targets', DEFAULT_TARGET_FRAGMENTS, `${name}.md`];
  return readAhLibAsset(...segments).trim();
}

/** Filesystem-safe concept directory name for a style direction. */
export function conceptSlug(style: string, index: number): string {
  const slug = style
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return slug.length > 0 ? slug : `concept-${index + 1}`;
}
