/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A verdict's sections, read from its Markdown (specs/Voice-Channel.md § The
 * Prepared Call, "How it ends"). The engine writes the verdict with these
 * sections in this order: Question, Decision, Reasoning, Conditions and
 * follow-ups, Still open, Confidence (`PoC/voice-mode/brain/brain.py`'s
 * VERDICT_PROMPT). The large-screen verdict card shows some of them in its
 * own order (WebUI-PRD.md WCALL-AREQ9); the text stays the record.
 */

export interface VerdictSections {
  question?: string | undefined;
  decision?: string | undefined;
  reasoning?: string | undefined;
  /** Conditions and follow-ups, with who acts. */
  conditions?: string | undefined;
  /** What the call left open. */
  open?: string | undefined;
  confidence?: string | undefined;
}

const HEADING = /^\s{0,3}#{1,6}\s+(.*?)\s*#*\s*$/;

/** The section a heading starts, or `undefined` for one the card does not read. */
function sectionOf(heading: string): keyof VerdictSections | undefined {
  const name = heading.toLowerCase();
  if (name === 'question') return 'question';
  if (name === 'decision') return 'decision';
  if (name === 'reasoning') return 'reasoning';
  if (name.startsWith('conditions')) return 'conditions';
  if (name === 'still open' || name === 'open') return 'open';
  if (name === 'confidence') return 'confidence';
  return undefined;
}

/** The verdict's sections, each trimmed; one the verdict leaves out or empty is absent. */
export function verdictSections(text: string): VerdictSections {
  const sections: VerdictSections = {};
  let current: keyof VerdictSections | undefined;
  let lines: string[] = [];
  const close = () => {
    const body = lines.join('\n').trim();
    if (current && body) sections[current] = body;
    lines = [];
  };
  for (const line of text.split('\n')) {
    const heading = HEADING.exec(line);
    if (heading) {
      close();
      current = sectionOf(heading[1] ?? '');
    } else if (current) {
      lines.push(line);
    }
  }
  close();
  return sections;
}
