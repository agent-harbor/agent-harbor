/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI kit's visual catalog (specs/Design-System/UI-Kit.md; plan
 * milestones/2026-12-16-Shared-UI-Kit.milestones.org, UIK-M1): every
 * control and class of the shared foundation, shown the two ways content
 * receives it, under the theme the toolbar picks.
 *
 * - `InAPanel`: in an extension panel's box, as plugin HTML morphed into the
 *   WebUI's DOM: the fragment's root carries `ah-kit`, and the scoped build
 *   (loaded once by .storybook/preview.tsx) styles it through the bridge
 *   rule, so a theme switch reaches it with no script.
 * - `InADocument`: in a document the kit owns, as a question form in its
 *   iframe: the document build, with the kit's tokens resolved in the
 *   WebUI's theme and set on the frame's root, as `ah.feedback.init` and
 *   `ah.feedback.theme` carry them, again whenever the theme changes.
 *
 * The catalog itself (ui-kit-catalog.ts) is plain HTML with no style or
 * script of its own; its chart is drawn by the kit's chart module.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { onCleanup, onMount } from 'solid-js';

import { uiKitTokensFor } from '@agent-harbor/webui-shared/lib/ui-kit-tokens';
// The document build, as a string for the frame (the scoped build is global).
import documentCss from '../../../../../assets/ui-kit/built/ah-ui-kit.css?raw';
import { drawDeclaredCharts } from '../../../../../assets/ui-kit/ah-chart.js';
import { UI_KIT_CATALOG_HTML } from './ui-kit-catalog';

/** The catalog in an extension panel's box (the box itself has no kit styles). */
function InAPanelView() {
  let box!: HTMLDivElement;
  onMount(() => {
    box.innerHTML = `<section class="ah-kit ah-card">${UI_KIT_CATALOG_HTML}</section>`;
    drawDeclaredCharts(box);
  });
  return (
    <div class="min-h-screen bg-surface-page p-gutter-page">
      <div ref={box} data-ah-contribution="ui-kit:catalog" data-testid="ui-kit-panel-box" />
    </div>
  );
}

/**
 * The kit's tokens resolved in the WebUI's theme, for a frame's root: what
 * the WebUI sends a question form (`feedbackInitTheme`), from the same table.
 */
function applyHostTokens(frameRoot: HTMLElement): void {
  const style = getComputedStyle(document.documentElement);
  for (const [kit, host] of Object.entries(uiKitTokensFor('feedback'))) {
    const value = style.getPropertyValue(host).trim();
    if (value) frameRoot.style.setProperty(kit, value);
  }
  const light = document.documentElement.classList.contains('light');
  frameRoot.setAttribute('data-theme', light ? 'light' : 'dark');
}

/** The catalog in a document the kit owns, following the WebUI's theme live. */
function InADocumentView() {
  let frame!: HTMLIFrameElement;
  onMount(() => {
    const ready = () => {
      const doc = frame.contentDocument;
      if (!doc) return;
      applyHostTokens(doc.documentElement);
      drawDeclaredCharts(doc.body);
      frame.style.height = `${doc.documentElement.scrollHeight}px`;
    };
    frame.addEventListener('load', ready);
    frame.srcdoc = `<!doctype html><html><head><meta charset="utf-8" /><style>${documentCss}</style></head><body>${UI_KIT_CATALOG_HTML}</body></html>`;
    // A theme switch changes the root's data-theme and class: resend the tokens.
    const observer = new MutationObserver(() => {
      if (frame.contentDocument) applyHostTokens(frame.contentDocument.documentElement);
    });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme', 'class'],
    });
    onCleanup(() => observer.disconnect());
  });
  return (
    <div class="min-h-screen bg-surface-page p-gutter-page">
      <iframe
        ref={frame}
        title="UI kit catalog in a document"
        class="w-full rounded-lg border border-bdr bg-surface-popup"
        data-testid="ui-kit-document-frame"
      />
    </div>
  );
}

const meta = {
  title: 'Design System/UI Kit',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const InAPanel: Story = { render: () => <InAPanelView /> };
export const InADocument: Story = { render: () => <InADocumentView /> };
