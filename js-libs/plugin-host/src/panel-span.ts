// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The panel placement hint `span` (specs/Plugin-Framework.md, PF-AREQ1 and
 * "Panel placement hint (`span`)").
 *
 * A `panel` declaration, in the manifest's `contributes.panels[]` and in
 * `registerPanel(panel)` alike, may carry `span: "row"` beside `minSize` to ask
 * the WebUI for the whole row of the Analytics plugin-panel grid. The hint is
 * opt-in and forward compatible: any other value (another string, a number, a
 * non-string) is **ignored, never rejected**, so a later protocol minor can add
 * values without breaking this host. The browser never sees the manifest, so the
 * host copies a panel's span into every `panel/web/frame` of that contribution.
 *
 * This module has no imports, because the browser-side client runtime uses
 * {@link panelSpan} too and must not pull Node-only host code into the WebUI.
 */

/** The placement hints this protocol minor understands. */
export type PanelSpan = 'row';

/**
 * The understood placement hint of a panel declaration or a frame payload, or
 * `undefined` when it declares none or one this minor does not understand.
 */
export function panelSpan(declaration: unknown): PanelSpan | undefined {
  if (!declaration || typeof declaration !== 'object') return undefined;
  const span = (declaration as Record<string, unknown>)['span'];
  return span === 'row' ? 'row' : undefined;
}

/**
 * The span of each panel contribution of one plugin, for copying into its web
 * frames. Seeded from the manifest's `contributes.panels[]`; a `registerPanel`
 * declaration that carries an understood span overrides the manifest's for that
 * panel, while one that carries none (or an ignored value) leaves the manifest's
 * in place, because an ignored value is treated as absent.
 */
export class PanelSpans {
  private readonly declared = new Map<string, PanelSpan>();
  private readonly registered = new Map<string, PanelSpan>();

  constructor(
    private readonly pluginId: string,
    manifest: unknown,
  ) {
    for (const panel of manifestPanels(manifest)) {
      const span = panelSpan(panel);
      const id = (panel as Record<string, unknown>)['id'];
      if (span && typeof id === 'string') this.declared.set(this.contributionId(id), span);
    }
  }

  /** Record a `registerPanel` declaration. */
  register(panel: unknown): void {
    const span = panelSpan(panel);
    const id = panel && typeof panel === 'object' ? (panel as { id?: unknown }).id : undefined;
    if (span && typeof id === 'string') this.registered.set(this.contributionId(id), span);
  }

  /** The span to put on the web frames of `contributionId`, if any. */
  spanOf(contributionId: string): PanelSpan | undefined {
    return this.registered.get(contributionId) ?? this.declared.get(contributionId);
  }

  private contributionId(panelId: string): string {
    return `${this.pluginId}:${panelId}`;
  }
}

/** The manifest's `contributes.panels[]` entries that are objects. */
function manifestPanels(manifest: unknown): object[] {
  if (!manifest || typeof manifest !== 'object') return [];
  const contributes = (manifest as Record<string, unknown>)['contributes'];
  if (!contributes || typeof contributes !== 'object') return [];
  const panels = (contributes as Record<string, unknown>)['panels'];
  if (!Array.isArray(panels)) return [];
  return panels.filter((p): p is object => !!p && typeof p === 'object');
}
