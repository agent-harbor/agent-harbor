// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Extension-point catalog, **tier gating**, and item sanitization on the host
 * (producer) side (X3). Mirrors the Rust `ah_plugin_protocol::extensions` /
 * `::sanitize` so producer (host) and consumer (core) agree on the contract.
 *
 * The host is where a plugin is actually loaded, so this is where the tier gate
 * has teeth: on an OSS deployment a commercial plugin is dropped from the loaded
 * set BEFORE any worker is spawned — it is never loaded, fetched, or rendered
 * (`specs/Public/Plugin-Framework.md` §"Targeting is explicit"). This mirrors the
 * WebUI's `capabilities().promptFeed === true` gate, where the commercial payload
 * is never fetched when the capability is off.
 */

import type { PluginManifest } from './host.js';

/** The tier a surface (and a contribution targeting it) belongs to. */
export type Tier = 'oss' | 'commercial';

/** The host's extension-point catalog. */
export type ExtensionPoint = 'panel' | 'inbox-item' | 'activity-feed' | 'slot';

/** The manifest `contributes` key that targets each extension point. */
const MANIFEST_KEY: Record<ExtensionPoint, string> = {
  panel: 'panels',
  'inbox-item': 'inboxItems',
  'activity-feed': 'activityFeed',
  slot: 'slots',
};

/** The tier of an extension point. Only `activity-feed` is commercial. */
export function extensionPointTier(point: ExtensionPoint): Tier {
  return point === 'activity-feed' ? 'commercial' : 'oss';
}

/** The extension points a plugin's manifest targets, from its `contributes`. */
export interface PluginTargets {
  panel: boolean;
  inboxItem: boolean;
  activityFeed: boolean;
  slot: boolean;
}

function hasNonEmpty(contributes: Record<string, unknown>, key: string): boolean {
  const v = contributes[key];
  if (Array.isArray(v)) return v.length > 0;
  return v != null && typeof v === 'object';
}

/** Derive the targets a manifest declares. */
export function pluginTargets(manifest: PluginManifest): PluginTargets {
  const contributes = (manifest['contributes'] as Record<string, unknown> | undefined) ?? {};
  return {
    panel: hasNonEmpty(contributes, MANIFEST_KEY.panel),
    inboxItem: hasNonEmpty(contributes, MANIFEST_KEY['inbox-item']),
    activityFeed: hasNonEmpty(contributes, MANIFEST_KEY['activity-feed']),
    slot: hasNonEmpty(contributes, MANIFEST_KEY.slot),
  };
}

/** Whether a plugin targets ANY commercial-tier point — a commercial plugin. */
export function isCommercialPlugin(manifest: PluginManifest): boolean {
  return pluginTargets(manifest).activityFeed;
}

/** The running deployment's tier: OSS core, or the commercial platform. */
export type Deployment = 'oss' | 'commercial';

/** Whether a contribution to `point` may be loaded/rendered on `deployment`. */
export function deploymentAdmits(deployment: Deployment, point: ExtensionPoint): boolean {
  return extensionPointTier(point) === 'oss' || deployment === 'commercial';
}

/** Whether a whole plugin may be loaded on `deployment`. Commercial plugins are
 *  refused outright on OSS. */
export function deploymentAdmitsPlugin(deployment: Deployment, manifest: PluginManifest): boolean {
  return !isCommercialPlugin(manifest) || deployment === 'commercial';
}

// ---------------------------------------------------------------------------
// Host-side item sanitization (mirrors ah_plugin_protocol::sanitize).
// ---------------------------------------------------------------------------

/** Strip ANSI escape sequences (CSI/OSC/charset/simple) and C0 control chars. */
function stripProblematicSequences(text: string): string {
  let out = '';
  const chars = [...text];
  let i = 0;
  while (i < chars.length) {
    const ch = chars[i]!;
    if (ch === '\x1b') {
      const next = chars[i + 1];
      if (next === '[') {
        i += 2;
        // CSI: skip params until a final byte (alpha or '@').
        while (i < chars.length) {
          const c = chars[i]!;
          if (/[A-Za-z@]/.test(c)) {
            i += 1;
            break;
          }
          const isCtrl = c.charCodeAt(0) < 0x20;
          if (isCtrl && c !== '\n' && c !== '\t') break;
          i += 1;
        }
      } else if (next === ']') {
        i += 2;
        // OSC: skip until BEL or ESC\.
        while (i < chars.length) {
          const c = chars[i]!;
          if (c === '\x07') {
            i += 1;
            break;
          }
          if (c === '\x1b' && chars[i + 1] === '\\') {
            i += 2;
            break;
          }
          i += 1;
        }
      } else if (next === '(' || next === ')') {
        i += 3; // ESC ( X
      } else {
        i += 2; // ESC X
      }
      continue;
    }
    const code = ch.charCodeAt(0);
    if (ch === '\n' || ch === '\t') {
      out += ch;
    } else if (code < 0x20 || code === 0x7f) {
      // drop other control chars
    } else {
      out += ch;
    }
    i += 1;
  }
  return out;
}

/** HTML-escape so embedded markup cannot become live DOM in the WebUI. */
function htmlEscape(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#x27;');
}

/**
 * Sanitize plugin item text for safe display on either surface: strip
 * ANSI/control, collapse newlines/tabs, HTML-escape, and optionally hard-truncate
 * to `maxLen` characters. Strip-then-escape order matters (a `<script>` hidden
 * behind an ANSI sequence is exposed, then neutralized).
 */
export function sanitizeItemText(text: string, maxLen?: number): string {
  const stripped = stripProblematicSequences(text).replace(/[\n\t]/g, ' ');
  const escaped = htmlEscape(stripped);
  if (maxLen != null && [...escaped].length > maxLen) {
    return [...escaped].slice(0, maxLen).join('');
  }
  return escaped;
}

/** Whether a string is neutralized of escape/control bytes and live markup. */
export function isNeutralized(s: string): boolean {
  for (const ch of s) {
    const code = ch.charCodeAt(0);
    if (ch === '\x1b') return false;
    if ((code < 0x20 || code === 0x7f) && ch !== '\n' && ch !== '\t') return false;
  }
  return !s.includes('<') && !s.includes('>');
}
