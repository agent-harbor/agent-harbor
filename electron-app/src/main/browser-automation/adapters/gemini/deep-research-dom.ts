/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Reading a Gemini Deep research run out of the page.
 *
 * Observed on gemini.google.com, 2026-12-02/03 (a run of about ten minutes):
 *
 * 1. **Plan.** Seconds after the submit, a `<model-response>` holds "I've put
 *    together a research plan …" and a `deep-research-confirmation-widget`
 *    with the plan's steps and a **"Start research"** button. Nothing runs
 *    until it is pressed.
 * 2. **Running.** A second `<model-response>` says "While I'm researching,
 *    feel free to leave this chat. It might take up to 60 minutes …" and
 *    carries a status card whose text moves through "Researching …",
 *    "Creating your report", "Creating visual …", "Writing your report". A
 *    "Stop response" button is shown meanwhile.
 * 3. **Done.** The last `<model-response>` says "I've completed your
 *    research. …", the stop button is gone, and the report opens in
 *    `deep-research-immersive-panel` (title `h2.title-text`, body
 *    `message-content#extended-response-message-content` inside a
 *    `structured-content-container`; beside it `deep-research-source-lists`
 *    and a `thinking-panel`, which are not the report). When the panel is
 *    closed, an `immersive-entry-chip` in the turn reopens it.
 *
 * The reader is self-contained so it can be passed to `frame.evaluate` and
 * run against static fixtures in real Chromium.
 */

/** Where a Deep research run stands. */
export type GeminiDeepResearchPhase = 'none' | 'plan' | 'running' | 'done';

/** What {@link readGeminiDeepResearch} saw. */
export interface GeminiDeepResearchSnapshot {
  phase: GeminiDeepResearchPhase;
  /** A visible "Start research" button is waiting to be pressed. */
  startButton: boolean;
  /** A "Stop response" button is shown (the run is in progress). */
  stopButton: boolean;
  /** The status line of the running turn ("Writing your report"), if any. */
  status: string | null;
  /** The report panel is open. */
  panelOpen: boolean;
  /** An entry chip that reopens the report panel is present. */
  entryChip: boolean;
  /** The report's title, when the panel is open. */
  title: string | null;
  /** The report body's text ('' until the report is shown). */
  report: string;
  /**
   * Gemini's refusal of the run, when its last turn is one (observed
   * 2026-12-03: "I'm sorry, I'm experiencing unusually high traffic right now
   * and am at full capacity. Please try again later."), else null.
   */
  refusal: string | null;
}

/**
 * In-page reader. Must stay self-contained (it is serialized into the page).
 */
export function readGeminiDeepResearch(): GeminiDeepResearchSnapshot {
  const visible = (el: Element | null): el is HTMLElement => !!el && el.getClientRects().length > 0;
  const text = (el: Element | null) =>
    (el ? (el as HTMLElement).innerText || el.textContent || '' : '').trim();

  const buttons = Array.from(document.querySelectorAll('button')).filter(visible);
  const startButton = buttons.some(b => /^start research$/i.test(text(b)));
  const stopButton = buttons.some(b => /^stop/i.test(b.getAttribute('aria-label') || ''));

  const panel = document.querySelector('deep-research-immersive-panel');
  const panelOpen = visible(panel);
  const body =
    panel?.querySelector('message-content#extended-response-message-content') ??
    panel?.querySelector('structured-content-container message-content') ??
    null;
  const report = text(body);
  const title = panel ? text(panel.querySelector('h2.title-text, .title-text')) || null : null;

  const turns = Array.from(document.querySelectorAll('model-response'));
  const last = turns[turns.length - 1] ?? null;
  const lastText = text(last);
  const entryChip = !!last?.querySelector('immersive-entry-chip');
  const confirmation = !!last?.querySelector('deep-research-confirmation-widget');

  // The status phrase of the running turn: the last short line that names a
  // research step.
  const status =
    lastText
      .split('\n')
      .map(l => l.trim())
      .filter(l =>
        /^(researching|creating|writing|analy[sz]ing|reading|searching|starting)\b/i.test(l),
      )
      .pop() ?? null;

  let phase: GeminiDeepResearchPhase = 'none';
  if (/completed your research/i.test(lastText) && !stopButton) {
    phase = 'done';
  } else if (
    /while i'?m researching|(might|may) take up to|starting now/i.test(lastText) ||
    status
  ) {
    phase = 'running';
  } else if (confirmation || /research plan/i.test(lastText)) {
    phase = 'plan';
  }
  if (phase !== 'done' && phase !== 'plan' && report.length > 0 && panelOpen && !stopButton) {
    // A finished report open in the panel with nothing running is done even
    // when the closing message is worded differently. (The plan's "Start
    // research" button stays visible after the run, so it says nothing.)
    phase = 'done';
  }

  const refusal =
    phase === 'none' && /unusually high traffic|at full capacity|try again later/i.test(lastText)
      ? lastText
          .replace(/^Gemini said\s*/i, '')
          .replace(/\s+/g, ' ')
          .trim()
      : null;

  return { phase, startButton, stopButton, status, panelOpen, entryChip, title, report, refusal };
}
