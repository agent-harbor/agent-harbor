// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The Agent Harbor **mini-LiveView client runtime** (browser side).
 *
 * SolidJS has no first-party server-driven-UI story, so the host ships this small
 * runtime. It receives host-mediated HTML frames over ONE connection, demultiplexes
 * them by `contributionId`, and **morphs** each fragment into that contribution's
 * box (preserving focus/selection/scroll). Declarative bindings
 * (`data-ah-action`, `data-ah-model`) are delegated and forwarded back to the
 * plugin as `contribution/event`s, which drive a re-render.
 *
 * Trust boundary: **plugin code never runs in the browser.** Incoming HTML is
 * sanitized (scripts stripped, inline `on*` handlers and `javascript:` URLs
 * removed) before it is morphed, so a buggy or hostile plugin can only corrupt
 * its own box's markup — it cannot execute script in the AH page or reach another
 * contribution's DOM.
 *
 * Charts (the Extension Page Kit, specs/Design-System/UI-Kit.md § The Extension
 * Page Kit): after each morph the runtime draws every `figure[data-ah-chart]` in
 * the box with the UI kit's shared chart module (`assets/ui-kit/ah-chart.js`, the
 * WebUI's own code). The spec is parsed as JSON under the module's size limits and
 * drawn with DOM calls only (`createElementNS`, `setAttribute`, `textContent`),
 * never by inserting a plugin string as markup; a spec that does not parse or
 * validate leaves the figure as the plugin sent it, its `<figcaption>` saying
 * what it shows.
 *
 * The runtime is framework-agnostic (no SolidJS import) and runs identically under
 * jsdom (tests) and a real browser; the DOM it operates on is injected.
 */

import { drawDeclaredCharts } from '../../../assets/ui-kit/ah-chart.js';
import { morphChildren, morphNode, type MorphEnv } from './morph.js';
import { panelSpan, type PanelSpan } from './panel-span.js';

/** A demuxed web frame, as carried in the SSE `data:` payload. */
export interface WebFramePayload {
  contributionId: string;
  html: string;
  morph?: 'outer' | 'inner';
  /**
   * The contribution's placement hint, copied by the host from its panel
   * declaration. `"row"` spans the box over every column of the grid the
   * runtime lays boxes out in; a frame without it (or with a value this minor
   * does not understand) leaves the box in one cell.
   */
  span?: PanelSpan;
}

/** An event the runtime forwards to the plugin (a `contribution/event`). */
export interface RuntimeEvent {
  contributionId: string;
  surface: 'web';
  type: 'action' | 'input';
  name: string;
  value?: unknown;
}

/** The DOM surface the runtime binds to (injected so it runs under jsdom). */
export interface RuntimeDom {
  document: Document;
  /** The container element the runtime lays contribution boxes out within. */
  root: HTMLElement;
}

export interface RuntimeOptions extends RuntimeDom {
  /** Forward a `contribution/event` back to the plugin over the wire. */
  send: (event: RuntimeEvent) => void;
}

const DATA_CONTRIB = 'data-ah-contribution';

/** Remove anything that could execute plugin script in the browser. */
export function sanitizeFragment(fragment: DocumentFragment | Element): void {
  const scripts = fragment.querySelectorAll('script');
  scripts.forEach(s => s.remove());

  const walk = (el: Element): void => {
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      if (name.startsWith('on')) {
        el.removeAttribute(attr.name);
      } else if (
        (name === 'href' || name === 'src' || name === 'xlink:href') &&
        attr.value.replace(/\s+/g, '').toLowerCase().startsWith('javascript:')
      ) {
        el.removeAttribute(attr.name);
      }
    }
    for (const child of Array.from(el.children)) walk(child);
  };
  for (const child of Array.from(fragment.children)) walk(child);
}

/** The AH mini-LiveView runtime instance. */
export class ClientRuntime {
  private readonly document: Document;
  private readonly root: HTMLElement;
  private readonly send: (event: RuntimeEvent) => void;
  private readonly boxes = new Map<string, HTMLElement>();

  constructor(opts: RuntimeOptions) {
    this.document = opts.document;
    this.root = opts.root;
    this.send = opts.send;
    this.installDelegation();
  }

  /** Get (or lazily create) the box element for a contribution. */
  boxFor(contributionId: string): HTMLElement {
    let box = this.boxes.get(contributionId);
    if (!box) {
      box = this.document.createElement('div');
      box.className = 'ah-plugin-box';
      box.setAttribute(DATA_CONTRIB, contributionId);
      this.root.appendChild(box);
      this.boxes.set(contributionId, box);
    }
    return box;
  }

  /**
   * Apply a streamed web frame: demux by contribution id, sanitize, and morph the
   * fragment into the box — preserving focus, form state, and scroll.
   */
  applyWebFrame(payload: WebFramePayload): void {
    const box = this.boxFor(payload.contributionId);
    const mode = payload.morph ?? 'outer';
    this.placeBox(box, panelSpan(payload));

    const template = this.document.createElement('template');
    template.innerHTML = payload.html;
    const incoming = template.content;
    sanitizeFragment(incoming);

    const env: MorphEnv = {
      activeElement: this.document.activeElement,
    };

    if (mode === 'inner') {
      // Morph the box's children directly against the fragment's children.
      this.morphChildrenInto(box, incoming, env);
    } else {
      // `outer`: the fragment has a single root element that maps to the box's
      // single child; morph that child in place (create it on first frame).
      const newRoot = incoming.firstElementChild;
      if (!newRoot) {
        box.textContent = '';
        return;
      }
      const existing = box.firstElementChild;
      if (existing && existing.tagName === newRoot.tagName) {
        morphNode(existing, newRoot, env);
      } else {
        box.textContent = '';
        box.appendChild(this.document.importNode(newRoot, true));
      }
    }
    this.drawCharts(box);
  }

  /**
   * Draw the box's declarative charts (`figure[data-ah-chart]`) after a morph.
   * The morph has just reconciled each figure against the plugin's fragment,
   * which carries only the spec and the caption, so a chart is drawn afresh on
   * every frame. A chart that fails to draw never breaks the frame: the figure
   * keeps its caption.
   */
  private drawCharts(box: HTMLElement): void {
    if (!box.querySelector('figure[data-ah-chart]')) return;
    try {
      drawDeclaredCharts(box);
    } catch {
      /* a spec the module rejects mid-draw leaves the figure's caption */
    }
  }

  /**
   * Place a box in the root's grid as its latest frame asks: `"row"` spans
   * every column (`grid-column: 1 / -1`, which in a CSS grid runs from the first
   * to the last explicit column line, so it holds at every responsive column
   * count; https://developer.mozilla.org/docs/Web/CSS/grid-column), and no span
   * returns the box to the one cell the grid's auto-placement gives it.
   */
  private placeBox(box: HTMLElement, span: PanelSpan | undefined): void {
    if (span === 'row') {
      box.style.gridColumn = '1 / -1';
    } else {
      box.style.removeProperty('grid-column');
    }
  }

  /** Morph a fragment's children into `box` (the `inner` strategy). */
  private morphChildrenInto(box: HTMLElement, incoming: DocumentFragment, env: MorphEnv): void {
    // Reconcile only the children; the box's own marker attributes are untouched.
    const holder = this.document.createElement('div');
    while (incoming.firstChild) holder.appendChild(incoming.firstChild);
    morphChildren(box, holder, env);
  }

  /** Install delegated listeners that forward declarative bindings as events. */
  private installDelegation(): void {
    this.root.addEventListener('click', e => {
      const target = e.target as Element | null;
      const el = target?.closest('[data-ah-action]') as Element | null;
      if (!el) return;
      const contributionId = this.contributionOf(el);
      if (!contributionId) return;
      this.send({
        contributionId,
        surface: 'web',
        type: 'action',
        name: el.getAttribute('data-ah-action') ?? '',
      });
    });

    const onModel = (e: Event): void => {
      const target = e.target as Element | null;
      const el = target?.closest('[data-ah-model]') as Element | null;
      if (!el) return;
      const contributionId = this.contributionOf(el);
      if (!contributionId) return;
      this.send({
        contributionId,
        surface: 'web',
        type: 'input',
        name: el.getAttribute('data-ah-model') ?? '',
        value: (el as HTMLInputElement).value,
      });
    };
    this.root.addEventListener('input', onModel);
    this.root.addEventListener('change', onModel);
  }

  /** The contribution id owning an element (its enclosing box), if any. */
  private contributionOf(el: Element): string | null {
    const box = el.closest(`[${DATA_CONTRIB}]`);
    return box?.getAttribute(DATA_CONTRIB) ?? null;
  }
}

/** Create and mount a runtime instance. */
export function createRuntime(opts: RuntimeOptions): ClientRuntime {
  return new ClientRuntime(opts);
}
